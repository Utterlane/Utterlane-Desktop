use super::{
    BLOCK_SAMPLES, CaptureSource, InputError, InputFormat, InputSession, Producer, guard_native,
    launch_timed,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfig,
};

/// List input endpoint names on the default host without starting a stream. Equal friendly names are possible. Skip endpoints whose names became unreadable, but surface the diagnostic if no endpoint could be read.
pub fn list_input_devices() -> Result<Vec<String>, InputError> {
    guard_native(|| {
        let devices = cpal::default_host().input_devices().map_err(input_error)?;
        endpoint_names(devices)
    })
}

fn endpoint_names(devices: impl Iterator<Item = Device>) -> Result<Vec<String>, InputError> {
    let mut names = readable(devices.map(|device| device.name().map_err(input_error)))?;
    names.sort();
    Ok(names)
}

/// WASAPI render endpoints on Windows; explicitly named monitor inputs where the Linux host exposes them. CPAL's default ALSA backend usually exposes only generic pulse/pipewire bridges, which are not evidence of a monitor.
pub fn list_playback_devices() -> Result<Vec<String>, InputError> {
    #[cfg(target_os = "windows")]
    return guard_native(|| {
        endpoint_names(cpal::default_host().output_devices().map_err(input_error)?)
    });
    #[cfg(target_os = "linux")]
    return list_input_devices()
        .map(|names| names.into_iter().filter(|n| monitor_name(n)).collect());
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    Ok(Vec::new())
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn monitor_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "monitor" || name.starts_with("monitor of ") || name.ends_with(".monitor")
}

