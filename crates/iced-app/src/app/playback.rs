//! History audio playback. Only the worker touches source files or opens a device; its output callback consumes a bounded PCM queue.

use local_asr::Cancellation;
use local_asr::media::{self, PLAYBACK_PCM_RATE, PlaybackPcm};
use std::collections::VecDeque;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::Poll;
use std::thread;
use std::time::Duration;
use utterlane_audio_input::output::{PlaybackOutput, PlaybackPosition};

const WAIT: Duration = Duration::from_millis(5);
const BLOCK: usize = 1024;
const NS_PER_SEC: u128 = 1_000_000_000;

/// One verified, readable file description, handed to playback for its exclusive use. `offset` is relative to the shared selection.
pub(crate) struct PlaybackSource {
    pub file: File,
    pub label: String,
    pub offset: Duration,
    pub format: PlaybackFormat,
    /// Original retained-audio duration, if known. This avoids counting AAC padding and is ignored for legacy WAV.
    pub duration_hint: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaybackFormat {
    /// PCM16 RIFF or RF64 written by the Desktop recorder.
    Wav,
    /// Anything handled by the packaged codec, including imported WAV.
    Media,
    /// Attempt the direct PCM16 WAV reader on a WAV-looking import, then defer other formats to the packaged codec.
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaybackSelection {
    All,
    Source(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaybackStatus {
    Loading,
    Ready,
    Buffering,
    Playing,
    Paused,
    Ended,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlaybackError {
    NoSources,
    Source {
        index: usize,
        label: String,
        message: String,
    },
    Device(String),
}

impl PlaybackError {
    fn source(index: usize, label: &str, error: io::Error) -> Self {
        Self::Source {
            index,
            label: label.to_owned(),
            message: error.to_string(),
        }
    }
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSources => f.write_str("None of the selected audio sources can be played."),
            Self::Source { label, message, .. } => write!(f, "{label}: {message}"),
            Self::Device(error) => write!(f, "Audio output: {error}"),
        }
    }
}

impl std::error::Error for PlaybackError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlaybackSourceInfo {
    pub label: String,
    pub offset: Duration,
    pub duration: Option<Duration>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlaybackSnapshot {
    pub status: PlaybackStatus,
    pub sources: Arc<[PlaybackSourceInfo]>,
    pub selection: PlaybackSelection,
    /// Position and duration use the selected source's own clock, or the shared clock for All.
    pub position: Duration,
    pub duration: Duration,
    pub error: Option<PlaybackError>,
}

/// Owner for one open detail. Dropping it invalidates output immediately; cleanup of files, the device and codec children happens on the worker.
pub(crate) struct Playback {
    shared: Arc<Shared>,
}

impl Playback {
    pub(crate) fn start(sources: Vec<PlaybackSource>) -> io::Result<Self> {
        let shared = Arc::new(Shared::new(&sources));
        let worker = shared.clone();
        thread::Builder::new()
            .name("history-playback".into())
            .spawn(move || supervise(&worker, sources))?;
        Ok(Self { shared })
    }

    pub(crate) fn snapshot(&self) -> PlaybackSnapshot {
        let state = self.shared.lock();
        let mut snapshot = state.snapshot.clone();
        snapshot.position = state.position();
        snapshot
    }

    pub(crate) fn play(&self) {
        let mut state = self.shared.lock();
        if state.closed || state.wants_playback {
            return;
        }
        if state.snapshot.status == PlaybackStatus::Loading {
            state.wants_playback = true;
            return;
        }
        if state.snapshot.duration.is_zero() {
            return;
        }
        self.shared.invalidate();
        if state.snapshot.position >= state.snapshot.duration {
            state.snapshot.position = Duration::ZERO;
        }
        state.wants_playback = true;
        state.snapshot.status = PlaybackStatus::Buffering;
        state.snapshot.error = None;
    }

    pub(crate) fn pause(&self) {
        let mut state = self.shared.lock();
        if !state.closed && state.wants_playback {
            self.shared.invalidate();
            state.wants_playback = false;
            if state.snapshot.status != PlaybackStatus::Loading {
                state.freeze_clock();
                state.snapshot.status = PlaybackStatus::Paused;
            }
        }
    }

    pub(crate) fn stop(&self) {
        let mut state = self.shared.lock();
        if state.closed {
            return;
        }
        if state.snapshot.status == PlaybackStatus::Loading {
            state.wants_playback = false;
            state.snapshot.position = Duration::ZERO;
            return;
        }
        if state.snapshot.duration.is_zero() {
            return;
        }
        self.shared.invalidate();
        state.clock = None;
        state.snapshot.position = Duration::ZERO;
        state.wants_playback = false;
        state.snapshot.status = PlaybackStatus::Ready;
        state.snapshot.error = None;
    }

    pub(crate) fn select(&self, selection: PlaybackSelection) {
        let mut state = self.shared.lock();
        if state.closed || state.snapshot.selection == selection {
            return;
        }
        if matches!(selection, PlaybackSelection::Source(index) if index >= state.snapshot.sources.len())
        {
            return;
        }
        if state.snapshot.status == PlaybackStatus::Loading {
            state.snapshot.selection = selection;
            state.snapshot.position = Duration::ZERO;
            return;
        }
        let duration = selection_duration(&state.snapshot.sources, selection);
        self.shared.invalidate();
        let shared_position = state.position().saturating_add(selection_offset(
            &state.snapshot.sources,
            state.snapshot.selection,
        ));
        let position =
            shared_position.saturating_sub(selection_offset(&state.snapshot.sources, selection));
        state.snapshot.selection = selection;
        state.snapshot.duration = duration;
        if duration.is_zero() {
            state.unavailable_selection();
        } else {
            state.reposition(position);
        }
    }

    /// Seek in All time or in the selected source's local time; requests are coalesced without queueing obsolete decodes.
    pub(crate) fn seek(&self, position: Duration) {
        let mut state = self.shared.lock();
        if state.closed {
            return;
        }
        if state.snapshot.status == PlaybackStatus::Loading {
            state.snapshot.position = position;
            return;
        }
        if state.snapshot.duration.is_zero() {
            return;
        }
        self.shared.invalidate();
        state.reposition(position);
    }

    pub(crate) fn close(&self) {
        let mut state = self.shared.lock();
        if !state.closed {
            self.shared.invalidate();
            state.freeze_clock();
            state.closed = true;
            state.wants_playback = false;
            self.shared.probe_cancel.cancel();
        }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.close();
    }
}

struct Shared {
    generation: Arc<AtomicU64>,
    probe_cancel: Cancellation,
    wake: Condvar,
    control: Mutex<Control>,
}

impl Shared {
    fn new(sources: &[PlaybackSource]) -> Self {
        let info = sources
            .iter()
            .map(|source| PlaybackSourceInfo {
                label: source.label.clone(),
                offset: source.offset,
                duration: None,
                error: None,
            })
            .collect();
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            probe_cancel: Cancellation::default(),
            wake: Condvar::new(),
            control: Mutex::new(Control {
                snapshot: PlaybackSnapshot {
                    status: PlaybackStatus::Loading,
                    sources: info,
                    selection: PlaybackSelection::All,
                    position: Duration::ZERO,
                    duration: Duration::ZERO,
                    error: None,
                },
                wants_playback: false,
                closed: false,
                clock: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Control> {
        self.control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    // Called with the control lock held; a wait cannot miss the notification.
    fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.wake.notify_one();
    }

    fn active(&self, generation: u64) -> bool {
        self.generation.load(Ordering::Acquire) == generation
    }

    fn wait_for_pcm(&self, generation: u64) {
        let state = self.lock();
        if self.active(generation) {
            let _waiting = self.wake.wait_timeout(state, WAIT);
        }
    }
}

struct Control {
    snapshot: PlaybackSnapshot,
    wants_playback: bool,
    closed: bool,
    clock: Option<(PlaybackPosition, u32, u64)>,
}

impl Control {
    fn finish_probe(&mut self, sources: Vec<PlaybackSourceInfo>) {
        self.snapshot.sources = sources.into();
        self.snapshot.duration =
            selection_duration(&self.snapshot.sources, self.snapshot.selection);
        if self.snapshot.duration.is_zero() {
            self.unavailable_selection();
        } else {
            let position = self.snapshot.position;
            self.snapshot.status = PlaybackStatus::Ready;
            self.reposition(position);
        }
    }

    fn position(&self) -> Duration {
        let position =
            self.clock
                .as_ref()
                .map_or(self.snapshot.position, |(clock, rate, start)| {
                    let played = clock.frames();
                    if played == 0 {
                        self.snapshot.position
                    } else {
                        frame_duration(start.saturating_add(played), *rate)
                    }
                });
        position.min(self.snapshot.duration)
    }

    fn freeze_clock(&mut self) {
        self.snapshot.position = self.position();
        self.clock = None;
    }

    fn reposition(&mut self, position: Duration) {
        self.clock = None;
        self.snapshot.position = position.min(self.snapshot.duration);
        self.snapshot.status = if self.snapshot.position == self.snapshot.duration {
            self.wants_playback = false;
            PlaybackStatus::Ended
        } else if self.wants_playback {
            PlaybackStatus::Buffering
        } else if self.snapshot.status == PlaybackStatus::Ready {
            PlaybackStatus::Ready
        } else {
            PlaybackStatus::Paused
        };
        self.snapshot.error = None;
    }

    fn unavailable_selection(&mut self) {
        self.clock = None;
        self.wants_playback = false;
        self.snapshot.position = Duration::ZERO;
        self.snapshot.status = PlaybackStatus::Failed;
        self.snapshot.error = Some(match self.snapshot.selection {
            PlaybackSelection::All => PlaybackError::NoSources,
            PlaybackSelection::Source(index) => {
                let info = &self.snapshot.sources[index];
                PlaybackError::Source {
                    index,
                    label: info.label.clone(),
                    message: info
                        .error
                        .clone()
                        .unwrap_or_else(|| "No playable audio.".to_owned()),
                }
            }
        });
    }
}

fn selection_offset(sources: &[PlaybackSourceInfo], selection: PlaybackSelection) -> Duration {
    match selection {
        PlaybackSelection::All => Duration::ZERO,
        PlaybackSelection::Source(index) => sources
            .get(index)
            .map_or(Duration::ZERO, |source| source.offset),
    }
}

fn selection_duration(sources: &[PlaybackSourceInfo], selection: PlaybackSelection) -> Duration {
    match selection {
        PlaybackSelection::All => sources
            .iter()
            .filter_map(|source| Some(source.offset.saturating_add(source.duration?)))
            .max()
            .unwrap_or_default(),
        PlaybackSelection::Source(index) => sources
            .get(index)
            .and_then(|source| source.duration)
            .unwrap_or_default(),
    }
}

#[derive(Clone, Copy)]
struct Request {
    generation: u64,
    selection: PlaybackSelection,
    position: Duration,
}

fn supervise(shared: &Shared, inputs: Vec<PlaybackSource>) {
    let mut tracks = Vec::with_capacity(inputs.len());
    let mut info = Vec::with_capacity(inputs.len());
    for input in inputs {
        if shared.probe_cancel.check().is_err() {
            return;
        }
        let probe = Format::probe(&input, &shared.probe_cancel);
        info.push(PlaybackSourceInfo {
            label: input.label.clone(),
            offset: input.offset,
            duration: probe.as_ref().ok().map(|format| format.duration()),
            error: probe.as_ref().err().map(ToString::to_string),
        });
        tracks.push(TrackSource {
            input,
            format: probe.ok(),
        });
    }
    let mut state = shared.lock();
    if state.closed {
        return;
    }
    state.finish_probe(info);
    loop {
        while !state.closed && !state.wants_playback {
            state = shared
                .wake
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        if state.closed {
            return;
        }
        let request = Request {
            generation: shared.generation.load(Ordering::Acquire),
            selection: state.snapshot.selection,
            position: state.snapshot.position,
        };
        drop(state);
        let result = play_request(shared, &tracks, request);
        state = shared.lock();
        if !shared.active(request.generation) {
            continue;
        }
        state.freeze_clock();
        state.wants_playback = false;
        match result {
            Ok(()) => {
                state.snapshot.position = state.snapshot.duration;
                state.snapshot.status = PlaybackStatus::Ended;
            }
            Err(error) => {
                state.snapshot.status = PlaybackStatus::Failed;
                state.snapshot.error = Some(error);
            }
        }
    }
}

fn play_request(
    shared: &Shared,
    tracks: &[TrackSource],
    request: Request,
) -> Result<(), PlaybackError> {
    let active = request.generation;
    if !shared.active(active) {
        return Ok(());
    }
    let mut output =
        PlaybackOutput::open(shared.generation.clone(), active).map_err(PlaybackError::Device)?;
    let rate = output.sample_rate();
    let start_frame = time_frames(request.position, rate);
    let mut mixer = Mixer::new(tracks, request.selection, rate, start_frame)?;
    {
        let mut state = shared.lock();
        if !shared.active(active) {
            return Ok(());
        }
        state.clock = Some((output.position(), rate, start_frame));
    }
    let mut buffer = Vec::with_capacity(BLOCK);
    let mut started = false;
    let mut eof = false;
    let mut last_status = PlaybackStatus::Buffering;
    while shared.active(active) {
        if let Some(error) = output.error() {
            return Err(PlaybackError::Device(error));
        }
        if eof && output.drained() {
            return Ok(());
        }
        let available = output.available();
        let mut render = Rendered::More;
        if !eof && available != 0 {
            buffer.clear();
            render = mixer.read(&mut buffer, available.min(BLOCK))?;
            let pushed = output.push(&buffer);
            debug_assert_eq!(
                pushed,
                buffer.len(),
                "a single producer cannot lose capacity to its consumer"
            );
            if render == Rendered::End {
                eof = true;
                output.end_input();
            }
            let queued = output.capacity() - output.available();
            let primed = queued >= (rate as usize / 30).max(1);
            if !started && (eof || primed || (render == Rendered::Pending && queued != 0)) {
                if !shared.active(active) {
                    return Ok(());
                }
                output.start().map_err(PlaybackError::Device)?;
                started = true;
            }
        }
        let buffering =
            !started || (render == Rendered::Pending && output.available() == output.capacity());
        let status = if buffering {
            PlaybackStatus::Buffering
        } else {
            PlaybackStatus::Playing
        };
        if status != last_status {
            let mut state = shared.lock();
            if shared.active(active) {
                state.snapshot.status = status;
                last_status = status;
            }
        }
        if eof || available == 0 || render == Rendered::Pending {
            shared.wait_for_pcm(active);
        }
    }
    Ok(())
}

fn frame_duration(frames: u64, rate: u32) -> Duration {
    let rate = u64::from(rate);
    Duration::new(
        frames / rate,
        ((frames % rate) * 1_000_000_000 / rate) as u32,
    )
}

fn time_frames(time: Duration, rate: u32) -> u64 {
    let frames = (time.as_nanos() * u128::from(rate)).div_ceil(NS_PER_SEC);
    frames.min(u128::from(u64::MAX)) as u64
}

struct TrackSource {
    input: PlaybackSource,
    format: Option<Format>,
}

#[derive(Clone, Copy)]
enum Format {
    Wav(Wav),
    Media {
        duration: Duration,
        frames: u64,
        verify_eof: bool,
    },
}

impl Format {
    fn probe(input: &PlaybackSource, cancel: &Cancellation) -> io::Result<Self> {
        cancel.check()?;
        let metadata = input.file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The audio source is not a regular file.",
            ));
        }
        if input.format != PlaybackFormat::Media {
            match Wav::parse(&mut input.file.try_clone()?, metadata.len(), cancel) {
                Ok(wav) => return Ok(Self::Wav(wav)),
                Err(error)
                    if input.format == PlaybackFormat::Auto
                        && error.kind() != io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        match input.duration_hint.filter(|duration| !duration.is_zero()) {
            Some(duration) => {
                media::probe_playback(input.file.try_clone()?, cancel)?;
                Ok(Self::Media {
                    duration,
                    frames: time_frames(duration, PLAYBACK_PCM_RATE),
                    verify_eof: false,
                })
            }
            None => {
                let frames =
                    media::decoded_frames_16k_cancellable(input.file.try_clone()?, cancel)?;
                Ok(Self::Media {
                    duration: frame_duration(frames, PLAYBACK_PCM_RATE),
                    frames,
                    verify_eof: true,
                })
            }
        }
    }

    fn duration(self) -> Duration {
        match self {
            Self::Wav(wav) => frame_duration(wav.frames, wav.rate),
            Self::Media { duration, .. } => duration,
        }
    }

    fn clock(self) -> (u64, u32) {
        match self {
            Self::Wav(wav) => (wav.frames, wav.rate),
            Self::Media { frames, .. } => (frames, PLAYBACK_PCM_RATE),
        }
    }

    fn reader(self, file: &File, frame: u64) -> io::Result<Reader> {
        let mut file = file.try_clone()?;
        match self {
            Self::Wav(wav) => {
                file.seek(SeekFrom::Start(wav.data + frame * u64::from(wav.align)))?;
                Ok(Reader::Wav {
                    file,
                    wav,
                    remaining: wav.frames - frame,
                    bytes: vec![0; usize::from(wav.align) * BLOCK],
                })
            }
            Self::Media {
                frames, verify_eof, ..
            } => Ok(Reader::Media {
                decoder: PlaybackPcm::start(file, frame, !verify_eof)?,
                remaining: verify_eof.then_some(frames - frame),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Wav {
    rate: u32,
    align: u16,
    frames: u64,
    data: u64,
}

impl Wav {
    fn parse(
        reader: &mut (impl Read + Seek),
        bytes: u64,
        cancel: &Cancellation,
    ) -> io::Result<Self> {
        use io::ErrorKind::{InvalidData, Unsupported};
        let invalid = |message| io::Error::new(InvalidData, message);
        reader.rewind()?;
        let mut riff = [0; 12];
        reader.read_exact(&mut riff)?;
        let rf64 = &riff[..4] == b"RF64";
        if (!rf64 && &riff[..4] != b"RIFF") || &riff[8..] != b"WAVE" {
            return Err(io::Error::new(
                Unsupported,
                "The audio is not a RIFF or RF64 WAV file.",
            ));
        }
        let mut end = u64::from(u32::from_le_bytes(riff[4..8].try_into().unwrap())) + 8;
        let mut at = 12;
        let mut data_size = None;
        if rf64 {
            let mut ds64 = [0; 36];
            reader.read_exact(&mut ds64)?;
            let size = u64::from(u32::from_le_bytes(ds64[4..8].try_into().unwrap()));
            if &ds64[..4] != b"ds64" || size < 28 {
                return Err(invalid("The RF64 audio size record is missing."));
            }
            at += 8 + size + size % 2;
            end = u64::from_le_bytes(ds64[8..16].try_into().unwrap())
                .checked_add(8)
                .ok_or_else(|| invalid("The RF64 audio length is invalid."))?;
            data_size = Some(u64::from_le_bytes(ds64[16..24].try_into().unwrap()));
        }
        if at > end || end > bytes {
            return Err(invalid("The WAV file is incomplete."));
        }
        let mut format = None;
        let mut data = None;
        while end - at >= 8 {
            cancel.check()?;
            reader.seek(SeekFrom::Start(at))?;
            let mut chunk = [0; 8];
            reader.read_exact(&mut chunk)?;
            let name = &chunk[..4];
            let length = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
            let length = if rf64 && name == b"data" && length == u32::MAX {
                data_size.expect("RF64 ds64 size")
            } else {
                u64::from(length)
            };
            at += 8;
            if length > end - at {
                return Err(invalid("The WAV audio chunk is incomplete."));
            }
            if name == b"fmt " && format.is_none() {
                format = Some(Self::read_format(reader, length)?);
            } else if name == b"data" && data.is_none() {
                data = Some((at, length));
            }
            if let (Some((rate, _, align)), Some((data, length))) = (format, data) {
                if length == 0 || length % u64::from(align) != 0 {
                    return Err(invalid("The WAV audio has no complete sample frames."));
                }
                return Ok(Self {
                    rate,
                    align,
                    frames: length / u64::from(align),
                    data,
                });
            }
            at += length;
            // Odd RIFF chunks carry a pad byte outside their declared size.
            if length % 2 != 0 {
                if at == end {
                    break;
                }
                at += 1;
            }
        }
        Err(invalid("The WAV file is missing its format or audio data."))
    }

    fn read_format(reader: &mut impl Read, length: u64) -> io::Result<(u32, u16, u16)> {
        if length < 16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The WAV format record is incomplete.",
            ));
        }
        let mut base = [0; 16];
        reader.read_exact(&mut base)?;
        let word = |at| u16::from_le_bytes([base[at], base[at + 1]]);
        let kind = word(0);
        let channels = word(2);
        let rate = u32::from_le_bytes(base[4..8].try_into().unwrap());
        let align = word(12);
        let mut pcm = kind == 1;
        if kind == 0xfffe && length >= 40 {
            let mut extension = [0; 24];
            reader.read_exact(&mut extension)?;
            // KSDATAFORMAT_SUBTYPE_PCM, with 16 significant bits in a 16-bit container.
            pcm = u16::from_le_bytes(extension[..2].try_into().unwrap()) >= 22
                && u16::from_le_bytes(extension[2..4].try_into().unwrap()) == 16
                && extension[8..] == [1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113];
        }
        if !pcm
            || word(14) != 16
            || !(1..=64).contains(&channels)
            || !(1..=768_000).contains(&rate)
            || align != channels * 2
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This WAV format requires the packaged audio codec.",
            ));
        }
        Ok((rate, channels, align))
    }
}

type Frame = [f32; 2];

enum Reader {
    Wav {
        file: File,
        wav: Wav,
        remaining: u64,
        bytes: Vec<u8>,
    },
    Media {
        decoder: PlaybackPcm,
        remaining: Option<u64>,
    },
}

impl Reader {
    fn append(&mut self, frames: &mut VecDeque<Frame>) -> Poll<io::Result<bool>> {
        let appended = match self {
            Self::Wav {
                file,
                wav,
                remaining,
                bytes,
            } => {
                let count = (*remaining).min(BLOCK as u64) as usize;
                let bytes = &mut bytes[..count * usize::from(wav.align)];
                file.read_exact(bytes)?;
                frames.extend(bytes.chunks_exact(usize::from(wav.align)).map(wav_frame));
                *remaining -= count as u64;
                count != 0
            }
            Self::Media { decoder, remaining } => {
                let Some(block) = std::task::ready!(Self::media_block(decoder, remaining))? else {
                    return Poll::Ready(Ok(false));
                };
                frames.extend(block.into_iter().map(|sample| [pcm_float(sample); 2]));
                true
            }
        };
        Poll::Ready(Ok(appended))
    }

    fn finish(&mut self) -> Poll<io::Result<()>> {
        if let Self::Media {
            decoder,
            remaining: remaining @ Some(_),
        } = self
        {
            while std::task::ready!(Self::media_block(decoder, remaining))?.is_some() {}
        }
        Poll::Ready(Ok(()))
    }

    fn media_block(
        decoder: &mut PlaybackPcm,
        remaining: &mut Option<u64>,
    ) -> Poll<io::Result<Option<Vec<i16>>>> {
        let block = std::task::ready!(decoder.poll())?;
        if let Some(remaining) = remaining {
            let count = block.as_ref().map_or(0, |block| block.len() as u64);
            if count > *remaining || (block.is_none() && *remaining != 0) {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "The audio length changed after it was loaded.",
                )));
            }
            *remaining -= count;
        }
        Poll::Ready(Ok(block))
    }
}

fn pcm_float(sample: i16) -> f32 {
    f32::from(sample) / 32_768.0
}

fn wav_frame(bytes: &[u8]) -> Frame {
    let mut samples = bytes
        .chunks_exact(2)
        .map(|pair| pcm_float(i16::from_le_bytes([pair[0], pair[1]])));
    let first = samples.next().expect("PCM frame has channels");
    match samples.next() {
        None => [first; 2],
        Some(right) if bytes.len() == 4 => [first, right],
        // Legacy WAV has no channel map for more than two channels; preserve contributions without guessing speaker layout.
        Some(second) => [(first + second + samples.sum::<f32>()) / (bytes.len() / 2) as f32; 2],
    }
}

struct Cursor {
    reader: Reader,
    first: u64,
    pending: VecDeque<Frame>,
}

impl Cursor {
    fn sample(&mut self, index: u64, fraction: f32, interpolate: bool) -> Poll<io::Result<Frame>> {
        let needed = 1 + usize::from(interpolate);
        loop {
            let older = (index - self.first).min(self.pending.len() as u64);
            self.pending.drain(..older as usize);
            self.first += older;
            if self.pending.len() >= needed {
                let [left, right] = self.pending[0];
                return if interpolate {
                    let [next_left, next_right] = self.pending[1];
                    Poll::Ready(Ok([
                        left + (next_left - left) * fraction,
                        right + (next_right - right) * fraction,
                    ]))
                } else {
                    Poll::Ready(Ok([left, right]))
                };
            }
            if !std::task::ready!(self.reader.append(&mut self.pending))? {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "The audio ended before its reported duration.",
                )));
            }
        }
    }
}

