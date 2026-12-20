use std::{fmt::Write, io, ops::Range};

/// Align the library's complete native words with the unmodified transcript. Keep separators and reject unexplained words.
#[cfg(test)]
pub(super) fn select<'a>(
    raw: &str,
    pieces: impl IntoIterator<Item = (&'a [u8], i64)>,
    rate: u32,
    frames: u32,
    owned: Range<u32>,
) -> io::Result<String> {
    select_with_ends(raw, pieces.into_iter().map(|(bytes, start)| (bytes, start, None)), rate, frames, owned)
}

pub(super) fn select_with_ends<'a>(
    raw: &str,
    pieces: impl IntoIterator<Item = (&'a [u8], i64, Option<i64>)>,
    rate: u32,
    frames: u32,
    owned: Range<u32>,
) -> io::Result<String> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Incomplete native word timing");
    let mut groups = Vec::new();
    let mut previous = 0;
    let mut cursor = 0;
    for (bytes, centiseconds, end) in pieces {
        let start = u64::try_from(centiseconds)
            .ok()
            .and_then(|time| time.checked_mul(u64::from(rate)))
            .ok_or_else(invalid)?;
        if start < previous || start >= u64::from(frames) * 100 {
            return Err(invalid());
        }
        previous = start;
        let word = std::str::from_utf8(bytes).map_err(|_| invalid())?.trim();
        if word.is_empty() {
            return Err(invalid());
        }
        let at = cursor + raw[cursor..].find(word).ok_or_else(invalid)?;
        if raw[cursor..at].chars().any(char::is_alphanumeric) {
            return Err(invalid());
        }
        let end = end.and_then(|time| u64::try_from(time).ok())
            .and_then(|time| time.checked_mul(u64::from(rate)))
            .map(|time| (time / 100).min(u64::from(frames)))
            .filter(|&time| time > start / 100);
        groups.push((cursor, start / 100, end));
        cursor = at + word.len();
    }
    if raw[cursor..].chars().any(char::is_alphanumeric) {
        return Err(invalid());
    }
    // Native timing may report a placeholder start for every word. Ties are valid only when the window still gives us distinct positions.
    if groups.len() > 1 && groups[0].1 == previous / 100 {
        return Err(invalid());
    }
    let mut result = String::new();
    for (index, &(offset, start, word_end)) in groups.iter().enumerate() {
        let end = groups.get(index + 1).map_or(raw.len(), |&(next, _, _)| next);
        let text = &raw[offset..end];
        if owned.contains(&(start as u32)) && !text.trim().is_empty() {
            if let Some(word_end) = word_end {
                write!(result, "{start}:{word_end} {}\n{text}", text.len()).expect("write to string");
            } else {
                write!(result, "{start} {}\n{text}", text.len()).expect("write to string");
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownership_keeps_complete_words_by_start_on_a_half_open_interval() {
        let pieces = [
            (&b"past"[..], 24),
            (&b"Joining-word"[..], 25),
            ("é".as_bytes(), 49),
            (&b"next"[..], 50),
        ];
        let text = select(
            "past Joining-word é next",
            pieces,
            48_000,
            36_000,
            12_000..24_000,
        )
        .unwrap();
        assert_eq!(text, "12000 13\n Joining-word23520 3\n é");
    }

    #[test]
    fn ownership_refuses_timing_that_could_silently_drop_words() {
        assert!(
            select(
                "kept missing",
                [(&b" kept"[..], 0)],
                16_000,
                16_000,
                0..16_000
            )
            .is_err()
        );
        assert!(
            select(
                "first last",
                [(&b" first"[..], 30), (&b" last"[..], 20)],
                16_000,
                16_000,
                0..16_000
            )
            .is_err()
        );
        assert_eq!(select(" ", [], 16_000, 16_000, 0..16_000).unwrap(), "");
    }

    #[test]
    fn ownership_distinguishes_collapsed_timing_from_valid_word_ties() {
        let tied = [(&b"first"[..], 0), (&b"second"[..], 0)];
        assert!(select("first second", tied, 16_000, 16_000, 0..16_000).is_err());
        let valid = tied.into_iter().chain([(&b"third"[..], 24)]);
        assert!(select("first second third", valid, 16_000, 16_000, 0..16_000).is_ok());
    }

    #[test]
    fn cohere_complete_word_frames_reconstruct_each_owned_span_once() {
        // Window A owns frames 0..8,000 with a 10,000-frame input. Its complete
        // native words (centiseconds scaled to 16 kHz frames) are both owned.
        let first = select_with_ends(
            " hola mundo",
            [(&b"hola"[..], 20, Some(25)), (&b"mundo"[..], 45, Some(50))],
            16_000,
            10_000,
            0..8_000,
        )
        .unwrap();
        assert_eq!(first, "3200:4000 5\n hola7200:8000 6\n mundo");
        // Window B starts with one second of context at frame 6,400. The
        // repeated "mundo" belongs to window A and must not be emitted again.
        let second = select_with_ends(
            " mundo again fin",
            [
                (&b"mundo"[..], 5, Some(10)),
                (&b"again"[..], 40, Some(45)),
                (&b"fin"[..], 70, Some(75)),
            ],
            16_000,
            17_600,
            1_600..13_600,
        )
        .unwrap();
        assert_eq!(second, "6400:7200 6\n again11200:12000 4\n fin");
        let mut words = Vec::new();
        for mut frames in [first.as_str(), second.as_str()] {
            while !frames.is_empty() {
                let (header, rest) = frames.split_once('\n').unwrap();
                let (_, length) = header.rsplit_once(' ').unwrap();
                let length: usize = length.parse().unwrap();
                words.push(rest[..length].trim().to_owned());
                frames = &rest[length..];
            }
        }
        assert_eq!(words, ["hola", "mundo", "again", "fin"]);
    }

    #[test]
    fn cohere_missing_or_incomplete_word_timing_fails_closed() {
        for (raw, pieces) in [
            (" hola mundo", vec![(&b"hola"[..], 20, Some(25))]),
            (" hola mundo", vec![(&b"mundo"[..], 45, Some(50))]),
        ] {
            let error = select_with_ends(raw, pieces, 16_000, 10_000, 0..8_000).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), "Incomplete native word timing");
        }
    }
}