fn readable<T>(items: impl Iterator<Item = Result<T, InputError>>) -> Result<Vec<T>, InputError> {
    let mut available = Vec::new();
    let mut first_error = None;
    for item in items {
        match item {
            Ok(value) => available.push(value),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    if available.is_empty()
        && let Some(error) = first_error
    {
        return Err(error);
    }
    Ok(available)
}

/// Open the system default (`None`) or an exact, unique endpoint name. Run off the GUI thread: device setup is synchronous, first-frame readiness is not.
///
/// The single consumer worker delivers complete interleaved frames in order. Return `Ok(())` only when the entire block has been accepted by the authoritative sink. An `Err(message)` stops capture, is never retried, and is visible through both `status` and `stop`. Keep recognition or other optional work independent of this callback.
pub fn start_input<C>(device: Option<&str>, consumer: C) -> Result<InputSession, InputError>
where
    C: FnMut(InputFormat, &[i16]) -> Result<(), String> + Send + 'static,
{
    start_source(CaptureSource::Input(device.map(str::to_owned)), consumer)
}

/// As `start_input`, with an explicit, single route. An unavailable or ambiguous route fails rather than silently changing what is recorded.
pub fn start_source<C>(source: CaptureSource, mut consumer: C) -> Result<InputSession, InputError>
where
    C: FnMut(InputFormat, &[i16]) -> Result<(), String> + Send + 'static,
{
    start_source_timed(
        source,
        move |format, pcm, _, _| consumer(format, pcm),
        |_, _| {},
    )
}

/// As `start_source`, also providing the host callback arrival instant and the opened endpoint's label where available. Independent device clocks are not synchronized. `ended` runs on the owner thread after drain, even on source loss.
pub fn start_source_timed<C, E>(
    source: CaptureSource,
    consumer: C,
    ended: E,
) -> Result<InputSession, InputError>
where
    C: FnMut(InputFormat, &[i16], std::time::Instant, Option<&str>) -> Result<(), String>
        + Send
        + 'static,
    E: FnOnce(u64, Option<&InputError>) + Send + 'static,
{
    launch_timed(move |input| open(source, input), consumer, ended)
}

fn input_error(error: impl std::fmt::Display) -> InputError {
    InputError::Input(error.to_string())
}

fn selected_device(name: Option<&str>) -> Result<Device, InputError> {
    let host = cpal::default_host();
    match name {
        None => host
            .default_input_device()
            .ok_or_else(|| input_error("no default microphone is available")),
        Some(name) => named_endpoint(name, host.input_devices().map_err(input_error)?),
    }
}

fn named_endpoint(name: &str, devices: impl Iterator<Item = Device>) -> Result<Device, InputError> {
    unique_named(
        name,
        devices.map(|device| {
            device
                .name()
                .map(|label| (label, device))
                .map_err(input_error)
        }),
    )
}

pub(super) fn unique_named<T>(
    name: &str,
    devices: impl Iterator<Item = Result<(String, T), InputError>>,
) -> Result<T, InputError> {
    let mut matching = readable(devices)?
        .into_iter()
        .filter(|(label, _)| label == name);
    let (_, selected) = matching
        .next()
        .ok_or_else(|| input_error(format!("audio endpoint {name:?} is unavailable")))?;
    if matching.next().is_some() {
        return Err(input_error(format!(
            "more than one audio endpoint is named {name:?}; give devices distinct names"
        )));
    }
    Ok(selected)
}

fn input_endpoint(name: Option<&str>) -> Result<(Device, SupportedStreamConfig), InputError> {
    let device = selected_device(name)?;
    let config = device.default_input_config().map_err(input_error)?;
    Ok((device, config))
}

#[cfg(target_os = "windows")]
fn playback_endpoint(name: Option<&str>) -> Result<(Device, SupportedStreamConfig), InputError> {
    let host = cpal::default_host();
    let device = match name {
        Some(name) => named_endpoint(name, host.output_devices().map_err(input_error)?)?,
        None => host
            .default_output_device()
            .ok_or_else(|| input_error("no default playback endpoint is available"))?,
    };
    // CPAL 0.16 sets AUDCLNT_STREAMFLAGS_LOOPBACK when building an input stream on a WASAPI render endpoint. Its default_input_config would reject this same endpoint.
    let config = device.default_output_config().map_err(input_error)?;
    Ok((device, config))
}

#[cfg(target_os = "linux")]
fn playback_endpoint(name: Option<&str>) -> Result<(Device, SupportedStreamConfig), InputError> {
    let name = name.filter(|n| monitor_name(n)).ok_or_else(|| {
        input_error("select an exposed playback monitor input; no default monitor is available")
    })?;
    input_endpoint(Some(name))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn playback_endpoint(_: Option<&str>) -> Result<(Device, SupportedStreamConfig), InputError> {
    Err(input_error(
        "native playback capture is unavailable on this platform",
    ))
}

fn open(source: CaptureSource, input: Producer) -> Result<Stream, InputError> {
    let (device, supported) = match source {
        CaptureSource::Input(name) => input_endpoint(name.as_deref()),
        CaptureSource::Playback(name) => playback_endpoint(name.as_deref()),
    }?;
    let config = supported.config();
    if let Ok(name) = device.name() {
        let _ = input.state.endpoint_name.set(name);
    }
    if config.channels == 0
        || usize::from(config.channels) > BLOCK_SAMPLES
        || config.sample_rate.0 == 0
    {
        return Err(input_error(
            "unsupported capture channel count or sample rate",
        ));
    }
    let stream = match supported.sample_format() {
        SampleFormat::I8 => build::<i8>(&device, &config, input),
        SampleFormat::I16 => build::<i16>(&device, &config, input),
        SampleFormat::I24 => build::<cpal::I24>(&device, &config, input),
        SampleFormat::I32 => build::<i32>(&device, &config, input),
        SampleFormat::I64 => build::<i64>(&device, &config, input),
        SampleFormat::U8 => build::<u8>(&device, &config, input),
        SampleFormat::U16 => build::<u16>(&device, &config, input),
        SampleFormat::U32 => build::<u32>(&device, &config, input),
        SampleFormat::U64 => build::<u64>(&device, &config, input),
        SampleFormat::F32 => build::<f32>(&device, &config, input),
        SampleFormat::F64 => build::<f64>(&device, &config, input),
        other => Err(input_error(format!(
            "unsupported capture sample format {other}"
        ))),
    }?;
    stream.play().map_err(input_error)?;
    Ok(stream)
}

fn build<T: SizedSample>(
    device: &Device,
    config: &StreamConfig,
    mut input: Producer,
) -> Result<Stream, InputError>
where
    i16: FromSample<T>,
{
    let format = InputFormat {
        channels: config.channels,
        sample_rate: config.sample_rate.0,
    };
    let state = input.state.clone();
    device
        .build_input_stream(
            config,
            move |pcm: &[T], _| input.push(format, pcm),
            move |error| state.fail(input_error(error)),
            None,
        )
        .map_err(input_error)
}
