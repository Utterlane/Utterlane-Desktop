/// Select the newest caption text without changing the transcript used for History or delivery.
pub fn tail(text: &str, max_chars: usize) -> &str {
    let text = text.trim_end();
    let mut start = text.len();
    let mut lines = 1;
    for (index, ch) in text.char_indices().rev().take(max_chars) {
        if ch == '\n' {
            lines += 1;
            if lines > 2 {
                break;
            }
        }
        start = index;
    }
    let suffix = text[start..].trim_start();
    if start == 0
        || suffix.len() < text.len() - start
        || text[..start].ends_with(char::is_whitespace)
    {
        return suffix;
    }
    // Prefer an intact word; scripts without spaces can use the entire Unicode-safe suffix.
    suffix
        .split_once(char::is_whitespace)
        .map_or(suffix, |(_, rest)| rest.trim_start())
}

#[cfg(test)]
mod tests {
    use super::tail;

    #[test]
    fn the_hud_keeps_recent_lines_and_words_without_splitting_utf8() {
        assert_eq!(tail("one\ntwo\n今日", 20), "two\n今日");
        assert_eq!(tail("Old caption and recent words", 13), "recent words");
        assert_eq!(tail("今天天气真好", 3), "气真好");
        assert_eq!(tail("last", 0), "");
        assert_eq!(tail("short", 8), "short");
    }
}
