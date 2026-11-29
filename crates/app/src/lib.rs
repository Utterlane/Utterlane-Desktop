//! Local workspace controller for capture, recovery, transcription jobs and Notes. This crate has no graphical entry point.
mod recovery;
pub mod service;
#[cfg(test)]
mod service_tests;
