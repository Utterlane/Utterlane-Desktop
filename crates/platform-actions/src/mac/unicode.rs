use crate::{Fallback, Insertion};

pub(super) fn post_utf16_chunks(text: &str, mut post: impl FnMut(&[u16]) -> bool) -> Insertion {
    // Keep the Quartz Unicode payload within 20 UTF-16 units and never split a surrogate pair between events.
    let mut units = [0; 20];
    let mut chars = text.chars().peekable();
    let mut posted = false;
    while chars.peek().is_some() {
        let mut len = 0;
        while let Some(c) = chars.next_if(|c| c.len_utf16() <= units.len() - len) {
            len += c.encode_utf16(&mut units[len..]).len();
        }
        if !post(&units[..len]) {
            return if posted {
                Insertion::Unconfirmed
            } else {
                Insertion::Fallback(Fallback::InputBlocked)
            };
        }
        posted = true;
    }
    Insertion::Submitted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quartz_chunks_preserve_surrogates_at_the_utf16_limit() {
        let mut chunks = Vec::new();
        let text = "1234567890123456789🌍e\u{301} ";
        let result = post_utf16_chunks(text, |units| {
            chunks.push(units.to_vec());
            true
        });
        assert_eq!(result, Insertion::Submitted);
        assert_eq!(
            chunks[0],
            "1234567890123456789".encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(chunks[1], [0xd83c, 0xdf0d, 0x0065, 0x0301, 0x0020]);
        assert_eq!(chunks.len(), 2);
    }

    #[test]
    fn quartz_stops_after_refusal_and_distinguishes_a_possible_prefix() {
        let text = "123456789012345678901234567890123456789012345678901";
        for (accept, expected) in [
            (0, Insertion::Fallback(Fallback::InputBlocked)),
            (1, Insertion::Unconfirmed),
        ] {
            let mut calls = 0;
            let result = post_utf16_chunks(text, |_| {
                calls += 1;
                calls <= accept
            });
            assert_eq!(result, expected);
            assert_eq!(calls, accept + 1);
        }
    }
}
