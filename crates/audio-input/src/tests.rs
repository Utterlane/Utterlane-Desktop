use super::*;
use std::sync::mpsc;
use std::time::Duration;

const STEREO: InputFormat = InputFormat {
    sample_rate: 44_100,
    channels: 2,
};

#[test]
fn group_stop_signals_both_actual_input_workers_before_waiting_for_a_stalled_drain() {
    let (hold, held) = mpsc::channel();
    let (entered, writing) = mpsc::channel();
    let (finished, completion) = mpsc::channel();
    let ends = finished.clone();
    let first = launch_timed(
        |mut producer| {
            producer
                .state
                .endpoint_name
                .set("Synthetic primary".into())
                .unwrap();
            producer.push(STEREO, &[12i16, -12]);
            Ok(producer)
        },
        move |format, data, at, name| {
            assert_eq!(name, Some("Synthetic primary"));
            assert!(at <= Instant::now());
            assert_eq!((format, data), (STEREO, &[12i16, -12][..]));
            entered.send(()).unwrap();
            held.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        },
        move |frames, error| ends.send((1, frames, error.cloned())).unwrap(),
    )
    .unwrap();
    let second = launch_timed(
        |mut producer| {
            producer.push(STEREO, &[45i16, -45, 8, 9]);
            Ok(producer)
        },
        |_, _, _, _| Ok(()),
        move |frames, error| finished.send((2, frames, error.cloned())).unwrap(),
    )
    .unwrap();
    writing.recv_timeout(Duration::from_secs(5)).unwrap();
    first.request_stop();
    second.request_stop();
    // A queued consumer still owns the first block. Native release must be observable without waiting for its drain.
    first.wait_for_device_release().unwrap();
    second.wait_for_device_release().unwrap();
    assert_eq!(
        completion.recv_timeout(Duration::from_secs(5)).unwrap(),
        (2, 2, None)
    );
    hold.send(()).unwrap();
    assert_eq!(first.stop(), Ok(1));
    assert_eq!(second.stop(), Ok(2));
    assert_eq!(
        completion.recv_timeout(Duration::from_secs(5)).unwrap(),
        (1, 1, None)
    );
}

#[test]
fn hud_measures_accepted_pcm_in_fixed_time_windows_across_callbacks_and_channels() {
    // Four stereo frames per 25 ms. Opposite signs must not cancel, and callback boundaries are not meter boundaries.
    let format = InputFormat {
        sample_rate: 160,
        channels: 2,
    };
    let (entered, waiting) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let session = launch(
        move |mut input| {
            input.push(format, &[0i16; 8]);
            input.push(format, &[16_384i16, -16_384]);
            input.push(format, &[16_384i16, -16_384].repeat(3));
            input.push(format, &[i16::MIN; 8]);
            input.push(format, &[5i16; 8]);
            Ok(input)
        },
        move |_, samples| {
            if samples[0] == 5 {
                entered.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(3)).unwrap();
            }
            Ok(())
        },
    )
    .unwrap();
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();
    // Silence, half scale (-6.02 dBFS) and full scale, on the -60..0 dBFS display scale.
    assert_eq!(session.levels(), [0, 90, 100]);
    release.send(()).unwrap();
    assert_eq!(session.stop(), Ok(16));
}

#[test]
fn old_audio_is_not_reported_as_a_current_signal() {
    use std::time::Instant;
    let then = Instant::now();
    let format = InputFormat {
        sample_rate: 40,
        channels: 1,
    };
    let mut meter = meter::Meter::default();
    meter.observe(format, &[1000; 65], then);
    meter.observe(format, &[i16::MIN], then);
    let (before_gap, levels) = meter.history.snapshot(then);
    assert_eq!(before_gap, 66);
    assert_eq!(levels.len(), 64);
    assert_eq!(levels[63], 100);
    assert!(
        meter
            .history
            .snapshot(then + Duration::from_secs(2))
            .1
            .is_empty()
    );
    // After a gap, old loud history must not mask new low input. A single full-scale impulse in four samples is half-scale RMS, not a full-scale sustained signal.
    let later = then + Duration::from_secs(3);
    let next_format = InputFormat {
        sample_rate: 160,
        channels: 1,
    };
    meter.observe(next_format, &[i16::MIN, 0, 0, 0], later);
    let (after_gap, levels) = meter.history.snapshot(later);
    assert_eq!(levels, [90]);
    assert!(after_gap > before_gap + 64);
}

#[test]
fn monitor_discovery_and_selection_never_treat_a_generic_microphone_as_system_playback() {
    for name in [
        "alsa_output.pci-0000_00_1f.3.analog-stereo.monitor",
        "Monitor of Built-in Audio",
        "monitor",
    ] {
        assert!(native::monitor_name(name));
    }
    for name in [
        "default",
        "pulse",
        "USB monitor microphone",
        "Monitoring headset",
    ] {
        assert!(!native::monitor_name(name));
    }
}

