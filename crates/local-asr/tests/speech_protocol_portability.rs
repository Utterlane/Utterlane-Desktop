#[allow(dead_code)]
#[path = "../src/speech_protocol.rs"]
mod speech_protocol;

use speech_protocol::{
    CAPTION_PROTOCOL_ENV, FULL_TIMING_ENV, OWNERSHIP_PROTOCOL_ENV, PCM_PROGRESS_ENV, PCM_TIMING_ENV, WORD_ENDS_ENV,
};

// Keep this import contract active when the test is only compiled for another target.
const _: [&str; 6] = [
    CAPTION_PROTOCOL_ENV,
    OWNERSHIP_PROTOCOL_ENV,
    WORD_ENDS_ENV,
    FULL_TIMING_ENV,
    PCM_TIMING_ENV,
    PCM_PROGRESS_ENV,
];

#[test]
fn shared_speech_protocol_has_no_conditional_compilation() {
    let source = include_str!("../src/speech_protocol.rs");
    assert!(
        !source
            .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
            .any(|token| matches!(token, "cfg" | "cfg_attr")),
        "Keep platform conditions in the native loading, path and spawn code"
    );
}
