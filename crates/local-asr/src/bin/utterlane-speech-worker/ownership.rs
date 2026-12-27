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
        let word_end = align_word(raw, cursor, word).ok_or_else(invalid)?;
        let end = end.and_then(|time| u64::try_from(time).ok())
            .and_then(|time| time.checked_mul(u64::from(rate)))
            .map(|time| (time / 100).min(u64::from(frames)))
            .filter(|&time| time > start / 100);
        groups.push((cursor, start / 100, end));
        cursor = word_end;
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

/// Locate the native word in the raw transcript while ignoring whitespace
/// differences inside the word. The library can preserve a separator space
/// before punctuation in its raw text while grouping the same punctuation
/// tightly with the preceding word for timing (for example raw `bonjour ?`
/// versus native word `bonjour?`). Only whitespace may differ: every
/// non-whitespace character must match in order, and every byte skipped before
/// the match must be non-alphanumeric so no spoken word can be lost. Returns
/// the byte offset just past the matched word so the caller can keep raw
/// separators in the emitted timed text.
fn align_word(raw: &str, from: usize, word: &str) -> Option<usize> {
    let wanted: Vec<char> = word
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    if wanted.is_empty() {
        return None;
    }
    let mut gap = from;
    loop {
        let mut matched = 0;
        for (offset, character) in raw[gap..].char_indices() {
            if character.is_whitespace() {
                continue;
            }
            if character != wanted[matched] {
                break;
            }
            matched += 1;
            if matched == wanted.len() {
                return Some(gap + offset + character.len_utf8());
            }
        }
        // Before the word, skipping punctuation or spaces is safe; skipping a
        // different alphanumeric character could silently drop spoken content.
        let character = raw[gap..].chars().next()?;
        if character.is_alphanumeric() {
            return None;
        }
        gap += character.len_utf8();
    }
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
    fn native_words_align_when_the_raw_transcript_spaces_punctuation_apart() {
        // A French question mark with a leading space in the raw decode
        // (`va ?`) must not fail alignment against the native word `va?` and
        // abort a live take with "Incomplete native word timing".
        let raw = "Bonjour, ça va ? Très bien, merci.";
        let pieces = [
            ("Bonjour,", 5, Some(20)),
            ("ça", 20, Some(30)),
            ("va?", 30, Some(45)),
            ("Très", 50, Some(65)),
            ("bien,", 65, Some(80)),
            ("merci.", 90, Some(100)),
        ];
        let text = select_with_ends(
            raw,
            pieces
                .iter()
                .map(|&(word, start, end)| (word.as_bytes(), start, end)),
            16_000,
            32_000,
            0..32_000,
        )
        .unwrap();
        assert!(text.contains("4800:7200 5\n va ?"), "{text}");
        // Every raw byte still belongs to exactly one emitted group and the
        // original separator spaces are preserved for the transcript pager.
        let mut rest = text.as_str();
        let mut rebuilt = String::new();
        while !rest.is_empty() {
            let (header, tail) = rest.split_once('\n').unwrap();
            let length: usize = header.rsplit_once(' ').unwrap().1.parse().unwrap();
            rebuilt.push_str(&tail[..length]);
            rest = &tail[length..];
        }
        assert_eq!(rebuilt, raw);
    }

    #[test]
    fn native_word_alignment_accepts_unicode_spaces_before_punctuation() {
        let text = select(
            "Bonjour\u{202f}? oui",
            [(&b"Bonjour?"[..], 0), (&b"oui"[..], 20)],
            16_000,
            32_000,
            0..32_000,
        )
        .unwrap();
        assert!(text.contains("Bonjour\u{202f}?"), "{text}");
        assert!(text.ends_with(" oui"), "{text}");
    }

    #[test]
    fn whitespace_tolerant_alignment_still_refuses_missing_or_extra_words() {
        for (raw, pieces) in [
            ("hola mundo", vec![("hola?", 0)]),
            ("hola mundo", vec![("mundo", 0)]),
            ("bonjour ? extra", vec![("bonjour?", 0)]),
        ] {
            let pieces = pieces
                .into_iter()
                .map(|(word, start)| (word.as_bytes(), start, None));
            assert!(
                select_with_ends(raw, pieces, 16_000, 32_000, 0..32_000).is_err(),
                "unexpected alignment for {raw:?}"
            );
        }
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
