use std::{io, ops::Range};

/// Keep all subwords together. The original decode is an independent guard against incomplete native token results.
pub(super) fn select<'a>(
    raw: &str,
    pieces: impl IntoIterator<Item = (&'a [u8], i64)>,
    rate: u32,
    frames: u32,
    owned: Range<u32>,
) -> io::Result<String> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Incomplete native word timing");
    let mut all = Vec::new();
    let mut selected = Vec::new();
    let mut keep = false;
    let mut previous = 0;
    for (bytes, centiseconds) in pieces {
        let start = u64::try_from(centiseconds).ok()
            .and_then(|time| time.checked_mul(u64::from(rate))).ok_or_else(invalid)?;
        if start < previous || start >= u64::from(frames) * 100 || all.len() + bytes.len() > 8192 {
            return Err(invalid());
        }
        previous = start;
        if all.is_empty() || bytes.first().is_some_and(u8::is_ascii_whitespace) {
            keep = (u64::from(owned.start) * 100..u64::from(owned.end) * 100).contains(&start);
        }
        all.extend_from_slice(bytes);
        if keep {
            selected.extend_from_slice(bytes);
        }
    }
    let full = std::str::from_utf8(&all).map_err(|_| invalid())?;
    if !full.chars().filter(|c| !c.is_whitespace()).eq(raw.chars().filter(|c| !c.is_whitespace())) {
        return Err(invalid());
    }
    Ok(std::str::from_utf8(&selected).map_err(|_| invalid())?.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownership_keeps_complete_words_by_start_on_a_half_open_interval() {
        let pieces = [
            (&b" past"[..], 24), (&b" Joining"[..], 25), (&b"-word"[..], 32),
            (&b" \xc3"[..], 49), (&b"\xa9"[..], 49), (&b" next"[..], 50),
        ];
        let text = select("past Joining-word é next", pieces, 48_000, 36_000, 12_000..24_000).unwrap();
        assert_eq!(text, "Joining-word é");
    }

    #[test]
    fn ownership_refuses_timing_that_could_silently_drop_words() {
        assert!(select("kept missing", [(&b" kept"[..], 0)], 16_000, 16_000, 0..16_000).is_err());
        assert!(select("first last", [(&b" first"[..], 30), (&b" last"[..], 20)], 16_000, 16_000, 0..16_000).is_err());
        assert_eq!(select(" ", [], 16_000, 16_000, 0..16_000).unwrap(), "");
    }
}
