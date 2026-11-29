use regex::{Regex, RegexBuilder};

/// Compile on settings change. Input is literal spelling, never user-provided
/// regex syntax. Run on committed text, off the microphone callback thread.
pub struct Vocabulary {
    pattern: Option<Regex>,
    replacements: Vec<String>,
}

impl Vocabulary {
    pub fn new(corrections: &[(String, String)]) -> Result<Self, regex::Error> {
        let mut rules: Vec<_> = corrections
            .iter()
            .filter(|(heard, _)| !heard.is_empty())
            .collect();
        rules.sort_by_key(|(heard, _)| std::cmp::Reverse(heard.len()));
        let source = rules
            .iter()
            .map(|(heard, _)| format!("({})", regex::escape(heard)))
            .collect::<Vec<_>>()
            .join("|");
        let pattern = if source.is_empty() {
            None
        } else {
            Some(RegexBuilder::new(&source).case_insensitive(true).build()?)
        };
        Ok(Self {
            pattern,
            replacements: rules
                .into_iter()
                .map(|(_, written)| written.clone())
                .collect(),
        })
    }

    pub fn apply(&self, text: &str) -> String {
        let Some(pattern) = &self.pattern else {
            return text.to_owned();
        };
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut result = String::with_capacity(text.len());
        let mut copied = 0;
        for matched in pattern.captures_iter(text) {
            let span = matched.get(0).unwrap();
            if text[..span.start()].chars().next_back().is_some_and(word)
                || text[span.end()..].chars().next().is_some_and(word)
            {
                continue;
            }
            let index = (1..matched.len())
                .find(|i| matched.get(*i).is_some())
                .unwrap()
                - 1;
            result.push_str(&text[copied..span.start()]);
            result.push_str(&self.replacements[index]);
            copied = span.end();
        }
        result.push_str(&text[copied..]);
        result
    }
}
