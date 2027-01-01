use super::*;
use std::cell::Cell;

mod layer_host;

struct FakeBus {
    shell: Cell<bool>,
    publisher: Cell<bool>,
    replaced: Cell<bool>,
    compositor: Credentials,
    approved_shell: bool,
    paired: bool,
    kde: Option<(HelperPeer, Credentials)>,
    wlroots: Option<(HelperPeer, Credentials)>,
}

impl Default for FakeBus {
    fn default() -> Self {
        Self {
            shell: Cell::new(true),
            publisher: Cell::new(true),
            replaced: Cell::new(false),
            compositor: Credentials { uid: 1000, pid: 87 },
            approved_shell: true,
            paired: true,
            kde: None,
            wlroots: None,
        }
    }
}

impl Identity for FakeBus {
    fn owner(&self, name: &str) -> Option<String> {
        match name {
            SHELL if self.shell.get() => Some(
                if self.replaced.get() {
                    ":1.43"
                } else {
                    ":1.42"
                }
                .into(),
            ),
            NAME if self.publisher.get() => Some(":1.9".into()),
            ":1.42" if !self.replaced.get() => Some(":1.42".into()),
            ":1.43" if self.replaced.get() => Some(":1.43".into()),
            _ => None,
        }
    }

    fn credentials(&self, sender: &str) -> Option<Credentials> {
        match sender {
            ":1.9" => Some(Credentials {
                uid: 1000,
                pid: 350,
            }),
            ":1.42" => Some(Credentials { uid: 1000, pid: 87 }),
            ":1.43" => Some(Credentials { uid: 1000, pid: 88 }),
            _ => None,
        }
    }

    fn compositor(&self) -> Option<Credentials> {
        Some(self.compositor)
    }
    fn approved_shell(&self, _: u32) -> bool {
        self.approved_shell
    }
    fn paired_extension(&self, _: &str) -> bool {
        self.paired
    }

    fn launched_helper(&self, renderer: Renderer, sender: &str, credential: Credentials) -> bool {
        match renderer {
            Renderer::Kde => &self.kde,
            Renderer::Wlroots => &self.wlroots,
            Renderer::Gnome => return false,
        }
        .as_ref()
        .is_some_and(|(peer, child)| peer.matches(sender, *child, credential))
    }
}

fn state() -> Snapshot {
    Snapshot {
        visible: true,
        caption: Some("Synthetic caption".into()),
        ..Snapshot::default()
    }
}

#[test]
fn an_explicit_raise_serial_never_moves_backwards() {
    let mut endpoint = Endpoint::new("instance".into());
    endpoint.update(Snapshot {
        raise: 3,
        ..state()
    });
    endpoint.update(Snapshot {
        raise: 2,
        ..state()
    });
    assert_eq!(endpoint.state.raise, 3);
}