#[test]
fn stalled_meter_reader_does_not_block_audio_acknowledgment() {
    let (continue_capture, continue_rx) = mpsc::channel();
    let (written, write_rx) = mpsc::channel();
    let session = launch(
        move |mut input| {
            let source = std::thread::spawn(move || {
                continue_rx.recv().unwrap();
                let format = InputFormat {
                    sample_rate: 160,
                    channels: 1,
                };
                input.push(format, &[i16::MIN; 4]);
                input.push(format, &[0; 4]);
                input
            });
            Ok(source)
        },
        move |_, samples| written.send(samples[0]).map_err(|e| e.to_string()),
    )
    .unwrap();
    let reader = session.state.levels.lock().unwrap();
    continue_capture.send(()).unwrap();
    assert_eq!(
        write_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
        i16::MIN
    );
    assert_eq!(write_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
    drop(reader);
    assert_eq!(session.stop(), Ok(8));
}

#[test]
fn stop_drains_converted_frames_with_the_stream_format() {
    let (tx, rx) = mpsc::channel();
    let session = launch(
        |mut input| {
            input.push(STEREO, &[0u16, 65_535, 32_768, 16_384]);
            input.push(STEREO, &[0.5f32, -0.5, 2.0, -2.0]);
            Ok(input)
        },
        move |format, data| tx.send((format, data.to_vec())).map_err(|e| e.to_string()),
    )
    .unwrap();
    assert_eq!(session.stop().unwrap(), 4);
    assert_eq!(
        rx.into_iter().collect::<Vec<_>>(),
        [
            (STEREO, vec![-32_768, 32_767, 0, -16_384]),
            (STEREO, vec![16_384, -16_384, 32_767, -32_768]),
        ]
    );
}

#[test]
fn pending_write_is_not_ready_and_failed_write_is_not_acknowledged() {
    let (entered, writing) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let session = launch(
        |mut input| {
            input.push(STEREO, &[1i16, 2]);
            Ok(input)
        },
        move |_, _| {
            entered.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(3)).unwrap();
            Err("disk full".into())
        },
    )
    .unwrap();
    writing.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(session.status(), InputStatus::Starting);
    assert_eq!(session.accepted_frames(), 0);
    release.send(()).unwrap();
    assert_eq!(
        session.stop(),
        Err(InputError::Consumer("disk full".into()))
    );
}

