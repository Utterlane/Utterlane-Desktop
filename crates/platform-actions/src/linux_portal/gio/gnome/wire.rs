use super::*;
use crate::gnome_hud::Command;
pub(super) use crate::gnome_hud::wire::*;

pub(super) enum Request {
    Open(u32, u32, Vec<String>),
    Read(String, u64, u64),
    Report(String, View),
    Command(String, u64, u64, Command),
    Close(String),
}

pub(super) fn uint32(value: &Variant<'_>) -> io::Result<u32> {
    if value.kind() != "u" {
        return Err(bad());
    }
    Ok(unsafe { (value.0.g_variant_get_uint32)(value.1) })
}

fn counter(value: &Variant<'_>) -> io::Result<u64> {
    if value.kind() != "t" {
        return Err(bad());
    }
    let value = unsafe { (value.0.g_variant_get_uint64)(value.1) };
    if value > (1 << 53) - 1 {
        return Err(bad());
    }
    Ok(value)
}

pub(super) fn boolean(value: &Variant<'_>) -> io::Result<bool> {
    if value.kind() != "b" {
        return Err(bad());
    }
    Ok(unsafe { (value.0.g_variant_get_boolean)(value.1) } != 0)
}

pub(super) fn request(method: &str, body: &Variant<'_>) -> io::Result<Request> {
    let arg = |n| body.child(n);
    let token = || -> io::Result<String> {
        let value = arg(0)?;
        let token = value.string()?;
        if token.len() != 48 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(bad());
        }
        Ok(token.into())
    };
    match (method, body.kind()) {
        ("Open", "(uuas)") => {
            let caps = arg(2)?;
            if caps.len() > 8 {
                return Err(bad());
            }
            let mut capabilities = Vec::new();
            for index in 0..caps.len() {
                let cap = caps.child(index)?;
                let cap = cap.string()?;
                if cap.len() > 64 {
                    return Err(bad());
                }
                capabilities.push(cap.into());
            }
            Ok(Request::Open(
                uint32(&arg(0)?)?,
                uint32(&arg(1)?)?,
                capabilities,
            ))
        }
        ("Read", "(stt)") => Ok(Request::Read(
            token()?,
            counter(&arg(1)?)?,
            counter(&arg(2)?)?,
        )),
        ("Close", "(s)") => Ok(Request::Close(token()?)),
        ("ReportView", "(sbubbst)") => Ok(Request::Report(
            token()?,
            View {
                mapped: boolean(&arg(1)?)?,
                width: uint32(&arg(2)?)?,
                hovered: boolean(&arg(3)?)?,
                held: boolean(&arg(4)?)?,
                keyboard: match arg(5)?.string()? {
                    "inactive" => Keyboard::Inactive,
                    "pending" => Keyboard::Pending,
                    "focused" => Keyboard::Focused,
                    "unavailable" => Keyboard::Unavailable,
                    _ => return Err(bad()),
                },
                serial: counter(&arg(6)?)?,
            },
        )),
        ("Command", "(sttsa{sv})") => {
            let opcode = arg(3)?;
            let args = arg(4)?;
            let command = match (opcode.string()?, args.len()) {
                ("Record", 0) => Command::Record,
                ("Stop", 0) => Command::Stop,
                ("CancelRecording", 0) => Command::CancelRecording,
                ("CancelRecordingDisarm", 0) => Command::CancelRecordingDisarm,
                ("Mode", 1) => {
                    let index = args.field(c"index")?;
                    if index.kind() != "i" {
                        return Err(bad());
                    }
                    let value = unsafe { (index.0.g_variant_get_int32)(index.1) };
                    match value {
                        0..=4 => Command::Mode(value as u8),
                        _ => return Err(bad()),
                    }
                }
                ("Recents", 0) => Command::Recents,
                ("Settings", 0) => Command::Settings,
                ("Restore", 0) => Command::Restore,
                ("Hide", 0) => Command::Hide,
                ("StepScale", 1) => {
                    let step = args.field(c"step")?;
                    if step.kind() != "i" {
                        return Err(bad());
                    }
                    match unsafe { (step.0.g_variant_get_int32)(step.1) } {
                        -1 => Command::StepScale(false),
                        1 => Command::StepScale(true),
                        _ => return Err(bad()),
                    }
                }
                ("KeyboardControl", count) if count <= 2 => {
                    match (args.field(c"action")?.string()?, count) {
                        ("enter", 1) => Command::KeyboardEnter,
                        ("leave", 2) => Command::KeyboardLeave(counter(&args.field(c"serial")?)?),
                        _ => return Err(bad()),
                    }
                }
                _ => return Err(bad()),
            };
            Ok(Request::Command(
                token()?,
                counter(&arg(1)?)?,
                counter(&arg(2)?)?,
                command,
            ))
        }
        _ => Err(bad()),
    }
}

#[cfg(test)]
#[test]
#[ignore = "Requires the optional system GIO runtime; does not connect to a real bus"]
fn gnome_wire_gio() {
    let gio = Gio::load().unwrap();
    let node = unsafe { (gio.g_dbus_node_info_new_for_xml)(XML.as_ptr(), null_mut()) };
    assert!(!node.is_null());
    unsafe { (gio.g_dbus_node_info_unref)(node) };
    let caption = "literal 'quotes', \\, newline\nand 👋".to_string();
    let sample = Snapshot {
        caption: Some(caption.clone()),
        raise: 9,
        ..Snapshot::default()
    };
    let encoded = format!("({}, {})", quote("token"), snapshot(&sample));
    let response = Variant::parse(&gio, &encoded).unwrap();
    assert_eq!(response.kind(), "(sa{sv})");
    let state = response.child(1).unwrap();
    assert_eq!(state.field(c"caption").unwrap().string().unwrap(), caption);
    assert_eq!(state.field(c"revision").unwrap().kind(), "t");
    assert_eq!(state.field(c"raise").unwrap().kind(), "t");
    let encoded = format!(
        "({}, {})",
        empty(),
        frame(&Frame {
            levels: vec![0., 0.5, 1.],
            ..Frame::default()
        })
    );
    let response = Variant::parse(&gio, &encoded).unwrap();
    assert_eq!(response.kind(), "(a{sv}a{sv})");
    assert_eq!(
        response.child(1).unwrap().field(c"levels").unwrap().kind(),
        "ad"
    );
    let encoded = format!(
        "('{}', uint64 42, uint64 7, 'StepScale', {{'step': <int32 1>}})",
        "a".repeat(48)
    );
    let call = Variant::parse(&gio, &encoded).unwrap();
    assert!(matches!(
        request("Command", &call),
        Ok(Request::Command(_, 42, 7, Command::StepScale(true)))
    ));
}