#[test]
fn wlroots_requires_its_own_capabilities_a_live_child_and_a_native_map() {
    let now = Instant::now();
    let mut endpoint = Endpoint::for_renderer("instance".into(), Renderer::Wlroots);
    endpoint.update(Snapshot {
        capture: Capture::Idle,
        ..state()
    });
    let challenge = "12".repeat(32);
    let child = Credentials { uid: 1000, pid: 87 };
    let mut bus = FakeBus::default();
    let caps = &["wlroots-layer-shell", "wlroots-verified-wayland-peer"];
    let open = |endpoint: &mut Endpoint, bus: &FakeBus, sender, capabilities| {
        endpoint.open(
            Open {
                publisher: ":1.9",
                sender,
                version: (1, 0),
                capabilities,
            },
            bus,
            "token".into(),
            now,
        )
    };
    assert!(!open(&mut endpoint, &bus, ":1.42", caps));
    bus.kde = Some((
        HelperPeer::from_echo(&challenge, format!(":1.42 {challenge}").as_bytes()).unwrap(),
        child,
    ));
    assert!(
        !open(&mut endpoint, &bus, ":1.42", caps),
        "KDE admission is not transferable"
    );
    bus.wlroots = bus.kde.take();
    assert!(!open(&mut endpoint, &bus, ":1.43", caps));
    assert!(!open(&mut endpoint, &bus, ":1.42", &caps[..1]));
    assert!(open(&mut endpoint, &bus, ":1.42", caps));
    let mut host = crate::gnome_hud::layer_host::Host::new(4).unwrap();
    let initial = endpoint
        .read(":1.42", "token", 0, 0, now)
        .unwrap()
        .0
        .unwrap();
    assert!(host.snapshot(initial.clone(), now));
    assert!(host.configured());
    endpoint
        .report(":1.42", "token", host.view(0), now)
        .unwrap();
    assert_eq!(
        endpoint.command(":1.42", "token", 1, 0, Command::Record, now),
        Some(Receipt::Unavailable)
    );
    assert!(host.mapped(now));
    endpoint
        .report(":1.42", "token", host.view(0), now)
        .unwrap();
    assert!(host.capture_press(true, now));
    let record = host.capture_release(true, now).unwrap();
    assert_eq!(
        endpoint.command(":1.42", "token", 2, record.epoch, record.command, now),
        Some(Receipt::Dispatch)
    );
    endpoint.receipt(2, Receipt::Accepted);
    assert_eq!(
        endpoint.command(":1.42", "token", 2, record.epoch, record.command, now),
        Some(Receipt::Accepted)
    );
    endpoint.update(Snapshot {
        epoch: 1,
        capture: Capture::Recording,
        ..state()
    });
    assert_eq!(
        endpoint.command(":1.42", "token", 3, record.epoch, record.command, now),
        Some(Receipt::Stale)
    );
    endpoint.frame(Frame {
        reveal: 1.0,
        levels: vec![0.4],
        ..Frame::default()
    });
    assert_eq!(endpoint.notify(now), Some((":1.42", "token")));
    assert_eq!(
        endpoint.notification_deadline(),
        Some(now + Duration::from_secs(3))
    );
    let (revision, sequence) = host.cursors();
    let (snapshot, frame) = endpoint
        .read(":1.42", "token", revision, sequence, now)
        .unwrap();
    assert!(host.snapshot(snapshot.unwrap().clone(), now));
    assert!(host.frame(frame.unwrap().clone()));
    assert_eq!(host.presentation().unwrap().1.unwrap().levels, [0.4]);
    let current = endpoint.command_guard().unwrap();
    endpoint.revoke_peer().unwrap();
    host.closed();
    assert!(host.presentation().is_none());
    assert!(!current.load(Ordering::Acquire));
    assert!(endpoint.read(":1.42", "token", 0, 0, now).is_none());
    assert!(endpoint.state.caption.is_none());
}

#[test]
fn kde_opens_only_for_the_challenged_live_child_on_the_publisher_bus() {
    let now = Instant::now();
    let mut endpoint = Endpoint::for_renderer("instance".into(), Renderer::Kde);
    endpoint.update(state());
    let mut bus = FakeBus::default();
    let challenge = "ab".repeat(32);
    bus.kde = HelperPeer::from_echo(&challenge, format!(":1.42 {challenge}").as_bytes())
        .map(|peer| (peer, Credentials { uid: 1000, pid: 87 }));
    let open = |endpoint: &mut Endpoint, bus: &FakeBus, sender, caps, token: &str| {
        endpoint.open(
            Open {
                publisher: ":1.9",
                sender,
                version: (1, 0),
                capabilities: caps,
            },
            bus,
            token.into(),
            now,
        )
    };
    let caps = &[
        "render-ready-frames",
        "typed-commands",
        "kde-plasma-layer-shell",
        "kde-verified-wayland-peer",
    ];
    assert!(!open(&mut endpoint, &bus, ":1.42", &[CAPABILITY], "shell"));
    assert!(!open(&mut endpoint, &bus, ":1.42", &caps[..3], "old-host"));
    assert!(!open(&mut endpoint, &bus, ":1.43", caps, "look-alike"));
    bus.replaced.set(true);
    assert!(!open(&mut endpoint, &bus, ":1.42", caps, "old-child"));
    bus.replaced.set(false);
    bus.publisher.set(false);
    assert!(!open(&mut endpoint, &bus, ":1.42", caps, "old-publisher"));
    bus.publisher.set(true);
    assert!(open(&mut endpoint, &bus, ":1.42", caps, "first"));
    assert_eq!(
        endpoint.owner_lost(":1.42", ":1.42", ":1.9"),
        Some(OwnerLoss::Renderer)
    );
    let guard = endpoint.command_guard().unwrap();
    endpoint.revoke_peer().unwrap();
    assert!(!guard.load(Ordering::Acquire));
    assert!(endpoint.read(":1.42", "first", 0, 0, now).is_none());
    assert!(endpoint.state.caption.is_none());

    bus.replaced.set(true);
    bus.kde = HelperPeer::from_echo(&challenge, format!(":1.43 {challenge}").as_bytes())
        .map(|peer| (peer, Credentials { uid: 1000, pid: 88 }));
    endpoint.update(state());
    assert!(open(&mut endpoint, &bus, ":1.43", caps, "second"));
    assert!(endpoint.read(":1.43", "first", 0, 0, now).is_none());
    assert!(
        !endpoint.attached(),
        "a replacement must report its own mapped view"
    );
    let (initial, _) = endpoint.read(":1.43", "second", 0, 0, now).unwrap();
    assert_eq!(
        initial.unwrap().caption.as_deref(),
        Some("Synthetic caption")
    );
}

