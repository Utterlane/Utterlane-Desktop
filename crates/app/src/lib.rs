//! The same local workspace controller used by the graphical entry point, independent of the window backend.
mod history;
mod recovery;
pub mod service;
#[cfg(test)]
mod service_tests;
