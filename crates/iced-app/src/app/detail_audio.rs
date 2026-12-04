use super::{App, Request, playback::{Playback, PlaybackFormat, PlaybackSelection, PlaybackSnapshot, PlaybackSource, PlaybackStatus}};
use std::time::Duration;
use utterlane_controller::service::{PlaybackFile, PlaybackLoadError};
use utterlane_desktop::{retention::AudioFormat, transcription::PlaybackTrack};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    Imported,
    Track(u16),
    All,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Action {
    Play(Source),
    Pause,
    Stop,
    Seek(Source, f64),
}

#[derive(Default)]
pub(crate) struct DetailAudio {
    pub(crate) metadata: Vec<PlaybackTrack>,
    pub(crate) inventory_loaded: bool,
    player: Option<Playback>,
    sources: Vec<Source>,
    loaded_all: bool,
    pending: Option<Preparation>,
    pub(crate) notice: String,
    pub(crate) original_notice: String,
}

struct Preparation {
    request: u64,
    source: Source,
    position: Option<Duration>,
    play: bool,
    cancel: local_asr::Cancellation,
}

impl Drop for Preparation {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl DetailAudio {
    pub(crate) fn source_info(&self, source: Source) -> Option<super::playback::PlaybackSourceInfo> {
        let PlaybackSelection::Source(index) = self.select(source)? else { return None };
        self.player.as_ref()?.snapshot().sources.get(index).cloned()
    }

    pub(crate) fn snapshot(&self) -> Option<(Source, PlaybackSnapshot)> {
        let snapshot = self.player.as_ref()?.snapshot();
        let selection = match snapshot.selection {
            PlaybackSelection::All => Source::All,
            PlaybackSelection::Source(index) => *self.sources.get(index)?,
        };
        Some((selection, snapshot))
    }

    pub(crate) fn polling(&self) -> bool {
        self.pending.is_some() || self.snapshot().is_some_and(|(_, snapshot)| {
            matches!(snapshot.status, PlaybackStatus::Loading | PlaybackStatus::Buffering | PlaybackStatus::Playing)
        })
    }

    pub(crate) fn opening(&self, source: Source) -> bool {
        self.pending.as_ref().is_some_and(|pending| pending.source == source)
    }

    fn select(&self, source: Source) -> Option<PlaybackSelection> {
        if source == Source::All {
            return (self.loaded_all && !self.sources.is_empty()).then_some(PlaybackSelection::All);
        }
        self.sources.iter().position(|&entry| entry == source).map(PlaybackSelection::Source)
    }
}

impl App {
    pub(super) fn detail_audio_action(&mut self, action: Action) {
        if self.quitting { return; }
        let Some(detail) = &self.detail else { return };
        let (source, position, should_play) = match action {
            Action::Pause => {
                if let Some(player) = &self.detail_audio.player { player.pause(); }
                if let Some(pending) = &mut self.detail_audio.pending { pending.play = false; }
                return;
            }
            Action::Stop => {
                if let Some(player) = &self.detail_audio.player { player.stop(); }
                self.detail_audio.pending = None;
                self.detail_audio.notice.clear();
                return;
            }
            Action::Play(source) => (source, None, true),
            Action::Seek(source, seconds) => (source, Duration::try_from_secs_f64(seconds).ok(), false),
        };
        if let Some(player) = &self.detail_audio.player
            && let Some(selection) = self.detail_audio.select(source)
            && player.snapshot().status != PlaybackStatus::Failed
        {
            if player.snapshot().selection != selection { player.select(selection); }
            if let Some(position) = position { player.seek(position); }
            if should_play { player.play(); }
            return;
        }
        if let Some(pending) = &mut self.detail_audio.pending
            && pending.source == source
        {
            if position.is_some() { pending.position = position; }
            pending.play |= should_play;
            return;
        }
        self.detail_audio.pending = None;
        self.detail_audio.player = None;
        self.detail_audio.loaded_all = false;
        let id = detail.id.clone();
        self.sequence = self.sequence.wrapping_add(1);
        let cancel = local_asr::Cancellation::default();
        let track = match source { Source::Track(track) => Some(track), _ => None };
        if self.runtime.as_ref().is_some_and(|runtime| {
            runtime.tx.send(Request::PreparePlayback { id, request: self.sequence, track, cancel: cancel.clone() }).is_ok()
        }) {
            self.detail_audio.pending = Some(Preparation {
                request: self.sequence, source, position, play: should_play, cancel,
            });
            self.detail_audio.notice = "Opening audio…".into();
        } else {
            self.detail_audio.notice = "The workspace service is unavailable. Reopen Utterlane to play this audio.".into();
        }
    }

    pub(super) fn detail_audio_ready(&mut self, id: &str, request: u64, result: Result<Vec<PlaybackFile>, PlaybackLoadError>) {
        let Some(detail) = self.detail.as_mut().filter(|detail| detail.id == id) else { return };
        let Some(preparation) = self.detail_audio.pending.take_if(|pending| pending.request == request) else { return };
        let files = match result {
            Ok(files) => files,
            Err(PlaybackLoadError::OriginalUnavailable(error)) => {
                if let Some(original) = detail.original.as_mut() {
                    original.available = false;
                }
                self.detail_audio.notice = format!("Could not play the original: {error}");
                return;
            }
            Err(PlaybackLoadError::Other(error)) => {
                self.detail_audio.notice = format!("Audio unavailable: {error}");
                return;
            }
        };
        let mut sources = Vec::with_capacity(files.len());
        self.detail_audio.loaded_all = preparation.source == Source::All;
        self.detail_audio.sources.clear();
        for file in files {
            let (source, format, label, offset, duration_hint) = if let Some(track) = file.track {
                let metadata = self.detail_audio.metadata.iter().find(|entry| entry.ordinal == track);
                let format = match file.format {
                    AudioFormat::Wav => PlaybackFormat::Wav,
                    AudioFormat::M4aAacLc => PlaybackFormat::Media,
                };
                (
                    Source::Track(track), format,
                    metadata.map(|info| info.label.clone()).unwrap_or_else(|| format!("Track {}", u32::from(track) + 1)),
                    metadata.map(|info| info.offset).unwrap_or_default(),
                    file.duration.or_else(|| metadata.and_then(|info| info.duration)),
                )
            } else {
                let Some(original) = &detail.original else { continue };
                let path = original.reference.path();
                let label = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
                let format = if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("wav")) {
                    PlaybackFormat::Auto
                } else {
                    PlaybackFormat::Media
                };
                (Source::Imported, format, label, Duration::ZERO, None)
            };
            sources.push(PlaybackSource { file: file.file, label, offset, format, duration_hint });
            self.detail_audio.sources.push(source);
        }
        let Some(selection) = self.detail_audio.select(preparation.source) else {
            self.detail_audio.notice = "The selected audio is no longer available. Try an individual source.".into();
            return;
        };
        let missing = preparation.source == Source::All && sources.len() < self.audio_tracks.len();
        match Playback::start(sources) {
            Ok(player) => {
                player.select(selection);
                if let Some(position) = preparation.position { player.seek(position); }
                if preparation.play { player.play(); }
                self.detail_audio.player = Some(player);
                self.detail_audio.notice = if missing {
                    "Some retained sources could not be opened. Playback uses the available audio.".into()
                } else {
                    String::new()
                };
            }
            Err(error) => self.detail_audio.notice = format!("Could not open audio: {error}"),
        }
    }
}