#[test]
fn kde_bootstrap_rejects_wrong_challenge_and_malformed_bus_names() {
    let challenge = "01".repeat(32);
    for echo in [
        format!(":1.4 {}", "02".repeat(32)),
        format!("io.github.lrq3000.Hud {challenge}"),
        format!(":1.4 {challenge}\n"),
        format!(":1.4.2 {challenge}"),
    ] {
        assert!(HelperPeer::from_echo(&challenge, echo.as_bytes()).is_none());
    }
    let echo = format!(":1.4 {challenge}");
    let peer = HelperPeer::from_echo(&challenge, echo.as_bytes()).unwrap();
    let child = Credentials { uid: 1000, pid: 87 };
    assert!(!peer.matches(":1.5", child, child));
    assert!(!peer.matches(":1.4", child, Credentials { uid: 1000, pid: 88 }));
    assert!(peer.matches(":1.4", child, child));
}

#[test]
fn kde_requires_a_mapped_view_for_keyboard_and_commands() {
    let now = Instant::now();
    let mut endpoint = Endpoint::for_renderer("instance".into(), Renderer::Kde);
    endpoint.update(state());
    let challenge = "ab".repeat(32);
    let bus = FakeBus {
        kde: Some((
            HelperPeer::from_echo(&challenge, format!(":1.42 {challenge}").as_bytes()).unwrap(),
            Credentials { uid: 1000, pid: 87 },
        )),
        ..FakeBus::default()
    };
    assert!(endpoint.open(
        Open {
            publisher: ":1.9",
            sender: ":1.42",
            version: (1, 0),
            capabilities: &["kde-plasma-layer-shell", "kde-verified-wayland-peer"]
        },
        &bus,
        "token".into(),
        now
    ));
    assert!(endpoint.read(":1.42", "token", 0, 0, now).is_some());
    assert!(!endpoint.attached());
    assert_eq!(
        endpoint.command(":1.42", "token", 1, 0, Command::KeyboardEnter, now),
        Some(Receipt::Unavailable)
    );
    endpoint
        .report(
            ":1.42",
            "token",
            View {
                mapped: true,
                ..View::default()
            },
            now,
        )
        .unwrap();
    assert!(endpoint.attached());
    assert_eq!(
        endpoint.command(":1.42", "token", 2, 0, Command::KeyboardEnter, now),
        Some(Receipt::Dispatch)
    );
    endpoint
        .report(":1.42", "token", View::default(), now)
        .unwrap();
    assert!(!endpoint.attached());
}

#[test]
fn kde_route_only_applies_to_a_plasma_wayland_session() {
    assert_eq!(
        Renderer::from_session("wayland", "KDE"),
        Some(Renderer::Kde)
    );
    assert_eq!(
        Renderer::from_session("Wayland", "vendor:PLASMA"),
        Some(Renderer::Kde)
    );
    assert_eq!(Renderer::from_session("x11", "KDE"), None);
    assert_eq!(Renderer::from_session("wayland", "KDE-compatible"), None);
    assert_eq!(
        Renderer::from_session("wayland", "ubuntu:GNOME"),
        Some(Renderer::Gnome)
    );
}

