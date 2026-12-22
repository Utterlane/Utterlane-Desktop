use super::{Capture, Frame, Snapshot};
use std::ffi::CStr;
use std::fmt::Write as _;

pub(crate) const XML: &CStr = c"<node><interface name='io.github.lrq3000.Utterlane.Hud1'>
  <method name='Open'><arg direction='in' type='u'/><arg direction='in' type='u'/><arg direction='in' type='as'/><arg direction='out' type='s'/><arg direction='out' type='a{sv}'/></method>
  <method name='Read'><arg direction='in' type='s'/><arg direction='in' type='t'/><arg direction='in' type='t'/><arg direction='out' type='a{sv}'/><arg direction='out' type='a{sv}'/></method>
  <method name='ReportView'><arg direction='in' type='s'/><arg direction='in' type='b'/><arg direction='in' type='u'/><arg direction='in' type='b'/><arg direction='in' type='b'/><arg direction='in' type='s'/><arg direction='in' type='t'/></method>
  <method name='Command'><arg direction='in' type='s'/><arg direction='in' type='t'/><arg direction='in' type='t'/><arg direction='in' type='s'/><arg direction='in' type='a{sv}'/><arg direction='out' type='s'/></method>
  <method name='Close'><arg direction='in' type='s'/></method>
  <signal name='Changed'><arg type='s'/></signal>
</interface></node>";

pub(crate) fn quote(text: &str) -> String {
    let mut result = String::with_capacity(text.len() + 2);
    result.push('\'');
    for ch in text.chars() {
        match ch {
            '\'' | '\\' => {
                result.push('\\');
                result.push(ch);
            }
            ch if ch.is_control() => {
                let _ = write!(result, "\\u{:04x}", u32::from(ch));
            }
            ch => result.push(ch),
        }
    }
    result.push('\'');
    result
}

pub(crate) fn empty() -> String {
    "@a{sv} {}".into()
}

pub(crate) fn snapshot(state: &Snapshot) -> String {
    let capture = match state.capture {
        Capture::Unavailable => "unavailable",
        Capture::Idle => "idle",
        Capture::Starting => "starting",
        Capture::Recording => "recording",
        Capture::StopTail => "stop_tail",
    };
    let progress = match (state.finishing, state.fraction, state.eta) {
        (false, _, _) => "unavailable",
        // Pending stale wins even when the retained measured fill reached 100%.
        (true, _, _) if state.estimate_unavailable => "stale",
        (true, Some(1.0), _) => "finishing",
        (true, Some(fraction), None) if fraction > 0.0 => "estimating",
        // The W6 renderer's measured view displays "Time unavailable" when there is no ETA, including before the first measurement.
        (true, _, _) => "measured",
    };
    let theme = if state.dark { "dark" } else { "light" };
    let progress_style = state.progress_style.wire_name();
    let mut rows = format!(
        "{{'instance': <{}>, 'revision': <uint64 {}>, 'epoch': <uint64 {}>, 'generation': <uint64 {}>, \
        'mode': <{}>, 'visible': <{}>, 'collapse': <{}>, 'theme': <'{theme}'>, 'scale': <uint32 {}>, \
        'capture': <'{capture}'>, 'status': <{}>, 'elapsed': <uint32 {}>, 'progressKind': <'{progress}'>, \
        'progressStyle': <'{progress_style}'>, \
        'keyboardWanted': <{}>, 'keyboardSerial': <uint64 {}>, 'cancelArmed': <{}>, 'raise': <uint64 {}>",
        quote(&state.instance),
        state.revision,
        state.epoch,
        state.generation,
        quote(&state.mode),
        state.visible,
        state.collapse,
        state.scale,
        quote(&state.status),
        state.elapsed,
        state.keyboard_wanted,
        state.keyboard_serial,
        state.cancel_armed,
        state.raise,
    );
    if let Some(take) = state.take {
        let _ = write!(rows, ", 'take': <uint64 {take}>");
    }
    if let Some(fraction) = state.fraction {
        let _ = write!(rows, ", 'fraction': <double {fraction:?}>");
    }
    if let Some(eta) = state.eta.filter(|_| !state.estimate_unavailable) {
        let _ = write!(rows, ", 'eta': <uint32 {eta}>");
    }
    if state.replay {
        rows.push_str(", 'replay': <true>");
    }
    for (key, value) in [
        ("caption", &state.caption),
        ("speaker", &state.speaker),
        ("warning", &state.warning),
        ("recognition", &state.recognition),
        ("progressTitle", &state.progress_title),
        ("progressReason", &state.progress_reason),
    ] {
        if let Some(text) = value {
            let _ = write!(rows, ", '{key}': <{}>", quote(text));
        }
    }
    rows.push('}');
    rows
}

pub(crate) fn frame(frame: &Frame) -> String {
    format!(
        "{{'generation': <uint64 {}>, 'sequence': <uint64 {}>, 'meterSequence': <uint64 {}>, \
        'levels': <@ad {:?}>, 'reveal': <double {:?}>, 'stripePhase': <double {:?}>}}",
        frame.generation,
        frame.sequence,
        frame.meter_sequence,
        frame.levels,
        frame.reveal,
        frame.stripe_phase,
    )
}
