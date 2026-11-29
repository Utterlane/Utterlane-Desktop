use utterlane_desktop::vocabulary::Vocabulary;

#[test]
fn an_ineligible_long_phrase_does_not_consume_a_shorter_whole_word() {
    let rules = [
        ("utter lane".into(), "Utterlane".into()),
        ("utter".into(), "say".into()),
        ("lane".into(), "path".into()),
    ];
    let words = Vocabulary::new(&rules).unwrap();
    assert_eq!(
        words.apply("flutter lane; utter lanes"),
        "flutter path; say lanes"
    );
}

#[test]
fn longest_heard_phrase_wins_without_changing_substrings_or_rewriting_output() {
    let rules = [
        ("utter".into(), "say".into()),
        ("utter lane".into(), "Utterlane".into()),
        ("utterlane".into(), "X".into()),
    ];
    assert_eq!(
        Vocabulary::new(&rules)
            .unwrap()
            .apply("UTTER LANE; utter. Flutter stays. Utterlane."),
        "Utterlane; say. Flutter stays. X."
    );
}

#[test]
fn user_terms_are_literal_and_preserve_surrounding_unicode_text() {
    let rules = [("Écho + 1".into(), "$1".into())];
    assert_eq!(
        Vocabulary::new(&rules)
            .unwrap()
            .apply("Écho + 1, écrit. nécho + 1"),
        "$1, écrit. nécho + 1"
    );
}