#[test]
fn kde_view_probe_and_updates_require_read_acknowledgement() {
    let now = Instant::now();
    let mut endpoint = Endpoint::for_renderer("instance".into(), Renderer::Kde);
    endpoint.update(state());
    let challenge = "ab".repeat(32);
    let bus = FakeBus {
        kde: Some((
            HelperPeer::from_echo(&challenge, format!(":1.42 {challenge}").as_bytes()).unwrap(),
            Credentials { uid: 1000, pid: 87 },
        )),
        ..FakeBus::default()
    };
    assert!(endpoint.open(
        Open {
            publisher: ":1.9",
            sender: ":1.42",
            version: (1, 0),
            capabilities: &["kde-plasma-layer-shell", "kde-verified-wayland-peer"],
        },
        &bus,
        "token".into(),
        now,
    ));
    endpoint
        .report(
            ":1.42",
            "token",
            View {
                mapped: true,
                ..View::default()
            },
            now,
        )
        .unwrap();
    assert!(endpoint.notification_deadline().is_none());
    endpoint.probe();
    assert_eq!(endpoint.notify(now), Some((":1.42", "token")));
    assert_eq!(
        endpoint.notification_deadline(),
        Some(now + Duration::from_secs(3))
    );
    endpoint.probe();
    assert!(endpoint.notify(now + Duration::from_millis(100)).is_none());
    assert_eq!(
        endpoint.notification_deadline(),
        Some(now + Duration::from_secs(3))
    );
    assert!(
        endpoint
            .read(":1.42", "token", 0, 0, now + Duration::from_millis(200))
            .is_some()
    );
    assert!(endpoint.notification_deadline().is_none());
}

fn open(
    model: &mut Endpoint,
    bus: &FakeBus,
    sender: &str,
    token: &str,
    major: u32,
    now: Instant,
) -> Option<Snapshot> {
    model
        .open(
            Open {
                publisher: ":1.9",
                sender,
                version: (major, 0),
                capabilities: &[CAPABILITY],
            },
            bus,
            token.into(),
            now,
        )
        .then(|| model.state.clone())
}

#[test]
fn identity_requires_the_current_shell_in_this_wayland_session_and_the_paired_package() {
    let good = FakeBus::default();
    assert!(attest(&good, Renderer::Gnome, ":1.9", ":1.42"));
    assert!(
        !attest(&good, Renderer::Gnome, ":1.9", ":1.43"),
        "same UID is insufficient"
    );
    for bad in [
        FakeBus {
            compositor: Credentials { uid: 1000, pid: 88 },
            ..FakeBus::default()
        },
        FakeBus {
            approved_shell: false,
            ..FakeBus::default()
        },
        FakeBus {
            paired: false,
            ..FakeBus::default()
        },
        FakeBus {
            shell: Cell::new(false),
            ..FakeBus::default()
        },
        FakeBus {
            publisher: Cell::new(false),
            ..FakeBus::default()
        },
    ] {
        assert!(!attest(&bad, Renderer::Gnome, ":1.9", ":1.42"));
    }
}

#[test]
fn only_the_current_confirmed_session_can_read_and_command() {
    let now = Instant::now();
    let mut model = Endpoint::new("instance".into());
    let bus = FakeBus::default();
    model.update(state());
    assert!(open(&mut model, &bus, ":1.42", "token", 2, now).is_none());
    assert!(open(&mut model, &bus, ":1.43", "token", 1, now).is_none());
    let initial = open(&mut model, &bus, ":1.42", "token", 1, now).unwrap();
    assert_eq!(initial.caption.as_deref(), Some("Synthetic caption"));
    assert!(model.read(":1.43", "token", 0, 0, now).is_none());
    assert!(model.read(":1.42", "other", 0, 0, now).is_none());
    assert!(
        model
            .command(":1.42", "token", 1, 0, Command::Restore, now)
            .is_none()
    );
    assert!(
        model
            .read(":1.42", "token", initial.revision, 0, now)
            .is_some()
    );
    assert_eq!(
        model.command(":1.42", "token", 1, 0, Command::Restore, now),
        Some(Receipt::Dispatch)
    );
    model.receipt(1, Receipt::Accepted);
    assert_eq!(
        model.command(":1.42", "token", 1, 0, Command::Restore, now),
        Some(Receipt::Accepted)
    );
    assert_eq!(
        model.command(":1.42", "token", 2, 1, Command::Restore, now),
        Some(Receipt::Stale)
    );
    assert!(!model.close(":1.43", "token"));
    assert!(model.close(":1.42", "token"));
    assert!(model.read(":1.42", "token", 0, 0, now).is_none());
}