#[test]
fn overflow_is_terminal_and_queued_prefix_is_still_delivered() {
    let (release, blocked) = mpsc::channel();
    let (out, received) = mpsc::channel();
    let mut first = true;
    let session = launch(
        |mut input| {
            for n in 0..(BLOCK_COUNT + 2) {
                input.push(STEREO, &[n as i16, -(n as i16)]);
            }
            Ok(input)
        },
        move |_, pcm| {
            if first {
                first = false;
                blocked.recv_timeout(Duration::from_secs(3)).unwrap();
            }
            out.send(pcm.to_vec()).unwrap();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(session.status(), InputStatus::Failed(InputError::Overrun));
    release.send(()).unwrap();
    assert_eq!(session.stop(), Err(InputError::Overrun));
    let prefix: Vec<_> = received.into_iter().collect();
    assert_eq!(prefix.len(), BLOCK_COUNT);
    for (n, frame) in prefix.iter().enumerate() {
        assert_eq!(frame, &[n as i16, -(n as i16)]);
    }
}

#[test]
fn stalled_writer_measures_the_unacknowledged_pcm_tail() {
    // A real device may have additional unseen samples. This measures only the PCM supplied to our callback and accepted into its queue, with storage deliberately stalled.
    let (release, wait) = mpsc::channel();
    let (sent, received) = mpsc::channel();
    let (report, drained) = mpsc::channel();
    let format = InputFormat {
        sample_rate: 48_000,
        channels: 2,
    };
    let mut blocked = Some(wait);
    let session = launch(
        move |mut input| {
            let block = [1_i16; BLOCK_SAMPLES];
            let mut pending_frames: u64 = 0;
            for _ in 0..=BLOCK_COUNT {
                input.push(format, &block);
                if input.state.error().is_some() {
                    break;
                }
                pending_frames += (block.len() / usize::from(format.channels)) as u64;
            }
            sent.send(pending_frames).unwrap();
            Ok(input)
        },
        move |format, pcm| {
            if let Some(wait) = blocked.take() {
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            report
                .send(pcm.len() / usize::from(format.channels))
                .unwrap();
            Ok(())
        },
    )
    .unwrap();
    let pending = received.recv().unwrap();
    assert_eq!(session.accepted_frames(), 0);
    assert_eq!(session.status(), InputStatus::Failed(InputError::Overrun));
    release.send(()).unwrap();
    assert_eq!(session.stop(), Err(InputError::Overrun));
    assert_eq!(
        pending,
        drained.into_iter().map(|frames| frames as u64).sum::<u64>()
    );
    assert!(pending > 0 && pending * 4 <= 512 * 1024);
    println!(
        "Stalled storage: {pending} unacknowledged frames, {:.3} s at 48 kHz stereo; device buffers excluded.",
        pending as f64 / 48_000.0
    );
}

#[test]
fn incomplete_native_frame_preserves_all_complete_frames_and_fails() {
    let (out, received) = mpsc::channel();
    let session = launch(
        |mut input| {
            input.push(STEREO, &[10i16, -10, 20, -20, 30]);
            input.push(STEREO, &[90i16, -90]);
            Ok(input)
        },
        move |_, samples| {
            out.send(samples.to_vec()).unwrap();
            Ok(())
        },
    )
    .unwrap();
    assert!(matches!(session.stop(), Err(InputError::Input(_))));
    assert_eq!(
        received.into_iter().collect::<Vec<_>>(),
        [vec![10, -10, 20, -20]]
    );
}

#[test]
fn unexpected_end_of_native_delivery_cannot_finalize_as_success() {
    let session = launch(
        |mut input| {
            input.push(STEREO, &[1i16, 2]);
            drop(input); // Driver relinquished both the callback and its producer before a stop request.
            Ok(())
        },
        |_, _| Ok(()),
    )
    .unwrap();
    assert!(matches!(session.stop(), Err(InputError::Input(_))));
}

#[test]
fn stream_setup_error_and_zero_frames_are_distinct() {
    let setup = launch::<(), _, _>(
        |_| Err(InputError::Input("permission denied".into())),
        |_, _| panic!("consumer must not run without input"),
    );
    assert_eq!(
        setup.err(),
        Some(InputError::Input("permission denied".into()))
    );
    let session = launch(
        |mut input| {
            input.push::<i16>(STEREO, &[]);
            Ok(input)
        },
        |_, _| panic!("consumer must not receive empty callbacks"),
    )
    .unwrap();
    assert_eq!(session.status(), InputStatus::Starting);
    assert_eq!(session.stop(), Err(InputError::NoFrames));
}

#[test]
fn ordinary_native_delivery_is_ready_after_seventy_five_seconds_of_input() {
    let format = InputFormat { sample_rate: 16_000, channels: 1 };
    let (observed, ack) = mpsc::sync_channel(0);
    let session = launch(
        move |mut input| {
            let epoch = Instant::now();
            let mut pcm = [0i16; 4000];
            for block in 0..300 {
                pcm.fill(block);
                input.push_at(format, &pcm, epoch + Duration::from_millis(block as u64 * 250));
                assert_eq!(ack.recv_timeout(Duration::from_secs(3)).unwrap(), block);
            }
            Ok(input)
        },
        move |actual, pcm| {
            assert_eq!(actual, format);
            assert_eq!(pcm.len(), 4000);
            observed.send(pcm[0]).unwrap();
            Ok(())
        },
    ).unwrap();
    assert_eq!(session.status(), InputStatus::Ready);
    assert_eq!(session.stop().unwrap(), 1_200_000);
}

#[test]
fn ready_counts_only_accepted_frames_and_does_not_hide_a_later_storage_failure() {
    let (entered, writing) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let session = launch(
        |mut input| {
            input.push(STEREO, &[1i16, -1, 2, -2]);
            input.push(STEREO, &[3i16, -3]);
            input.push(STEREO, &[4i16, -4]);
            Ok(input)
        },
        move |_, samples| match samples {
            [1, -1, 2, -2] => Ok(()),
            [3, -3] => {
                entered.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(3)).unwrap();
                Err("storage disconnected".into())
            }
            _ => panic!("writes after storage failure are forbidden"),
        },
    )
    .unwrap();
    writing.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(session.status(), InputStatus::Ready);
    assert_eq!(session.accepted_frames(), 2);
    release.send(()).unwrap();
    assert_eq!(
        session.stop(),
        Err(InputError::Consumer("storage disconnected".into()))
    );
}

#[test]
fn large_multichannel_callback_is_split_only_between_frames() {
    let (out, received) = mpsc::channel();
    let format = InputFormat {
        sample_rate: 96_000,
        channels: 3,
    };
    let input_samples: Vec<i16> = (0..9000).map(|sample| sample - 4500).collect();
    let expected = input_samples.clone();
    let session = launch(
        move |mut input| {
            input.push(format, &input_samples);
            Ok(input)
        },
        move |actual, samples| {
            assert_eq!(actual, format);
            assert_eq!(samples.len() % 3, 0);
            out.send(samples.to_vec()).unwrap();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(session.stop(), Ok(3000));
    assert_eq!(received.into_iter().flatten().collect::<Vec<_>>(), expected);
}

#[test]
fn integer_and_float_native_depths_have_the_same_center_and_full_scale() {
    let (out, received) = mpsc::channel();
    let format = InputFormat {
        sample_rate: 16_000,
        channels: 1,
    };
    let session = launch(
        move |mut input| {
            input.push(format, &[i8::MIN, 0, i8::MAX]);
            input.push(format, &[0u8, 128, u8::MAX]);
            input.push(
                format,
                &[-8_388_608, 0, 8_388_607].map(|n| cpal::I24::new(n).unwrap()),
            );
            input.push(format, &[i32::MIN, 0, i32::MAX]);
            input.push(format, &[0u32, 1 << 31, u32::MAX]);
            input.push(format, &[i64::MIN, 0, i64::MAX]);
            input.push(format, &[0u64, 1 << 63, u64::MAX]);
            input.push(format, &[-1.0f64, 0.0, 1.0]);
            Ok(input)
        },
        move |actual, samples| {
            assert_eq!(actual, format);
            out.send(samples.to_vec()).unwrap();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(session.stop(), Ok(24));
    let mut depths = received.into_iter();
    for _ in 0..2 {
        assert_eq!(depths.next(), Some(vec![-32_768, 0, 32_512]));
    }
    assert_eq!(
        depths.collect::<Vec<_>>(),
        vec![vec![-32_768, 0, 32_767]; 6]
    );
}

#[test]
fn named_selection_never_substitutes_an_unrequested_microphone() {
    let devices = |names: &[&str]| {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| Ok((name.to_string(), i)))
            .collect::<Vec<_>>()
            .into_iter()
    };
    assert_eq!(
        native::unique_named("USB", devices(&["Headset", "USB", "Monitor"])),
        Ok(1)
    );
    assert!(native::unique_named("USB", devices(&["Headset", "usb"])).is_err());
    assert!(native::unique_named("USB", devices(&["USB", "USB"])).is_err());
}

#[test]
fn one_unreadable_device_does_not_block_another_microphone() {
    let devices = [
        Err(InputError::Input("endpoint unplugged".into())),
        Ok(("Desk microphone".into(), 42)),
    ];
    assert_eq!(
        native::unique_named("Desk microphone", devices.into_iter()),
        Ok(42)
    );
    let unavailable = Err::<(String, i32), _>(InputError::Input("access denied".into()));
    assert_eq!(
        native::unique_named("Desk microphone", [unavailable].into_iter()),
        Err(InputError::Input("access denied".into()))
    );
}

#[test]
fn stop_releases_source_before_waiting_for_storage_and_includes_final_callback() {
    struct Source {
        input: Producer,
        closed: mpsc::Sender<()>,
    }
    impl Drop for Source {
        fn drop(&mut self) {
            // A final in-flight callback completes while the backend is shutting down.
            self.input.push(STEREO, &[2i16, -2]);
            self.closed.send(()).unwrap();
        }
    }
    let (closed, closed_rx) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let (written, writes) = mpsc::channel();
    let session = launch(
        move |mut input| {
            input.push(STEREO, &[1i16, -1]);
            Ok(Source { input, closed })
        },
        move |_, samples| {
            if samples[0] == 1 {
                blocked.recv_timeout(Duration::from_secs(3)).unwrap();
            }
            written.send(samples.to_vec()).unwrap();
            Ok(())
        },
    )
    .unwrap();
    let drain = std::thread::spawn(move || session.stop());
    closed_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    release.send(()).unwrap();
    assert_eq!(drain.join().unwrap(), Ok(2));
    assert_eq!(
        writes.into_iter().collect::<Vec<_>>(),
        [vec![1, -1], vec![2, -2]]
    );
}

#[test]
fn native_teardown_panic_does_not_detach_the_writer_or_mask_its_error() {
    struct BrokenSource(Producer);
    impl Drop for BrokenSource {
        fn drop(&mut self) {
            self.0.push(STEREO, &[1i16, 2]);
            panic!("simulated backend failure during shutdown");
        }
    }
    let session = launch(
        |input| Ok(BrokenSource(input)),
        |_, _| Err("storage failed".into()),
    )
    .unwrap();
    assert_eq!(
        session.stop(),
        Err(InputError::Consumer("storage failed".into()))
    );
}
