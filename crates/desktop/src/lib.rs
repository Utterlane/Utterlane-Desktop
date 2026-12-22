/// The Desktop product version used for release tags and packages.
pub const PRODUCT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod app_data;
pub mod finalization;
pub mod live;
pub mod live_speakers;
pub mod migration;
pub mod notes;
pub mod recording;
pub mod retention;
pub mod settings;
mod speaker_timeline;
pub mod statistics;
pub mod transcription;
pub mod vocabulary;