#[test]
fn provisional_open_expires_and_new_open_rotates_the_token() {
    let now = Instant::now();
    let mut model = Endpoint::new("instance".into());
    let bus = FakeBus::default();
    open(&mut model, &bus, ":1.42", "old", 1, now).unwrap();
    assert!(model.expire(now + Duration::from_secs(3)));
    assert!(model.read(":1.42", "old", 0, 0, now).is_none());
    open(&mut model, &bus, ":1.42", "new", 1, now).unwrap();
    open(&mut model, &bus, ":1.42", "latest", 1, now).unwrap();
    assert!(model.read(":1.42", "new", 0, 0, now).is_none());
    assert!(model.read(":1.42", "latest", 0, 0, now).is_some());
    assert_eq!(model.owner_lost(SHELL, ":1.43", ":1.9"), None);
    bus.replaced.set(true);
    assert_eq!(
        model.owner_lost(SHELL, ":1.42", ":1.9"),
        Some(OwnerLoss::Renderer)
    );
    model.revoke_peer().unwrap();
    assert!(model.read(":1.42", "latest", 0, 0, now).is_none());
    assert!(open(&mut model, &bus, ":1.42", "stale", 1, now).is_none());
    assert_eq!(
        model.owner_lost(NAME, ":1.9", ":1.9"),
        Some(OwnerLoss::Publisher)
    );
}

#[test]
fn notifications_coalesce_and_read_drops_frames_from_an_old_presentation() {
    let now = Instant::now();
    let mut model = Endpoint::new("instance".into());
    model.update(state());
    let initial = open(&mut model, &FakeBus::default(), ":1.42", "token", 1, now).unwrap();
    model
        .read(":1.42", "token", initial.revision, 0, now)
        .unwrap();
    model.frame(Frame {
        reveal: 0.5,
        ..Frame::default()
    });
    assert_eq!(model.notify(now), Some((":1.42", "token")));
    model.frame(Frame {
        reveal: 0.7,
        ..Frame::default()
    });
    assert_eq!(model.notify(now), None);
    let (_, frame) = model
        .read(":1.42", "token", initial.revision, 0, now)
        .unwrap();
    assert_eq!(frame.unwrap().reveal, 0.7);
    assert_eq!(
        model.notify(now),
        None,
        "a Read acknowledgment must not create another update"
    );
    model.frame(Frame {
        reveal: 0.8,
        ..Frame::default()
    });
    model.update(Snapshot {
        take: Some(1),
        ..state()
    });
    let (snapshot, frame) = model
        .read(":1.42", "token", initial.revision, 0, now)
        .unwrap();
    assert!(snapshot.unwrap().generation > initial.generation);
    assert!(frame.is_none());
}

#[test]
fn disabled_unpaired_and_modified_installations_do_not_get_captions() {
    let now = Instant::now();
    let mut model = Endpoint::new("instance".into());
    model.update(state());
    let pin = "f9".repeat(32);
    let profile = format!("{{\"publisherSha256\": \"{pin}\"}}\n");
    let read = |profile: &str, modified| {
        matches_package(
            |name| match name {
                "profile.json" => Some(profile.as_bytes().to_vec()),
                "peer.js" if modified => Some(b"same UUID, different code".to_vec()),
                name => PACKAGE
                    .iter()
                    .find(|(file, _)| *file == name)
                    .map(|(_, bytes)| bytes.to_vec()),
            },
            &pin,
        )
    };
    for (profile, modified, opens) in [
        ("{\"fixture\": true}\n", false, false),
        ("{}\n", false, false),
        (&profile, true, false),
        (&profile, false, true),
    ] {
        let bus = FakeBus {
            paired: read(profile, modified),
            ..FakeBus::default()
        };
        assert_eq!(
            open(&mut model, &bus, ":1.42", "token", 1, now).is_some(),
            opens
        );
    }
}

