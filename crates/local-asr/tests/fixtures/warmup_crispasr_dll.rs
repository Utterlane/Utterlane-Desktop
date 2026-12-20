//! Synthetic CrispASR shared library used only to verify resident worker warm-up behavior.
//!
//! It exports the pinned session ABI, records each recognition input, returns a distinct
//! warm-up result that must never reach the client, and can fail the first decode to exercise
//! the readiness failure path. It never performs inference.
use std::{
    ffi::{c_char, c_int, c_void, CStr},
    fs::{self, OpenOptions},
    io::Write,
    ptr,
    sync::{Mutex, OnceLock},
};

type ProgressCallback = unsafe extern "C" fn(c_int, c_int, *mut c_void);
type SegmentCallback = unsafe extern "C" fn(*const c_char, i64, i64, c_int, *mut c_void);
type TokenCallback = unsafe extern "C" fn(*const c_char, c_int, *mut c_void);

struct State {
    log: Option<String>,
    calls: u32,
    fail_warmup: bool,
    last_warmup: bool,
    progress: Option<ProgressCallback>,
    progress_data: usize,
    segment: Option<SegmentCallback>,
    segment_data: usize,
    token: Option<TokenCallback>,
    token_data: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            log: None,
            calls: 0,
            fail_warmup: false,
            last_warmup: false,
            progress: None,
            progress_data: 0,
            segment: None,
            segment_data: 0,
            token: None,
            token_data: 0,
        }
    }
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}

fn handle_sentinel() -> *mut c_void {
    Box::into_raw(Box::new(0u8)).cast::<c_void>()
}

unsafe fn release_sentinel(handle: *mut c_void) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle.cast::<u8>()) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_open_explicit(
    model: *const c_char,
    backend: *const c_char,
    _threads: c_int,
) -> *mut c_void {
    if model.is_null() || backend.is_null() {
        return ptr::null_mut();
    }
    let path = unsafe { CStr::from_ptr(model) }
        .to_string_lossy()
        .into_owned();
    let backend = unsafe { CStr::from_ptr(backend) }
        .to_string_lossy()
        .into_owned();
    let bytes = fs::read(&path).unwrap_or_default();
    let mut state = state().lock().unwrap_or_else(|error| error.into_inner());
    *state = State::default();
    state.fail_warmup = bytes.ends_with(b"warmupfail");
    let log = format!("{path}.warmup-calls");
    let _ = OpenOptions::new().create(true).write(true).truncate(true).open(&log);
    state.log = Some(log);
    let _ = fs::write(format!("{path}.open-backend"), backend);
    handle_sentinel()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_close(handle: *mut c_void) {
    unsafe { release_sentinel(handle) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_input_sample_rate(_handle: *mut c_void) -> c_int {
    16_000
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_set_progress_callback(
    _handle: *mut c_void,
    callback: Option<ProgressCallback>,
    data: *mut c_void,
) {
    let mut state = state().lock().unwrap_or_else(|error| error.into_inner());
    state.progress = callback;
    state.progress_data = data as usize;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_set_segment_callback(
    _handle: *mut c_void,
    callback: Option<SegmentCallback>,
    data: *mut c_void,
) {
    let mut state = state().lock().unwrap_or_else(|error| error.into_inner());
    state.segment = callback;
    state.segment_data = data as usize;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_set_token_callback(
    _handle: *mut c_void,
    callback: Option<TokenCallback>,
    data: *mut c_void,
) {
    let mut state = state().lock().unwrap_or_else(|error| error.into_inner());
    state.token = callback;
    state.token_data = data as usize;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_transcribe_lang(
    _handle: *mut c_void,
    samples: *const f32,
    count: c_int,
    _language: *const c_char,
) -> *mut c_void {
    let mut state = state().lock().unwrap_or_else(|error| error.into_inner());
    state.calls += 1;
    state.last_warmup = state.calls == 1;
    let all_zero = !samples.is_null()
        && count >= 0
        && unsafe { std::slice::from_raw_parts(samples, count as usize) }
            .iter()
            .all(|sample| *sample == 0.0);
    if let Some(log) = &state.log
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log)
    {
        let _ = writeln!(file, "call {} samples {} all_zero {}", state.calls, count, all_zero);
        let _ = file.flush();
    }
    if state.calls == 1 {
        if state.fail_warmup {
            return ptr::null_mut();
        }
        if let Some(segment) = state.segment {
            let caption = b"warm-up caption\0";
            unsafe { segment(caption.as_ptr().cast(), 0, 1_000, 0, state.segment_data as *mut c_void) };
        }
        if let Some(progress) = state.progress {
            unsafe { progress(1, 1, state.progress_data as *mut c_void) };
        }
        if let Some(token) = state.token {
            let text = b"warm-up token\0";
            unsafe { token(text.as_ptr().cast(), 0, state.token_data as *mut c_void) };
        }
    }
    handle_sentinel()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_result_n_segments(_result: *mut c_void) -> c_int {
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_result_segment_text(
    _result: *mut c_void,
    index: c_int,
) -> *const c_char {
    if index != 0 {
        return b"\0".as_ptr().cast();
    }
    let state = state().lock().unwrap_or_else(|error| error.into_inner());
    if state.last_warmup {
        b"warm-up leaked text\0".as_ptr().cast()
    } else {
        b"hello\0".as_ptr().cast()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_session_result_free(result: *mut c_void) {
    unsafe { release_sentinel(result) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_audio_resample(
    _input: *const f32,
    _samples: c_int,
    _from: c_int,
    _to: c_int,
    output: *mut *mut f32,
    count: *mut c_int,
) -> c_int {
    if !output.is_null() {
        unsafe { *output = ptr::null_mut() };
    }
    if !count.is_null() {
        unsafe { *count = 0 };
    }
    -1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn crispasr_audio_free(_input: *mut f32) {}