struct Track<'a> {
    index: usize,
    label: &'a str,
    start: u64,
    end: u64,
    rate: u32,
    frames: u64,
    cursor: Option<Cursor>,
}

impl Track<'_> {
    fn sample(
        &mut self,
        output_frame: u64,
        output_rate: u32,
    ) -> Poll<Result<Frame, PlaybackError>> {
        let Some(cursor) = &mut self.cursor else {
            return Poll::Ready(Ok([0.0; 2]));
        };
        let source_error = |error| PlaybackError::source(self.index, self.label, error);
        if output_frame >= self.end {
            std::task::ready!(cursor.reader.finish()).map_err(source_error)?;
            self.cursor = None;
            return Poll::Ready(Ok([0.0; 2]));
        }
        if output_frame < self.start {
            return Poll::Ready(Ok([0.0; 2]));
        }
        let (index, fraction) = source_frame(output_frame - self.start, output_rate, self.rate);
        cursor
            .sample(index, fraction, fraction != 0.0 && index + 1 < self.frames)
            .map(|result| result.map_err(source_error))
    }
}

fn source_frame(frame: u64, output_rate: u32, input_rate: u32) -> (u64, f32) {
    let source = u128::from(frame) * u128::from(input_rate);
    let output = u128::from(output_rate);
    let index = (source / output).min(u128::from(u64::MAX)) as u64;
    (index, (source % output) as f32 / output_rate as f32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rendered {
    More,
    Pending,
    End,
}

struct Mixer<'a> {
    tracks: Vec<Track<'a>>,
    rate: u32,
    position: u64,
    end: u64,
}

impl<'a> Mixer<'a> {
    fn new(
        sources: &'a [TrackSource],
        selection: PlaybackSelection,
        rate: u32,
        position: u64,
    ) -> Result<Self, PlaybackError> {
        let mut tracks = Vec::new();
        let mut end = 0;
        for (index, source) in sources.iter().enumerate() {
            let Some(format) = source.format else {
                continue;
            };
            let offset = match selection {
                PlaybackSelection::All => source.input.offset,
                PlaybackSelection::Source(wanted) if wanted == index => Duration::ZERO,
                PlaybackSelection::Source(_) => continue,
            };
            let begin = time_frames(offset, rate);
            let stop = time_frames(offset.saturating_add(format.duration()), rate);
            end = end.max(stop);
            if position >= stop || begin >= stop {
                continue;
            }
            let (frames, source_rate) = format.clock();
            let (first, _) = source_frame(position.saturating_sub(begin), rate, source_rate);
            let reader = format
                .reader(&source.input.file, first)
                .map_err(|error| PlaybackError::source(index, &source.input.label, error))?;
            tracks.push(Track {
                index,
                label: &source.input.label,
                start: begin,
                end: stop,
                rate: source_rate,
                frames,
                cursor: Some(Cursor {
                    reader,
                    first,
                    pending: VecDeque::new(),
                }),
            });
        }
        Ok(Self {
            tracks,
            rate,
            position,
            end,
        })
    }

    fn read(&mut self, out: &mut Vec<Frame>, limit: usize) -> Result<Rendered, PlaybackError> {
        for _ in 0..=limit {
            let at_end = self.position >= self.end;
            if !at_end && out.len() == limit {
                break;
            }
            let mut mixed = [0.0; 2];
            for track in &mut self.tracks {
                // A late decoder pauses the shared clock, so a ready source cannot race ahead during a seek.
                let Poll::Ready(sample) = track.sample(self.position, self.rate) else {
                    return Ok(Rendered::Pending);
                };
                let [left, right] = sample?;
                mixed[0] += left;
                mixed[1] += right;
            }
            if at_end {
                return Ok(Rendered::End);
            }
            out.push(mixed.map(|sample| sample.clamp(-1.0, 1.0)));
            self.position += 1;
        }
        Ok(Rendered::More)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn wav(samples: &[i16], rate: u32, channels: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        let size = (samples.len() * 2) as u32;
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(48 + size).to_le_bytes());
        bytes.extend_from_slice(b"WAVEJUNK\x03\0\0\0abc\0fmt \x10\0\0\0\x01\0");
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(b"\x10\0data");
        bytes.extend_from_slice(&size.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    fn source(
        samples: &[i16],
        rate: u32,
        channels: u16,
        label: &str,
        offset_ms: u64,
    ) -> PlaybackSource {
        let mut file = tempfile::tempfile().unwrap();
        // Leave the handle at EOF, as it might be after independent identity checks.
        file.write_all(&wav(samples, rate, channels)).unwrap();
        PlaybackSource {
            file,
            label: label.into(),
            offset: Duration::from_millis(offset_ms),
            format: PlaybackFormat::Wav,
            duration_hint: None,
        }
    }

    #[test]
    fn legacy_wav_preserves_stereo_and_mixes_an_offset_mono_track_on_one_clock() {
        let mic = source(&[8192, -8192, 8192, -8192], 1000, 2, "Mic", 0);
        let system = source(&[16384, -8192], 1000, 1, "System", 1);
        let sources = [mic, system].map(|source| {
            let media = Format::probe(&source, &Cancellation::default()).unwrap();
            TrackSource {
                input: source,
                format: Some(media),
            }
        });
        let mut mixer = Mixer::new(&sources, PlaybackSelection::All, 1000, 0).unwrap();
        let mut output = Vec::new();
        assert_eq!(mixer.read(&mut output, 8).unwrap(), Rendered::End);
        assert_eq!(output, [[0.25, -0.25], [0.75, 0.25], [-0.25, -0.25]]);
    }

    #[test]
    fn solo_seek_uses_source_time_and_resamples_at_the_device_clock() {
        let source = source(&[8192, 16384, 0], 1000, 1, "Mic", 250);
        let format = Format::probe(&source, &Cancellation::default()).unwrap();
        let sources = [TrackSource {
            input: source,
            format: Some(format),
        }];
        let mut mixer = Mixer::new(&sources, PlaybackSelection::Source(0), 2000, 2).unwrap();
        let mut output = Vec::new();
        assert_eq!(mixer.read(&mut output, 8).unwrap(), Rendered::End);
        assert_eq!(output, [[0.5, 0.5], [0.25, 0.25], [0.0, 0.0], [0.0, 0.0]]);
    }

    #[test]
    fn truncated_riff_does_not_probe_as_playable() {
        let mut bytes = wav(&[8192, 32767], 8000, 1);
        bytes.pop();
        let len = bytes.len() as u64;
        assert_eq!(
            Wav::parse(&mut Cursor::new(bytes), len, &Cancellation::default())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn rf64_accepts_ds64_sizes_and_a_seekable_pcm_payload() {
        let mut bytes = b"RF64\xff\xff\xff\xffWAVEds64\x1c\0\0\0".to_vec();
        bytes.extend_from_slice(&76u64.to_le_bytes());
        bytes.extend_from_slice(&4u64.to_le_bytes());
        bytes.extend_from_slice(&2u64.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&wav(&[8192, 16384], 8000, 1)[24..]);
        bytes[76..80].copy_from_slice(&u32::MAX.to_le_bytes());
        let len = bytes.len() as u64;
        let format = Wav::parse(&mut Cursor::new(bytes), len, &Cancellation::default()).unwrap();
        assert_eq!((format.data, format.rate, format.frames), (80, 8000, 2));
    }

    #[test]
    fn probe_finishes_without_a_device_and_unreadable_sources_preserve_playable_siblings() {
        let mut bad = source(&[8192], 8000, 1, "Broken", 0);
        bad.file = tempfile::tempfile().unwrap();
        let good = source(&[8192; 8], 8000, 1, "Mic", 20);
        let engine = Playback::start(vec![bad, good]).unwrap();
        let now = std::time::Instant::now();
        while engine.snapshot().status == PlaybackStatus::Loading {
            assert!(now.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(5));
        }
        let all = engine.snapshot();
        assert_eq!(all.status, PlaybackStatus::Ready);
        assert_eq!(all.sources[0].duration, None);
        assert!(all.sources[0].error.is_some());
        assert_eq!(all.duration, Duration::from_millis(21));
        engine.seek(Duration::from_micros(20_500));
        engine.select(PlaybackSelection::Source(1));
        let solo = engine.snapshot();
        assert_eq!(solo.position, Duration::from_micros(500));
        assert_eq!(solo.duration, Duration::from_millis(1));
        engine.stop();
        assert_eq!(engine.snapshot().position, Duration::ZERO);
        engine.close();
    }

    #[test]
    fn select_seek_and_play_while_loading_keep_the_chosen_route_and_local_clock() {
        let source = source(&[8192; 8], 8000, 1, "Mic", 20);
        let engine = Playback {
            shared: Arc::new(Shared::new(&[source])),
        };
        engine.select(PlaybackSelection::Source(0));
        engine.seek(Duration::from_micros(500));
        engine.play();
        assert_eq!(engine.snapshot().status, PlaybackStatus::Loading);
        engine.shared.lock().finish_probe(vec![PlaybackSourceInfo {
            label: "Mic".into(),
            offset: Duration::from_millis(20),
            duration: Some(Duration::from_millis(1)),
            error: None,
        }]);
        let snapshot = engine.snapshot();
        assert_eq!(snapshot.status, PlaybackStatus::Buffering);
        assert_eq!(snapshot.selection, PlaybackSelection::Source(0));
        assert_eq!(snapshot.position, Duration::from_micros(500));
    }

    #[test]
    fn a_failed_explicit_selection_never_substitutes_a_different_route() {
        let bad = source(&[0], 8000, 1, "Missing", 0);
        let good = source(&[8192; 8], 8000, 1, "Mic", 20);
        let engine = Playback {
            shared: Arc::new(Shared::new(&[bad, good])),
        };
        engine.select(PlaybackSelection::Source(0));
        engine.play();
        engine.shared.lock().finish_probe(vec![
            PlaybackSourceInfo {
                label: "Missing".into(),
                offset: Duration::ZERO,
                duration: None,
                error: Some("Audio is missing.".into()),
            },
            PlaybackSourceInfo {
                label: "Mic".into(),
                offset: Duration::from_millis(20),
                duration: Some(Duration::from_millis(1)),
                error: None,
            },
        ]);
        let failure = engine.snapshot();
        assert_eq!(failure.status, PlaybackStatus::Failed);
        assert!(matches!(
            failure.error,
            Some(PlaybackError::Source { index: 0, .. })
        ));
        engine.select(PlaybackSelection::Source(1));
        engine.play();
        assert_eq!(engine.snapshot().status, PlaybackStatus::Buffering);
        engine.select(PlaybackSelection::Source(0));
        engine.play();
        assert_eq!(engine.snapshot().selection, PlaybackSelection::Source(0));
        assert_eq!(engine.snapshot().status, PlaybackStatus::Failed);
    }
}