#[test]
fn a_view_confirm_is_bounded_and_only_the_current_keyboard_serial_can_clear_focus() {
    let now = Instant::now();
    let mut model = Endpoint::new("instance".into());
    model.update(Snapshot {
        keyboard_serial: 2,
        keyboard_wanted: true,
        epoch: 5,
        ..state()
    });
    open(&mut model, &FakeBus::default(), ":1.42", "secret", 1, now).unwrap();
    assert!(model.view().is_none());
    let view = View {
        mapped: true,
        width: u32::MAX,
        keyboard: Keyboard::Focused,
        serial: 2,
        ..View::default()
    };
    assert_eq!(model.report(":1.43", "secret", view, now), None);
    assert_eq!(model.report(":1.42", "secret", view, now), Some(true));
    assert_eq!(model.view().unwrap().width, 8192);
    assert_eq!(
        model.report(":1.42", "secret", View { serial: 1, ..view }, now),
        Some(false)
    );
    assert_eq!(model.view().unwrap().keyboard, Keyboard::Focused);
    assert_eq!(
        model.command(":1.42", "secret", 1, 4, Command::KeyboardLeave(1), now),
        Some(Receipt::Stale)
    );
    assert_eq!(
        model.command(":1.42", "secret", 2, 4, Command::KeyboardLeave(2), now),
        Some(Receipt::Dispatch)
    );
    let guard = model.command_guard().unwrap();
    model.revoke_peer().unwrap();
    assert!(
        !guard.load(Ordering::Acquire),
        "queued callbacks must not survive revocation"
    );
}

#[test]
fn wire_payload_is_bounded_and_quotes_user_text_as_data() {
    let mut model = Endpoint::new("instance".into());
    model.update(Snapshot {
        caption: Some(format!("'\0\\\n{}", "😀".repeat(257))),
        ..state()
    });
    let caption = model.state.caption.as_deref().unwrap();
    assert!(!caption.contains('\0'));
    assert!(caption.encode_utf16().count() <= 512);
    let payload = wire::snapshot(&model.state);
    assert!(payload.contains(r"'caption': <'\'\\\u000a"));
    assert!(payload.contains("'revision': <uint64 1>"));
    assert!(wire::frame(&Frame::default()).contains("'levels': <@ad []>"));
    assert_eq!(wire::empty(), "@a{sv} {}");
    assert!(
        wire::XML
            .to_str()
            .unwrap()
            .contains("<signal name='Changed'><arg type='s'/></signal>")
    );
}

#[test]
fn replacement_session_does_not_inherit_the_previous_keyboard_request() {
    let now = Instant::now();
    let mut model = Endpoint::new("instance".into());
    let bus = FakeBus::default();
    let previous = Snapshot {
        keyboard_wanted: true,
        keyboard_serial: 9,
        ..state()
    };
    model.update(previous.clone());
    open(&mut model, &bus, ":1.42", "replacement", 1, now).unwrap();
    assert_eq!(model.disarm_keyboard(), Some(9));
    model.update(previous.clone());
    assert!(!model.state.keyboard_wanted);
    model.update(Snapshot {
        keyboard_serial: 10,
        ..previous
    });
    assert!(model.state.keyboard_wanted);
}

#[test]
fn a_hidden_presentation_does_not_send_caption_text_or_frames() {
    let now = Instant::now();
    let mut model = Endpoint::new("instance".into());
    model.update(state());
    let initial = open(&mut model, &FakeBus::default(), ":1.42", "token", 1, now).unwrap();
    model.update(Snapshot {
        visible: false,
        ..state()
    });
    model.frame(Frame {
        reveal: 1.0,
        ..Frame::default()
    });
    let (hidden, frame) = model
        .read(":1.42", "token", initial.revision, 0, now)
        .unwrap();
    assert!(hidden.unwrap().caption.is_none());
    assert!(frame.is_none());
    model.update(state());
    let (shown, _) = model
        .read(":1.42", "token", initial.revision, 0, now)
        .unwrap();
    assert_eq!(shown.unwrap().caption.as_deref(), Some("Synthetic caption"));
}

