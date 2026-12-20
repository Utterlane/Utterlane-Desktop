//! CrispASR child process. Runs one request at a time over stdin/stdout, keeping the same model until the parent closes stdin or terminates the worker.
//!
//! Request: LE u32 interleaved PCM16 sample count, LE u32 sample rate, LE u16 channels, u8 language byte count, u8 mode, then language bytes and LE i16 samples. Mode bit 0 selects full-source decoding and native progress; bit 1 requests captions and native progress; bit 3 requests optional word timing and native progress for PCM timing windows; with READY 7, bit 4 is a progress-only PCM request without timing, captions or owned frames. With READY 4, bit 2 adds a half-open range (two LE u32 source frame indices) after language and before PCM, streams native progress, and TEXT carries framed word starts and text.
//! Response: After opening the model, the worker runs one one-second silent warm-up decode through the native session, then emits READY 1 at startup (READY 2 when the parent requests caption support through the environment). Each decode emits zero or more PROGRESS lines and CAPTION frames, then a terminal TEXT frame or ERROR line. A CAPTION or TEXT header declares the exact UTF-8 byte length of its payload. A bad/incomplete request ends the process; ERROR after a complete request leaves it synchronized.

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn main() -> std::process::ExitCode {
    eprintln!("utterlane-speech-worker is unavailable on this platform");
    std::process::ExitCode::FAILURE
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn main() -> std::process::ExitCode {
    native::run()
}

#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
#[path = "../speech_protocol.rs"]
mod speech_protocol;

#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
#[path = "utterlane-speech-worker/ownership.rs"]
mod ownership;

#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
mod protocol {
    use super::speech_protocol::{CAPTIONS, FULL_SOURCE, FULL_TIMING, MAX_CAPTION_BYTES, MAX_TIMING_BYTES, OWNED_FRAMES, PCM_PROGRESS, PCM_PROGRESS_PROTOCOL, TIMED_WORD_PROTOCOL, supports_optional_timing};
    use std::{
        ffi::{c_char, c_int, c_void},
        io::{self, Read, Write},
        ops::Range,
        sync::mpsc::{self, SyncSender, TrySendError},
        thread,
    };

    const MAX_SAMPLE_COUNT: u32 = 32_000_000;
    pub(super) const PARAKEET_RATE: u32 = 16_000;
    pub(super) const MAX_TEXT_BYTES: usize = 1024 * 1024;

    pub(super) fn use_chunked(full: bool, mono_samples: usize) -> bool {
        full && mono_samples > 30 * PARAKEET_RATE as usize
    }

    pub(super) fn reports_native_progress(full: bool, captions: bool, owned: bool, full_timing: bool, pcm_progress: bool) -> bool {
        full || captions || owned || full_timing || pcm_progress
    }

    pub(super) struct Request {
        pub(super) rate: u32,
        pub(super) resampled_count: usize,
        pub(super) full: bool,
        pub(super) full_timing: bool,
        pub(super) captions: bool,
        pub(super) pcm_progress: bool,
        pub(super) language: [u8; 4],
        pub(super) pcm: Vec<f32>,
        pub(super) owned: Option<Range<u32>>,
    }

    pub(super) fn invalid_input(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    pub(super) fn read_request(input: &mut impl Read, version: u8) -> io::Result<Option<Request>> {
        let mut header = [0; 12];
        loop {
            match input.read(&mut header[..1]) {
                Ok(0) => return Ok(None),
                Ok(_) => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        input.read_exact(&mut header[1..])?;
        let samples = u32::from_le_bytes(header[..4].try_into().unwrap());
        let rate = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let channels = u32::from(u16::from_le_bytes(header[8..10].try_into().unwrap()));
        let language_len = usize::from(header[10]);
        let mode = header[11];

        if samples == 0 || samples > MAX_SAMPLE_COUNT {
            return Err(invalid_input(
                "PCM sample count is zero or exceeds the worker limit",
            ));
        }
        if channels == 0 || samples % channels != 0 {
            return Err(invalid_input("PCM sample count does not align to channels"));
        }
        if !(8_000..=384_000).contains(&rate) {
            return Err(invalid_input("PCM rate outside 8000..=384000 Hz"));
        }
        let frames = samples / channels;
        let resampled_count =
            (u64::from(frames) * u64::from(PARAKEET_RATE)).div_ceil(u64::from(rate));
        if resampled_count > u64::from(MAX_SAMPLE_COUNT) {
            return Err(invalid_input(
                "resampled PCM would exceed the worker sample limit",
            ));
        }
        let captions = mode & CAPTIONS != 0;
        let ownership = mode & OWNED_FRAMES != 0;
        let full = mode & FULL_SOURCE != 0;
        let full_timing = mode & FULL_TIMING != 0;
        let pcm_progress = mode & PCM_PROGRESS != 0;
        if !matches!(language_len, 0 | 2 | 3)
            || mode & !(FULL_SOURCE | CAPTIONS | OWNED_FRAMES | FULL_TIMING | PCM_PROGRESS) != 0
            || (captions && version < 2)
            || (ownership && (version < TIMED_WORD_PROTOCOL || mode != OWNED_FRAMES || resampled_count > 192_000))
            || (full_timing && !supports_optional_timing(version, full))
            || (pcm_progress && (version < PCM_PROGRESS_PROTOCOL || full || captions || ownership || full_timing))
        {
            return Err(invalid_input(
                "invalid language length or transcription mode",
            ));
        }
        let mut language = [0; 4];
        let language_bytes = &mut language[..language_len];
        input.read_exact(language_bytes)?;
        if !language_bytes.iter().all(u8::is_ascii_alphabetic) {
            return Err(invalid_input("language must contain only ASCII letters"));
        }
        language_bytes.make_ascii_lowercase();
        let owned = if ownership {
            let mut range = [0; 8];
            input.read_exact(&mut range)?;
            let start = u32::from_le_bytes(range[..4].try_into().unwrap());
            let end = u32::from_le_bytes(range[4..].try_into().unwrap());
            if start >= end || end > frames {
                return Err(invalid_input("ownership is outside the PCM window"));
            }
            Some(start..end)
        } else {
            None
        };

        // Convert straight from fixed-size reads; do not retain an interleaved copy. The sum of at most u16::MAX i16 samples fits in i32, and a frame can span reads.
        let mut pcm = Vec::new();
        pcm.try_reserve_exact(frames as usize)
            .map_err(io::Error::other)?;
        let scale = 1.0 / (32_768.0 * channels as f32);
        let mut bytes = [0; 16 * 1024];
        let mut remaining = samples as usize * 2;
        let mut sum = 0_i32;
        let mut in_frame = 0;
        while remaining > 0 {
            let count = remaining.min(bytes.len());
            input.read_exact(&mut bytes[..count])?;
            for sample in bytes[..count].chunks_exact(2) {
                sum += i32::from(i16::from_le_bytes([sample[0], sample[1]]));
                in_frame += 1;
                if in_frame == channels {
                    pcm.push(sum as f32 * scale);
                    sum = 0;
                    in_frame = 0;
                }
            }
            remaining -= count;
        }

        Ok(Some(Request {
            rate,
            resampled_count: resampled_count as usize,
            full,
            full_timing,
            captions,
            pcm_progress,
            language,
            pcm,
            owned,
        }))
    }

    pub(super) enum DecodeError {
        Native(io::Error),
        Output(io::Error),
    }

    impl From<io::Error> for DecodeError {
        fn from(error: io::Error) -> Self {
            Self::Native(error)
        }
    }

    pub(super) fn diagnostic(error: &io::Error) {
        let _ = writeln!(io::stderr().lock(), "utterlane-speech-worker: {error}");
    }

    pub(super) fn report_error(output: &mut dyn Write, error: &io::Error) -> io::Result<()> {
        let sent = send_error(output);
        diagnostic(error);
        sent
    }

    fn send_error(output: &mut dyn Write) -> io::Result<()> {
        output.write_all(b"ERROR\n")?;
        output.flush()
    }

    fn warm_up_request() -> Request {
        let samples = PARAKEET_RATE as usize;
        Request {
            rate: PARAKEET_RATE,
            resampled_count: samples,
            full: false,
            full_timing: false,
            captions: false,
            pcm_progress: false,
            language: [0; 4],
            pcm: vec![0.0; samples],
            owned: None,
        }
    }

    pub(super) fn serve_after_warm_up(
        input: &mut impl Read,
        output: &mut (dyn Write + Send),
        version: u8,
        mut decode: impl FnMut(Request, &mut DecodeOutput<'_>) -> Result<String, DecodeError>,
    ) -> io::Result<()> {
        // Warm the native model once per session before announcing readiness, using the same
        // decode path as requests and a silent one-second Parakeet window. Discard all result
        // output so warm-up text, callbacks, progress or captions cannot reach the client.
        let mut sink = io::sink();
        let mut discarded = DecodeOutput::new(Output::Direct(&mut sink));
        if let Err(error) = decode(warm_up_request(), &mut discarded) {
            send_error(output)?;
            return Err(match error {
                DecodeError::Native(error) => {
                    io::Error::new(error.kind(), format!("CrispASR warm-up failed: {error}"))
                }
                DecodeError::Output(error) => error,
            });
        }
        serve(input, output, version, decode)
    }

    pub(super) fn serve(
        input: &mut impl Read,
        output: &mut (dyn Write + Send),
        version: u8,
        mut decode: impl FnMut(Request, &mut DecodeOutput<'_>) -> Result<String, DecodeError>,
    ) -> io::Result<()> {
        writeln!(output, "READY {version}")?;
        output.flush()?;
        loop {
            let request = match read_request(input, version) {
                Ok(Some(request)) => request,
                Ok(None) => return Ok(()),
                Err(error) => {
                    send_error(output)?;
                    return Err(error);
                }
            };
            let result = if request.captions {
                thread::scope(|scope| {
                    // The segment callback never waits for the pipe or observer. Drop excess preview frames under backpressure; the final transcript is independent.
                    let (send, receive) = mpsc::sync_channel::<CallbackFrame>(8);
                    let writer = scope.spawn(|| {
                        for frame in receive {
                            frame.write(output)?;
                        }
                        Ok(())
                    });
                    let result = decode(request, &mut DecodeOutput::new(Output::Queued(send)));
                    writer.join().expect("speech callback writer panicked")
                        .map_err(DecodeError::Output)?;
                    result
                })
            } else {
                decode(request, &mut DecodeOutput::new(Output::Direct(output)))
            };
            let text = match result {
                Ok(text) if text.len() <= MAX_TEXT_BYTES => text,
                Ok(_) => {
                    report_error(output, &invalid_input("transcript exceeds 1 MiB"))?;
                    continue;
                }
                Err(DecodeError::Native(error)) => {
                    report_error(output, &error)?;
                    continue;
                }
                // The pipe may contain a partial frame; never append another frame after a write failure.
                Err(DecodeError::Output(error)) => return Err(error),
            };
            writeln!(output, "TEXT {}", text.len())?;
            output.write_all(text.as_bytes())?;
            output.flush()?;
        }
    }

    enum CallbackFrame {
        Progress(c_int, c_int),
        Caption(Box<str>),
        Words(String),
    }

    impl CallbackFrame {
        fn write(self, output: &mut dyn Write) -> io::Result<()> {
            match self {
                Self::Progress(completed, total) => writeln!(output, "PROGRESS {completed} {total}")?,
                Self::Caption(text) => {
                    writeln!(output, "CAPTION {}", text.len())?;
                    output.write_all(text.as_bytes())?;
                }
                Self::Words(text) => {
                    writeln!(output, "WORDS {}", text.len())?;
                    output.write_all(text.as_bytes())?;
                }
            }
            output.flush()
        }
    }

    enum Output<'a> {
        Direct(&'a mut dyn Write),
        Queued(SyncSender<CallbackFrame>),
    }

    pub(super) struct DecodeOutput<'a> {
        output: Output<'a>,
        error: Option<io::Error>,
    }

    impl<'a> DecodeOutput<'a> {
        fn new(output: Output<'a>) -> Self {
            Self {
                output,
                error: None,
            }
        }

        pub(super) fn take_error(&mut self) -> Option<io::Error> {
            self.error.take()
        }

        pub(super) fn words(&mut self, text: String) -> io::Result<()> {
            if text.is_empty() || text.len() > MAX_TIMING_BYTES {
                return Ok(());
            }
            let frame = CallbackFrame::Words(text);
            match &mut self.output {
                Output::Direct(output) => frame.write(output),
                Output::Queued(queue) => queue.send(frame).map_err(|_| io::ErrorKind::BrokenPipe.into()),
            }
        }

        pub(super) fn user_data(&mut self) -> *mut c_void {
            std::ptr::from_mut(self).cast()
        }
    }

    pub(super) unsafe extern "C" fn on_progress(completed: c_int, total: c_int, data: *mut c_void) {
        // The pinned ABI invokes this synchronously on the calling thread. The caller clears the callback before this stack context leaves scope.
        let state = unsafe { &mut *data.cast::<DecodeOutput<'_>>() };
        if state.error.is_none() {
            let frame = CallbackFrame::Progress(completed, total);
            state.error = match &mut state.output {
                Output::Direct(output) => frame.write(*output).err(),
                Output::Queued(send) => send.send(frame).err().map(|_| closed_output()),
            };
        }
    }

    pub(super) unsafe extern "C" fn on_segment(
        text: *const c_char,
        _: i64,
        _: i64,
        _: c_int,
        data: *mut c_void,
    ) {
        let state = unsafe { &mut *data.cast::<DecodeOutput<'_>>() };
        let Output::Queued(send) = &state.output else { return };
        if text.is_null() || state.error.is_some() {
            return;
        }
        // The ABI gives us a borrowed NUL-terminated segment. Bound the scan and copy; an oversized or invalid preview must not interfere with the authoritative result.
        let text = text.cast::<u8>();
        if let Some(len) = (0..=MAX_CAPTION_BYTES).find(|&i| unsafe { *text.add(i) == 0 })
            && let Ok(text) = str::from_utf8(unsafe { std::slice::from_raw_parts(text, len) })
        {
            let text = text.trim();
            if !text.is_empty()
                && let Err(TrySendError::Disconnected(_)) = send.try_send(CallbackFrame::Caption(text.into()))
            {
                state.error = Some(closed_output());
            }
        }
    }

    fn closed_output() -> io::Error {
        io::Error::new(io::ErrorKind::BrokenPipe, "speech callback pipe closed")
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "utterlane-speech-worker/unix.rs"]
mod unix;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod native {
    use super::protocol::*;
    use std::{
        env,
        ffi::{CStr, CString, c_char, c_int, c_void},
        fs::File,
        io::{self, Read},
        path::Path,
        process::ExitCode,
        ptr::{self, NonNull},
    };

    type Handle = *mut c_void;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use super::unix::{Library, checked_path, open_model, protocol_output};
    #[cfg(windows)]
    use windows::{Library, checked_path, open_model, protocol_output};

    #[cfg(windows)]
    mod windows {
    use super::*;
    use std::{os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::FromRawHandle}, path::{Component, Prefix}};
    const STD_OUTPUT_HANDLE: u32 = -11_i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12_i32 as u32;
    const DUPLICATE_SAME_ACCESS: u32 = 2;
    const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    const FILE_SHARE_READ: u32 = 1;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn GetStdHandle(kind: u32) -> Handle;
        fn SetStdHandle(kind: u32, handle: Handle) -> i32;
        fn DuplicateHandle(
            source_process: Handle,
            source: Handle,
            target_process: Handle,
            target: *mut Handle,
            access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
        fn SetDefaultDllDirectories(flags: u32) -> i32;
        fn LoadLibraryExW(path: *const u16, file: Handle, flags: u32) -> Handle;
        fn GetProcAddress(module: Handle, name: *const c_char) -> *const c_void;
        fn FreeLibrary(module: Handle) -> i32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }

    unsafe extern "C" {
        fn _dup2(source: c_int, destination: c_int) -> c_int;
    }

    pub(super) fn protocol_output() -> io::Result<File> {
        // Keep a non-inheritable copy of the original stdout pipe. Redirect both the process stdout handle and MSVC's already-initialized CRT stdout before any DLL code can run.
        unsafe {
            let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
            let stderr = GetStdHandle(STD_ERROR_HANDLE);
            let process = GetCurrentProcess();
            let mut pipe = ptr::null_mut();
            if DuplicateHandle(
                process,
                stdout,
                process,
                &mut pipe,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let output = File::from_raw_handle(pipe);
            if _dup2(2, 1) != 0 {
                return Err(io::Error::other(
                    "could not redirect native CRT stdout to stderr",
                ));
            }
            if SetStdHandle(STD_OUTPUT_HANDLE, stderr) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(output)
        }
    }

    pub(super) fn checked_path(path: &Path) -> io::Result<std::path::PathBuf> {
        fn require_local_disk(path: &Path) -> io::Result<()> {
            if path.is_absolute()
                && let Some(Component::Prefix(prefix)) = path.components().next()
                && let Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) = prefix.kind()
            {
                let root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
                // DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_CDROM or DRIVE_RAMDISK. This also rejects mapped network drives.
                if matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6) {
                    return Ok(());
                }
            }
            Err(invalid_input("expected an absolute local disk path"))
        }
        require_local_disk(path)?;
        let path = path.canonicalize()?;
        require_local_disk(&path)?;
        Ok(path)
    }

    pub(super) fn open_model(path: &Path) -> io::Result<File> {
        std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)
    }

    pub(super) struct Library(NonNull<c_void>);

    impl Library {
        pub(super) fn load(path: &Path) -> io::Result<Self> {
            let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            // Imported libraries resolve beside this DLL or in System32. A later native load without explicit flags is also denied the default application/CWD/PATH search.
            unsafe {
                if SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) == 0 {
                    return Err(io::Error::last_os_error());
                }
                NonNull::new(LoadLibraryExW(
                    path.as_ptr(),
                    ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                ))
                .map(Self)
                .ok_or_else(io::Error::last_os_error)
            }
        }

        pub(super) fn symbol(&self, name: &CStr) -> io::Result<*const c_void> {
            self.find_symbol(name).ok_or_else(|| {
                io::Error::other(format!(
                    "missing CrispASR export {}: {}",
                    name.to_string_lossy(),
                    io::Error::last_os_error()
                ))
            })
        }

        pub(super) fn find_symbol(&self, name: &CStr) -> Option<*const c_void> {
            let address = unsafe { GetProcAddress(self.0.as_ptr(), name.as_ptr()) };
            (!address.is_null()).then_some(address)
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            unsafe { FreeLibrary(self.0.as_ptr()) };
        }
    }
    }

    type ProgressCallback = unsafe extern "C" fn(c_int, c_int, *mut c_void);
    type SegmentCallback = unsafe extern "C" fn(*const c_char, i64, i64, c_int, *mut c_void);
    type TokenCallback = unsafe extern "C" fn(*const c_char, c_int, *mut c_void);
    type TranscribeChunkedLang =
        unsafe extern "C" fn(Handle, *const f32, c_int, c_int, c_int, *const c_char) -> Handle;
    type TokenCount = unsafe extern "C" fn(Handle, c_int) -> c_int;
    type TokenText = unsafe extern "C" fn(Handle, c_int, c_int) -> *const c_char;
    type TokenStart = unsafe extern "C" fn(Handle, c_int, c_int) -> i64;

    struct TimedTokens {
        count: TokenCount,
        text: TokenText,
        start: TokenStart,
        end: Option<TokenStart>,
    }

    impl TimedTokens {
        fn load(library: &Library) -> Option<Self> {
            // These exports are optional; an older library can still serve ordinary requests.
            unsafe {
                Some(Self {
                    count: std::mem::transmute::<_, TokenCount>(library.find_symbol(c"crispasr_session_result_n_words")?),
                    text: std::mem::transmute::<_, TokenText>(library.find_symbol(c"crispasr_session_result_word_text")?),
                    start: std::mem::transmute::<_, TokenStart>(library.find_symbol(c"crispasr_session_result_word_t0")?),
                    end: library.find_symbol(c"crispasr_session_result_word_t1")
                        .map(|symbol| std::mem::transmute::<_, TokenStart>(symbol)),
                })
            }
        }
    }

    // Signatures are from CrispASR c6f65f1 include/crispasr_session.h and include/crispasr.h; Win32 loader functions use the separate system ABI.
    macro_rules! crispasr_api {
        ($($name:ident: $signature:ty),+ $(,)?) => {
            struct Api {
                $($name: $signature,)+
                session_transcribe_chunked_lang: Option<TranscribeChunkedLang>,
                timed_tokens: Option<TimedTokens>,
                _library: Library,
            }

            impl Api {
                fn load(library: Library) -> io::Result<Self> {
                    Ok(Self {
                        $($name: {
                            let symbol = CStr::from_bytes_with_nul(
                                concat!("crispasr_", stringify!($name), "\0").as_bytes()
                            ).unwrap();
                            let address = library.symbol(symbol)?;
                            // The bundled DLL implements the named C ABI; keep it loaded for the lifetime of every pointer.
                            unsafe { std::mem::transmute::<*const c_void, $signature>(address) }
                        },)+
                        session_transcribe_chunked_lang: library
                            .find_symbol(c"crispasr_session_transcribe_chunked_lang")
                            .map(|address| unsafe {
                                std::mem::transmute::<*const c_void, TranscribeChunkedLang>(address)
                            }),
                        timed_tokens: TimedTokens::load(&library),
                        _library: library,
                    })
                }
            }
        };
    }

    crispasr_api! {
        session_open_explicit: unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> Handle,
        session_close: unsafe extern "C" fn(Handle),
        session_input_sample_rate: unsafe extern "C" fn(Handle) -> c_int,
        session_set_progress_callback: unsafe extern "C" fn(Handle, Option<ProgressCallback>, *mut c_void),
        session_set_segment_callback: unsafe extern "C" fn(Handle, Option<SegmentCallback>, *mut c_void),
        session_set_token_callback: unsafe extern "C" fn(Handle, Option<TokenCallback>, *mut c_void),
        session_transcribe_lang: unsafe extern "C" fn(Handle, *const f32, c_int, *const c_char) -> Handle,
        session_result_n_segments: unsafe extern "C" fn(Handle) -> c_int,
        session_result_segment_text: unsafe extern "C" fn(Handle, c_int) -> *const c_char,
        session_result_free: unsafe extern "C" fn(Handle),
        audio_resample: unsafe extern "C" fn(*const f32, c_int, c_int, c_int, *mut *mut f32, *mut c_int) -> c_int,
        audio_free: unsafe extern "C" fn(*mut f32),
    }

    struct Native<T> {
        pointer: NonNull<T>,
        release: unsafe extern "C" fn(*mut T),
    }

    impl<T> Native<T> {
        fn new(pointer: *mut T, release: unsafe extern "C" fn(*mut T)) -> Option<Self> {
            NonNull::new(pointer).map(|pointer| Self { pointer, release })
        }

        fn as_ptr(&self) -> *mut T {
            self.pointer.as_ptr()
        }
    }

    impl<T> Drop for Native<T> {
        fn drop(&mut self) {
            unsafe { (self.release)(self.as_ptr()) };
        }
    }

    // The ABI registers Dart polling buffers by default. Use no-op callbacks when the parent does not request these events.
    unsafe extern "C" fn ignore_segment(
        _: *const c_char,
        _: i64,
        _: i64,
        _: c_int,
        _: *mut c_void,
    ) {
    }
    unsafe extern "C" fn ignore_token(_: *const c_char, _: c_int, _: *mut c_void) {}

    fn checked_backend(backend: &str) -> io::Result<CString> {
        if !super::speech_protocol::resident_backend_supported(backend) {
            return Err(invalid_input("unsupported speech backend"));
        }
        CString::new(backend).map_err(|_| invalid_input("invalid speech backend"))
    }

    struct Session<'a> {
        handle: Native<c_void>,
        api: &'a Api,
        _model_file: File,
    }

    impl<'a> Session<'a> {
        fn open(api: &'a Api, model: &Path, backend: &str, threads: u16) -> io::Result<Self> {
            let backend = checked_backend(backend)?;
            let mut file = open_model(model)?;
            let mut magic = [0; 4];
            if !file.metadata()?.is_file()
                || file.read_exact(&mut magic).is_err()
                || &magic != b"GGUF"
            {
                return Err(invalid_input("model is not a readable GGUF file"));
            }
            let model = model
                .to_str()
                .ok_or_else(|| invalid_input("model path is not valid Unicode"))?;
            let model = CString::new(model).map_err(io::Error::other)?;
            // A checked explicit local path cannot trigger an automatic model selection or download. Zero threads selects CrispASR's existing default.
            let raw =
                unsafe { (api.session_open_explicit)(model.as_ptr(), backend.as_ptr(), i32::from(threads)) };
            let handle = Native::new(raw, api.session_close).ok_or_else(|| {
                io::Error::other("CrispASR could not open the local speech model")
            })?;
            let rate = unsafe { (api.session_input_sample_rate)(handle.as_ptr()) };
            if rate != PARAKEET_RATE as c_int {
                return Err(io::Error::other(format!(
                    "unsupported speech input rate: {rate} Hz"
                )));
            }
            unsafe {
                (api.session_set_segment_callback)(
                    handle.as_ptr(),
                    Some(ignore_segment),
                    ptr::null_mut(),
                );
                (api.session_set_token_callback)(
                    handle.as_ptr(),
                    Some(ignore_token),
                    ptr::null_mut(),
                );
            }
            Ok(Self {
                handle,
                api,
                _model_file: file,
            })
        }

        fn decode(&self, request: Request, output: &mut DecodeOutput<'_>) -> Result<String, DecodeError> {
            let Request {
                rate,
                pcm,
                resampled_count,
                language,
                full,
                full_timing,
                captions,
                pcm_progress,
                owned,
            } = request;
            let source_frames = pcm.len() as u32;
            let resampled;
            let samples = if rate == PARAKEET_RATE {
                pcm.as_slice()
            } else {
                resampled = self.api.resample(&pcm, rate, resampled_count)?;
                drop(pcm);
                // The resampler reported exactly this many initialized float samples.
                unsafe { std::slice::from_raw_parts(resampled.as_ptr(), resampled_count) }
            };
            let language = if language[0] == 0 {
                ptr::null()
            } else {
                language.as_ptr().cast()
            };
            let session = self.handle.as_ptr();
            let progress = super::protocol::reports_native_progress(full, captions, owned.is_some(), full_timing, pcm_progress);
            let user_data = output.user_data();
            let raw = unsafe {
                if captions {
                    (self.api.session_set_segment_callback)(
                        session,
                        Some(on_segment),
                        user_data,
                    );
                }
                if progress {
                    (self.api.session_set_progress_callback)(
                        session,
                        Some(on_progress),
                        user_data,
                    );
                }
                // A long full request opts into the conservative Parakeet path. The pinned ABI defines 0/-1 as model/default overlap and restores these per-call options before returning.
                let result = match self.api.session_transcribe_chunked_lang {
                    Some(chunked) if use_chunked(full, samples.len()) => chunked(
                        session,
                        samples.as_ptr(),
                        samples.len() as c_int,
                        0,
                        -1,
                        language,
                    ),
                    _ => (self.api.session_transcribe_lang)(
                        session,
                        samples.as_ptr(),
                        samples.len() as c_int,
                        language,
                    ),
                };
                if progress {
                    (self.api.session_set_progress_callback)(session, None, ptr::null_mut());
                }
                if captions {
                    (self.api.session_set_segment_callback)(session, Some(ignore_segment), ptr::null_mut());
                }
                result
            };
            let result = Native::new(raw, self.api.session_result_free);
            if let Some(error) = output.take_error() {
                return Err(DecodeError::Output(error));
            }
            let result = result.ok_or_else(|| io::Error::other("CrispASR transcription failed"))?;
            let text = self.api.result_text(&result)?;
            if let Some(owned) = owned {
                return Ok(self.api.owned_text(&result, &text, rate, source_frames, owned)?);
            }
            // Timing is optional metadata from the same authoritative result. Unsupported or incomplete native words must not invalidate the plain text.
            if full_timing
                && let Ok(words) = self.api.owned_text(&result, &text, rate, source_frames, 0..source_frames)
            {
                output.words(words).map_err(DecodeError::Output)?;
            }
            Ok(text)
        }
    }

    impl Api {
        fn owned_text(
            &self,
            result: &Native<c_void>,
            raw: &str,
            rate: u32,
            frames: u32,
            owned: std::ops::Range<u32>,
        ) -> io::Result<String> {
            let timed = self.timed_tokens.as_ref().ok_or_else(|| invalid_input("native token timing unavailable"))?;
            let mut pieces = Vec::new();
            let mut remaining = 8192;
            let handle = result.as_ptr();
            let end_time = timed.end.filter(|_| env::var(super::speech_protocol::WORD_ENDS_ENV).as_deref() == Ok("1"));
            for segment in 0..unsafe { (self.session_result_n_segments)(handle) } {
                let count = unsafe { (timed.count)(handle, segment) };
                if count < 0 || count as usize + pieces.len() > 8192 {
                    return Err(invalid_input("too many native tokens"));
                }
                for token in 0..count {
                    let ptr = unsafe { (timed.text)(handle, segment, token) }.cast::<u8>();
                    if ptr.is_null() {
                        return Err(invalid_input("missing native token"));
                    }
                    // This ABI exposes complete native words; enforce the live response budget before borrowing bytes.
                    let len = (0..=remaining).find(|&i| unsafe { *ptr.add(i) == 0 })
                        .ok_or_else(|| invalid_input("native token text exceeds the live limit"))?;
                    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
                    let time = unsafe { (timed.start)(handle, segment, token) };
                    let end = end_time.map(|read| unsafe { read(handle, segment, token) });
                    pieces.push((bytes, time, end));
                    remaining -= len;
                }
            }
            super::ownership::select_with_ends(raw, pieces, rate, frames, owned)
        }

        fn resample(&self, pcm: &[f32], rate: u32, expected: usize) -> io::Result<Native<f32>> {
            let mut output = ptr::null_mut();
            let mut count = 0;
            let status = unsafe {
                (self.audio_resample)(
                    pcm.as_ptr(),
                    pcm.len() as c_int,
                    rate as c_int,
                    PARAKEET_RATE as c_int,
                    &mut output,
                    &mut count,
                )
            };
            let output = Native::new(output, self.audio_free);
            if status != 0 || count as usize != expected {
                return Err(io::Error::other(format!(
                    "CrispASR resampling failed: status {status}, samples {count} (expected {expected})"
                )));
            }
            output.ok_or_else(|| io::Error::other("CrispASR returned no resampled audio"))
        }

        fn result_text(&self, result: &Native<c_void>) -> io::Result<String> {
            let result = result.as_ptr();
            let count = unsafe { (self.session_result_n_segments)(result) };
            let mut text = String::new();
            for segment in 0..count {
                let ptr =
                    unsafe { (self.session_result_segment_text)(result, segment) }.cast::<u8>();
                if ptr.is_null() {
                    return Err(invalid_input("CrispASR returned a null segment"));
                }
                // Each native segment is a NUL-terminated UTF-8 string owned by `result`. Stop at the response budget rather than scanning or copying an oversized segment.
                let budget = MAX_TEXT_BYTES - text.len();
                let len = (0..=budget)
                    .find(|&i| unsafe { *ptr.add(i) == 0 })
                    .ok_or_else(|| invalid_input("transcript exceeds 1 MiB"))?;
                let segment = str::from_utf8(unsafe { std::slice::from_raw_parts(ptr, len) })
                    .map_err(io::Error::other)?
                    .trim();
                if segment.is_empty() {
                    continue;
                }
                let separator = usize::from(!text.is_empty());
                let len = text.len() + separator + segment.len();
                if len > MAX_TEXT_BYTES {
                    return Err(invalid_input("transcript exceeds 1 MiB"));
                }
                if len > text.capacity() {
                    let capacity = len.max(text.capacity() * 2).min(MAX_TEXT_BYTES);
                    text.try_reserve_exact(capacity - text.len())
                        .map_err(io::Error::other)?;
                }
                if separator != 0 {
                    text.push(' ');
                }
                text.push_str(segment);
            }
            Ok(text)
        }
    }

    const USAGE: &str = "usage: utterlane-speech-worker <absolute bundled library> <absolute checked local GGUF> <parakeet|cohere_v2> [threads]";

    fn paths() -> io::Result<(std::path::PathBuf, std::path::PathBuf, String, u16)> {
        let mut args = env::args_os().skip(1);
        match (
            args.next(),
            args.next(),
            args.next(),
            args.next(),
            args.next(),
        ) {
            (Some(dll), Some(model), Some(backend), threads, None) => {
                let backend = backend
                    .to_str()
                    .filter(|value| super::speech_protocol::resident_backend_supported(value))
                    .ok_or_else(|| invalid_input(USAGE))?
                    .to_owned();
                let threads = match threads {
                    None => 0,
                    Some(value) => value
                        .to_str()
                        .and_then(|value| value.parse::<u16>().ok())
                        .filter(|threads| *threads > 0)
                        .ok_or_else(|| invalid_input("invalid thread count"))?,
                };
                Ok((
                    checked_path(Path::new(&dll))?,
                    checked_path(Path::new(&model))?,
                    backend,
                    threads,
                ))
            }
            _ => Err(invalid_input(USAGE)),
        }
    }

    pub(super) fn run() -> ExitCode {
        let mut output = match protocol_output() {
            Ok(output) => output,
            Err(error) => {
                diagnostic(&error);
                return ExitCode::FAILURE;
            }
        };
        let startup = (|| {
            let (dll, model, backend, threads) = paths()?;
            Ok((Api::load(Library::load(&dll)?)?, model, backend, threads))
        })();
        let (api, model, backend, threads) = match startup {
            Ok(value) => value,
            Err(error) => {
                let _ = report_error(&mut output, &error);
                return ExitCode::FAILURE;
            }
        };
        let session = match Session::open(&api, &model, &backend, threads) {
            Ok(session) => session,
            Err(error) => {
                let _ = report_error(&mut output, &error);
                return ExitCode::FAILURE;
            }
        };
        let version = if api.timed_tokens.is_some()
            && env::var(super::speech_protocol::OWNERSHIP_PROTOCOL_ENV).as_deref() == Ok("2")
        {
            if env::var(super::speech_protocol::PCM_PROGRESS_ENV).as_deref() == Ok("1") {
                super::speech_protocol::PCM_PROGRESS_PROTOCOL
            } else if env::var(super::speech_protocol::PCM_TIMING_ENV).as_deref() == Ok("1") {
                super::speech_protocol::PCM_TIMING_PROTOCOL
            } else if env::var(super::speech_protocol::FULL_TIMING_ENV).as_deref() == Ok("1") {
                super::speech_protocol::FULL_TIMING_PROTOCOL
            } else {
                super::speech_protocol::TIMED_WORD_PROTOCOL
            }
        } else if env::var(super::speech_protocol::CAPTION_PROTOCOL_ENV).as_deref() == Ok("1") {
            2
        } else {
            1
        };
        // Warm the model before READY, matching Mobile's one-second silence warm-up. Capture and
        // the manager's handshake remain independent; the session is opened only once here.
        let result = serve_after_warm_up(&mut io::stdin().lock(), &mut output, version, |request, output| {
            session.decode(request, output)
        });
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    diagnostic(&error);
                }
                ExitCode::FAILURE
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{io::Write, process::Command};

        #[test]
        fn internal_session_open_accepts_only_the_shared_backend_allowlist() {
            for backend in ["parakeet", "cohere_v2"] {
                assert_eq!(checked_backend(backend).unwrap().to_str().unwrap(), backend);
            }
            for backend in [
                "",
                "cohere",
                "cohere-transcribe",
                "cohere-translate",
                "cohere_v2\0extra",
                "arbitrary",
                "qwen3",
            ] {
                assert!(checked_backend(backend).is_err(), "{backend:?}");
            }
        }

        #[test]
        fn protocol_pipe_isolates_native_stdout() {
            const CHILD: &str = "UTTERLANE_TEST_STDOUT_CHILD";
            if env::var_os(CHILD).is_some() {
                unsafe extern "C" {
                    fn puts(text: *const c_char) -> c_int;
                    fn fflush(stream: Handle) -> c_int;
                }

                let mut output = protocol_output().unwrap();
                unsafe {
                    assert!(puts(c"native diagnostic".as_ptr()) >= 0);
                    assert_eq!(fflush(ptr::null_mut()), 0);
                }
                writeln!(io::stdout().lock(), "Rust diagnostic").unwrap();
                output.write_all(b"protocol\n").unwrap();
                return;
            }

            let result = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "native::tests::protocol_pipe_isolates_native_stdout",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8(result.stdout).unwrap();
            let stderr = String::from_utf8(result.stderr).unwrap();
            assert!(result.status.success(), "{stdout}\n{stderr}");
            assert!(stdout.ends_with("protocol\n"), "{stdout}");
            for diagnostic in ["native diagnostic", "Rust diagnostic"] {
                assert!(!stdout.contains(diagnostic), "{stdout}");
                assert!(stderr.contains(diagnostic), "{stderr}");
            }
        }

        #[test]
        #[ignore = "requires the pinned local CPU CrispASR shared library; does not run inference"]
        fn staged_dll_loads_and_resamples_without_model() {
            let path = env::var_os("UTTERLANE_TEST_CRISPASR_DLL").unwrap();
            let path = checked_path(Path::new(&path)).unwrap();
            let api = Api::load(Library::load(&path).unwrap()).unwrap();
            assert!(api.session_transcribe_chunked_lang.is_some());
            let resampled = api.resample(&[0.25; 48_000], 48_000, 16_000).unwrap();
            let center = unsafe { *resampled.as_ptr().add(8_000) };
            assert!((center - 0.25).abs() < 0.001, "{center}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::protocol::*;

    fn header(samples: u32, rate: u32, channels: u16, language_len: u8, mode: u8) -> Vec<u8> {
        let mut bytes = samples.to_le_bytes().to_vec();
        bytes.extend(rate.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend([language_len, mode]);
        bytes
    }

    #[test]
    fn timed_owned_requests_enable_native_progress_frames() {
        assert!(reports_native_progress(false, false, true, false, false));
        assert!(reports_native_progress(true, false, false, false, false));
        assert!(reports_native_progress(false, true, false, false, false));
        assert!(reports_native_progress(false, false, false, true, false));
        assert!(reports_native_progress(false, false, false, false, true));
        assert!(!reports_native_progress(false, false, false, false, false));
    }

    #[test]
    fn progress_only_pcm_request_is_negotiated_and_keeps_plain_response() {
        let mut bytes = header(320, 16_000, 1, 0, 16);
        bytes.extend([0; 640]);
        assert!(read_request(&mut bytes.as_slice(), 6).is_err());
        for mode in [17_u8, 18, 20, 24] {
            let mut combined = header(320, 16_000, 1, 0, mode);
            combined.extend([0; 640]);
            assert!(read_request(&mut combined.as_slice(), 7).is_err(), "mode {mode} must stay progress-only");
        }
        let request = read_request(&mut bytes.as_slice(), 7).unwrap().unwrap();
        assert!(request.pcm_progress);
        assert!(!request.full && !request.captions && request.owned.is_none() && !request.full_timing);
        assert!(reports_native_progress(
            request.full,
            request.captions,
            request.owned.is_some(),
            request.full_timing,
            request.pcm_progress,
        ));

        let mut output = Vec::new();
        serve(&mut bytes.as_slice(), &mut output, 7, |request, state| {
            assert!(request.pcm_progress);
            assert!(!request.full && !request.captions && request.owned.is_none() && !request.full_timing);
            unsafe { on_progress(1, 4, state.user_data()) };
            Ok("hello".into())
        }).unwrap();
        assert_eq!(output, b"READY 7\nPROGRESS 1 4\nTEXT 5\nhello");
    }

    #[test]
    fn owned_timed_request_streams_progress_before_terminal_words() {
        use std::{io::{self, Write}, sync::mpsc, time::Duration};

        struct Pipe {
            writes: Vec<u8>,
            progress_flushed: Option<mpsc::Sender<()>>,
        }

        impl Write for Pipe {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes.write(buf)
            }

            fn flush(&mut self) -> io::Result<()> {
                if self.writes.ends_with(b"PROGRESS 1 4\n")
                    && let Some(signal) = self.progress_flushed.take()
                {
                    signal.send(()).unwrap();
                }
                Ok(())
            }
        }

        let mut bytes = header(320, 16_000, 1, 0, 4);
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(320_u32.to_le_bytes());
        bytes.extend([0; 640]);
        let (send, receive) = mpsc::channel();
        let mut pipe = Pipe { writes: Vec::new(), progress_flushed: Some(send) };
        serve(&mut bytes.as_slice(), &mut pipe, 6, |request, state| {
            assert_eq!(request.owned, Some(0..320));
            assert!(!request.full && !request.captions);
            unsafe { on_progress(1, 4, state.user_data()) };
            receive.recv_timeout(Duration::from_secs(2)).expect("progress was held until decode completed");
            Ok("0:160 5\nhello".to_owned())
        }).unwrap();
        assert_eq!(pipe.writes, b"READY 6\nPROGRESS 1 4\nTEXT 13\n0:160 5\nhello");
    }

    #[test]
    fn ownership_requires_a_negotiated_worker_and_valid_source_frames() {
        let mut bytes = header(8, 48_000, 2, 0, 4);
        bytes.extend(1_u32.to_le_bytes());
        bytes.extend(4_u32.to_le_bytes());
        bytes.extend([0; 16]);
        assert!(read_request(&mut bytes.as_slice(), 2).is_err());
        let request = read_request(&mut bytes.as_slice(), 4).unwrap().unwrap();
        assert_eq!(request.owned, Some(1..4));
        bytes[16..20].copy_from_slice(&5_u32.to_le_bytes());
        assert!(read_request(&mut bytes.as_slice(), 4).is_err());
    }

    #[test]
    fn full_source_timing_is_negotiated_without_changing_the_plain_response() {
        let mut bytes = header(1, 16_000, 1, 0, 9);
        bytes.extend(0_i16.to_le_bytes());
        assert!(read_request(&mut bytes.as_slice(), 4).is_err());

        let mut output = Vec::new();
        serve(&mut bytes.as_slice(), &mut output, 5, |request, _| {
            assert!(request.full);
            assert!(request.full_timing);
            assert!(request.owned.is_none());
            Ok("Original words".into())
        }).unwrap();
        assert_eq!(output, b"READY 5\nTEXT 14\nOriginal words");
    }

    #[test]
    fn full_source_word_frame_precedes_the_unmodified_plain_text() {
        let mut bytes = header(160, 16_000, 1, 0, 11);
        bytes.extend([0; 320]);
        let mut output = Vec::new();
        serve(&mut bytes.as_slice(), &mut output, 5, |request, output| {
            assert!(request.full_timing && request.captions);
            output.words("0:160 3\noui".into()).map_err(DecodeError::Output)?;
            Ok("oui".into())
        }).unwrap();
        assert_eq!(output, b"READY 5\nWORDS 11\n0:160 3\nouiTEXT 3\noui");
    }

    #[test]
    fn pcm_timing_is_optional_and_uses_the_plain_window_mode() {
        // Quiet final windows can be longer than the 12-second ownership ceiling.
        let mut bytes = header(208_000, 16_000, 1, 0, 8);
        // Build the quiet window in the heap-owned Vec. A `[0; 416_000]` temporary
        // overflows the default 2 MiB test-thread stack in debug builds even though
        // the production read path itself allocates no such stack buffer.
        bytes.resize(bytes.len() + 416_000, 0);
        assert!(read_request(&mut bytes.as_slice(), 5).is_err());
        bytes.extend_from_within(..);
        let mut output = Vec::new();
        let mut calls = 0;
        serve(&mut bytes.as_slice(), &mut output, 6, |request, output| {
            calls += 1;
            assert!(request.full_timing);
            assert!(!request.full && !request.captions && request.owned.is_none());
            assert_eq!(request.pcm.len(), 208_000);
            if calls == 1 {
                output.words("0:160 3\noui".into()).map_err(DecodeError::Output)?;
            }
            Ok("oui".into())
        }).unwrap();
        assert_eq!(output, b"READY 6\nWORDS 11\n0:160 3\nouiTEXT 3\nouiTEXT 3\noui");
        assert_eq!(calls, 2);
    }

    #[test]
    fn repeated_requests_keep_utf8_payloads_and_modes_framed() {
        let mut bytes = header(4, 48_000, 2, 2, 1);
        bytes.extend(b"EN");
        for sample in [i16::MIN, 0, 16_384, 16_384] {
            bytes.extend(sample.to_le_bytes());
        }
        bytes.extend(header(1, 16_000, 1, 0, 0));
        bytes.extend(0_i16.to_le_bytes());

        let mut output = Vec::new();
        let mut requests = 0;
        serve(&mut bytes.as_slice(), &mut output, 1, |request, state| {
            requests += 1;
            if requests == 1 {
                assert_eq!(request.language, *b"en\0\0");
                assert_eq!(request.rate, 48_000);
                assert_eq!(request.resampled_count, 1);
                assert_eq!(request.pcm, [-0.5, 0.5]);
                assert!(request.full);
                assert!(!request.captions);
                unsafe { on_progress(1, 2, state.user_data()) };
                assert!(state.take_error().is_none());
                Ok("café\noui".to_owned())
            } else {
                assert_eq!(request.language, [0; 4]);
                assert_eq!(request.pcm, [0.0]);
                assert!(!request.full);
                assert!(!request.captions);
                Ok(String::new())
            }
        })
        .unwrap();
        assert_eq!(requests, 2);
        assert_eq!(
            output,
            "READY 1\nPROGRESS 1 2\nTEXT 9\ncafé\nouiTEXT 0\n".as_bytes()
        );
    }

    #[test]
    fn caption_requests_preserve_decode_mode_and_frame_each_native_segment() {
        let mut bytes = Vec::new();
        for mode in [2, 3, 0, 1] {
            bytes.extend(header(1, 16_000, 1, 0, mode));
            bytes.extend(0_i16.to_le_bytes());
        }

        let mut output = Vec::new();
        let mut flags = Vec::new();
        serve(&mut bytes.as_slice(), &mut output, 2, |request, state| {
            flags.push((request.full, request.captions));
            if request.captions {
                unsafe {
                    on_segment(c" café\noui ".as_ptr(), 0, 120, 0, state.user_data());
                    on_segment(c" \t ".as_ptr(), 0, 120, 1, state.user_data());
                    on_segment(c"\xff".as_ptr(), 0, 120, 2, state.user_data());
                    on_progress(1, 2, state.user_data());
                }
            }
            assert!(state.take_error().is_none());
            Ok("final".to_owned())
        })
        .unwrap();

        assert_eq!(flags, [(false, true), (true, true), (false, false), (true, false)]);
        assert_eq!(
            output,
            concat!(
                "READY 2\n",
                "CAPTION 9\ncafé\nouiPROGRESS 1 2\nTEXT 5\nfinal",
                "CAPTION 9\ncafé\nouiPROGRESS 1 2\nTEXT 5\nfinal",
                "TEXT 5\nfinalTEXT 5\nfinal",
            )
            .as_bytes()
        );
    }

    #[test]
    fn a_native_caption_reaches_the_pipe_before_the_decode_returns() {
        use std::{io::{self, Write}, sync::mpsc, time::Duration};

        struct Pipe {
            writes: Vec<u8>,
            caption_flushed: Option<mpsc::Sender<()>>,
        }

        impl Write for Pipe {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes.write(buf)
            }

            fn flush(&mut self) -> io::Result<()> {
                if self.writes.ends_with(b"CAPTION 7\npartial")
                    && let Some(signal) = self.caption_flushed.take()
                {
                    signal.send(()).unwrap();
                }
                Ok(())
            }
        }

        let mut bytes = header(1, 16_000, 1, 0, 3);
        bytes.extend(0_i16.to_le_bytes());
        let (send, receive) = mpsc::channel();
        let mut pipe = Pipe { writes: Vec::new(), caption_flushed: Some(send) };
        serve(&mut bytes.as_slice(), &mut pipe, 2, |_, state| {
            unsafe { on_segment(c"partial".as_ptr(), 0, 120, 0, state.user_data()) };
            receive.recv_timeout(Duration::from_secs(2)).expect("caption was held until decode completed");
            Ok("final".to_owned())
        })
        .unwrap();
        assert_eq!(pipe.writes, b"READY 2\nCAPTION 7\npartialTEXT 5\nfinal");
    }

    #[test]
    fn optional_caption_limit_does_not_limit_the_final_transcript() {
        let caption = std::ffi::CString::new(vec![b'x'; 8 * 1024 + 1]).unwrap();
        let mut bytes = header(1, 16_000, 1, 0, 3);
        bytes.extend(0_i16.to_le_bytes());
        let mut output = Vec::new();
        serve(&mut bytes.as_slice(), &mut output, 2, |_, state| {
            unsafe { on_segment(caption.as_ptr(), 0, 120, 0, state.user_data()) };
            assert!(state.take_error().is_none());
            Ok(caption.to_str().unwrap().to_owned())
        })
        .unwrap();
        assert_eq!(output.strip_prefix(b"READY 2\nTEXT 8193\n"), Some(caption.as_bytes()));
    }

    #[test]
    fn malformed_headers_fail_before_reading_pcm() {
        for bytes in [
            header(32_000_001, 16_000, 1, 0, 0),
            header(0, 16_000, 1, 0, 0),
            header(1, 16_000, 0, 0, 0),
            header(3, 16_000, 2, 0, 0),
            header(1, 0, 1, 0, 0),
            header(1, 384_001, 1, 0, 0),
            header(32_000_000, 8_000, 1, 0, 0),
            header(1, 16_000, 1, 1, 0),
            header(1, 16_000, 1, 4, 0),
            header(1, 16_000, 1, 0, 4),
        ] {
            let error = read_request(&mut bytes.as_slice(), 2).err().unwrap();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn caption_modes_require_a_negotiated_protocol() {
        for mode in [2, 3] {
            let bytes = header(1, 16_000, 1, 0, mode);
            let error = read_request(&mut bytes.as_slice(), 1).err().unwrap();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn structured_words_are_never_sent_under_the_plain_text_ownership_protocol() {
        let mut bytes = header(1, 16_000, 1, 0, 4);
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(1_u32.to_le_bytes());
        bytes.extend(1_i16.to_le_bytes());
        assert!(read_request(&mut bytes.as_slice(), 3).is_err());
        assert_eq!(read_request(&mut bytes.as_slice(), 4).unwrap().unwrap().owned, Some(0..1));
    }

    #[test]
    fn rejects_nonletters_in_language_before_reading_pcm() {
        for code in [b"e\0", b"e1", b"\xc3\xa9"] {
            let mut bytes = header(1, 16_000, 1, 2, 0);
            bytes.extend(code);
            let error = read_request(&mut bytes.as_slice(), 1).err().unwrap();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn eof_only_succeeds_at_an_exchange_boundary() {
        assert!(read_request(&mut [].as_slice(), 1).unwrap().is_none());
        let mut partial_pcm = header(1, 16_000, 1, 0, 0);
        partial_pcm.push(42);
        for mut bytes in [&[1][..], partial_pcm.as_slice()] {
            let error = read_request(&mut bytes, 1).err().unwrap();
            assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
        }
    }

    #[test]
    fn downmixes_frames_crossing_the_input_buffer_boundary() {
        let mut bytes = header(8193, 16_000, 3, 0, 0);
        bytes.resize(12 + 8190 * 2, 0);
        for sample in [i16::MIN, i16::MIN, i16::MIN] {
            bytes.extend(sample.to_le_bytes());
        }
        let request = read_request(&mut bytes.as_slice(), 1).unwrap().unwrap();
        assert_eq!(request.pcm.len(), 2731);
        assert_eq!(request.pcm[2729..], [0.0, -1.0]);
    }

    #[test]
    fn only_full_transcription_above_thirty_seconds_requests_chunking() {
        assert!(!use_chunked(false, 480_001));
        assert!(!use_chunked(true, 480_000));
        assert!(use_chunked(true, 480_001));
    }

    #[test]
    fn oversized_or_failed_result_leaves_next_request_in_sync() {
        let mut bytes = Vec::new();
        for _ in 0..3 {
            bytes.extend(header(1, 16_000, 1, 0, 0));
            bytes.extend(0_i16.to_le_bytes());
        }
        let mut output = Vec::new();
        let mut requests = 0;
        serve(&mut bytes.as_slice(), &mut output, 1, |_, _| {
            requests += 1;
            match requests {
                1 => Err(DecodeError::Native(std::io::Error::other(
                    "native decoder failure",
                ))),
                2 => Ok("x".repeat(1_048_577)),
                _ => Ok("ok".to_owned()),
            }
        })
        .unwrap();
        assert_eq!(output, b"READY 1\nERROR\nERROR\nTEXT 2\nok");
    }
}
