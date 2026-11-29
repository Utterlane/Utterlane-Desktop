use super::{BLOCK_SAMPLES, InputError, InputFormat, InputSession, Producer, guard_native, launch};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

/// List input endpoint names on the default host without starting a stream. Equal friendly names are possible. Skip endpoints whose names became unreadable, but surface the diagnostic if no endpoint could be read.
pub fn list_input_devices() -> Result<Vec<String>, InputError> {
    guard_native(|| {
        let devices = cpal::default_host().input_devices().map_err(input_error)?;
        let mut names = readable(devices.map(|device| device.name().map_err(input_error)))?;
        names.sort();
        Ok(names)
    })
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
    let name = device.map(str::to_owned);
    launch(move |input| open(name.as_deref(), input), consumer)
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
        Some(name) => {
            let devices = host.input_devices().map_err(input_error)?;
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
    }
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
        .ok_or_else(|| input_error(format!("microphone {name:?} is unavailable")))?;
    if matching.next().is_some() {
        return Err(input_error(format!(
            "more than one microphone is named {name:?}; select the system default or give devices distinct names"
        )));
    }
    Ok(selected)
}

fn open(name: Option<&str>, input: Producer) -> Result<Stream, InputError> {
    let device = selected_device(name)?;
    let supported = device.default_input_config().map_err(input_error)?;
    let config = supported.config();
    if config.channels == 0
        || usize::from(config.channels) > BLOCK_SAMPLES
        || config.sample_rate.0 == 0
    {
        return Err(input_error(
            "unsupported microphone channel count or sample rate",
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
            "unsupported microphone sample format {other}"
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