#[test]
fn finishing_status_distinguishes_unmeasured_estimation_from_a_measured_fill() {
    let waiting = Snapshot {
        finishing: true,
        ..state()
    };
    assert!(wire::snapshot(&waiting).contains("'progressKind': <'measured'>"));
    let estimating = Snapshot {
        fraction: Some(0.25),
        ..waiting.clone()
    };
    assert!(wire::snapshot(&estimating).contains("'progressKind': <'estimating'>"));
    let measured = Snapshot {
        eta: Some(4),
        ..estimating
    };
    assert!(wire::snapshot(&measured).contains("'progressKind': <'measured'>"));
    let complete = Snapshot {
        fraction: Some(1.0),
        ..waiting
    };
    assert!(wire::snapshot(&complete).contains("'progressKind': <'finishing'>"));
    let stale = Snapshot {
        finishing: true,
        fraction: Some(0.4),
        eta: Some(4),
        estimate_unavailable: true,
        ..state()
    };
    let payload = wire::snapshot(&stale);
    assert!(payload.contains("'progressKind': <'stale'>"), "{payload}");
    assert!(payload.contains("'fraction': <double 0.4>"), "{payload}");
    assert!(!payload.contains("'eta'"), "stale estimate must not expose a frozen number: {payload}");
    let full_stale = Snapshot {
        finishing: true,
        fraction: Some(1.0),
        eta: Some(1),
        estimate_unavailable: true,
        ..state()
    };
    let payload = wire::snapshot(&full_stale);
    assert!(payload.contains("'progressKind': <'stale'>"), "{payload}");
    assert!(payload.contains("'fraction': <double 1.0>"), "{payload}");
    assert!(!payload.contains("'eta'"), "{payload}");
    let complete = Snapshot {
        finishing: true,
        fraction: Some(1.0),
        eta: Some(1),
        estimate_unavailable: false,
        ..state()
    };
    let payload = wire::snapshot(&complete);
    assert!(payload.contains("'progressKind': <'finishing'>"), "{payload}");
    assert!(payload.contains("'fraction': <double 1.0>"), "{payload}");
    assert!(wire::snapshot(&state()).contains("'cancelArmed': <false>"));
    let armed = Snapshot {
        cancel_armed: true,
        ..state()
    };
    assert!(wire::snapshot(&armed).contains("'cancelArmed': <true>"));
}

#[test]
fn cancel_recording_arming_and_live_mode_commands_are_guarded_by_the_snapshot() {
    let now = Instant::now();
    let mut model = Endpoint::new("instance".into());
    let bus = FakeBus::default();
    model.update(state());
    open(&mut model, &bus, ":1.42", "token", 1, now).unwrap();
    assert!(model.read(":1.42", "token", 0, 0, now).is_some());
    // Cancel is unavailable while the HUD is idle.
    assert_eq!(
        model.command(":1.42", "token", 1, 0, Command::CancelRecording, now),
        Some(Receipt::Unavailable)
    );
    model.update(Snapshot {
        epoch: 1,
        capture: Capture::Recording,
        cancel_armed: true,
        mode: "Dictation".into(),
        ..state()
    });
    assert_eq!(
        model.command(":1.42", "token", 2, 1, Command::CancelRecording, now),
        Some(Receipt::Dispatch)
    );
    assert_eq!(
        model.command(":1.42", "token", 3, 1, Command::CancelRecordingDisarm, now),
        Some(Receipt::Dispatch)
    );
    // Non-Lecture modes stay switchable during capture; Lecture is rejected.
    assert_eq!(
        model.command(":1.42", "token", 4, 1, Command::Mode(2), now),
        Some(Receipt::Dispatch)
    );
    assert_eq!(
        model.command(":1.42", "token", 5, 1, Command::Mode(3), now),
        Some(Receipt::Unavailable)
    );
    model.update(Snapshot {
        epoch: 2,
        capture: Capture::Recording,
        mode: "Lecture".into(),
        ..state()
    });
    assert_eq!(
        model.command(":1.42", "token", 6, 2, Command::Mode(0), now),
        Some(Receipt::Unavailable)
    );
    assert_eq!(
        model.command(":1.42", "token", 7, 2, Command::CancelRecordingDisarm, now),
        Some(Receipt::Dispatch)
    );
}


#[test]
fn opening_capture_accepts_stop_and_preserves_the_real_service_status() {
    let now = Instant::now();
    let mut model = Endpoint::new("instance".into());
    let bus = FakeBus::default();
    model.update(state());
    open(&mut model, &bus, ":1.42", "token", 1, now).unwrap();
    assert!(model.read(":1.42", "token", 0, 0, now).is_some());
    for (index, (epoch, status)) in [
        (1, "Opening sources; awaiting first saved audio block"),
        (2, "Opening Lecture sources · no audio or captions retained"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(opening_status(status), status);
        model.update(Snapshot {
            epoch,
            capture: Capture::Starting,
            status: status.into(),
            ..state()
        });
        assert_eq!(model.state.status, status);
        assert!(wire::snapshot(&model.state).contains("'capture': <'starting'>"));
        assert!(wire::snapshot(&model.state).contains(status));
        let base = u64::from(index as u32) * 3 + 1;
        assert_eq!(
            model.command(":1.42", "token", base, epoch, Command::Record, now),
            Some(Receipt::Unavailable)
        );
        assert_eq!(
            model.command(":1.42", "token", base + 1, epoch, Command::Stop, now),
            Some(Receipt::Dispatch)
        );
        assert_eq!(
            model.command(
                ":1.42",
                "token",
                base + 2,
                epoch,
                Command::CancelRecording,
                now
            ),
            Some(Receipt::Dispatch)
        );
    }
    assert_eq!(opening_status("/private/route"), "Opening audio input…");
    assert_eq!(opening_status(""), "Opening audio input…");
}

#[test]
fn progress_style_defaults_to_barber_pole_and_serializes_simplified() {
    use crate::ProgressBarStyle;
    let mut snapshot = state();
    assert_eq!(snapshot.progress_style, ProgressBarStyle::BarberPole);
    assert!(
        wire::snapshot(&snapshot).contains("'progressStyle': <'barber_pole'>"),
        "{}",
        wire::snapshot(&snapshot)
    );
    snapshot.progress_style = ProgressBarStyle::Simplified;
    assert!(
        wire::snapshot(&snapshot).contains("'progressStyle': <'simplified'>"),
        "{}",
        wire::snapshot(&snapshot)
    );
    snapshot.progress_style = ProgressBarStyle::BarberPole;
    assert!(
        wire::snapshot(&snapshot).contains("'progressStyle': <'barber_pole'>"),
        "{}",
        wire::snapshot(&snapshot)
    );
}

#[test]
fn native_hud_sources_carry_simplified_style_without_stripes() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let sources = [
        "native/gnome-hud/utterlane-hud@utterlane.github.io/protocol.js",
        "native/gnome-hud/utterlane-hud@utterlane.github.io/hud.js",
        "native/kde-hud/wire.h",
        "native/kde-hud/HudView.qml",
        "native/wayland-hud/src/surface.rs",
        "crates/platform-actions/src/linux_portal/gio/gnome/wlroots_client.rs",
    ];
    for source in sources {
        let text = std::fs::read_to_string(root.join(source)).unwrap();
        assert!(
            text.contains("progressStyle")
                || text.contains("progress_style")
                || text.contains("progress.style"),
            "{source} must carry the progress style"
        );
        assert!(
            text.contains("simplified") || text.contains("Simplified"),
            "{source} must handle Simplified"
        );
    }
    let qml = std::fs::read_to_string(root.join("native/kde-hud/HudView.qml")).unwrap();
    assert!(qml.contains("progress.style === \"simplified\"") || qml.contains("progress.style === 'simplified'"));
    let gnome = std::fs::read_to_string(
        root.join("native/gnome-hud/utterlane-hud@utterlane.github.io/hud.js"),
    )
    .unwrap();
    assert!(gnome.contains("progressStyle") && gnome.contains("!simplified"));
    let wlroots = std::fs::read_to_string(root.join("native/wayland-hud/src/surface.rs")).unwrap();
    assert!(wlroots.contains("ProgressBarStyle::Simplified"));
    let linux_app = std::fs::read_to_string(root.join("crates/iced-app/src/app/gnome_hud.rs")).unwrap();
    assert!(
        linux_app.contains("progress_bar_style()")
            && linux_app.contains("ProgressBarStyle::BarberPole"),
        "the Linux publisher must send the saved style and skip Simplified stripe frames"
    );
    let mac_app = std::fs::read_to_string(root.join("crates/iced-app/src/app/mac_hud.rs")).unwrap();
    let mac_renderer =
        std::fs::read_to_string(root.join("crates/platform-actions/src/mac/panel/progress.rs")).unwrap();
    assert!(mac_app.contains("progress_bar_style()"));
    assert!(
        mac_renderer.contains("ProgressBarStyle::Simplified")
            && mac_renderer.contains("ProgressBarStyle::BarberPole")
            && mac_renderer.contains("style: display"),
        "the AppKit renderer must paint Simplified solid without stripes or stripe animation"
    );
}
