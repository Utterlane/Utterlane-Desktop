use super::normalization::{self, Normalization};
use local_asr::{Cancellation, TimedWord};
use std::io;
use utterlane_audio_input::InputFormat;

/// Prepare the optional speech stages ahead of the same decoder, without changing source windows.
pub(super) struct Preprocessing {
    format: InputFormat,
    normalization: Option<Normalization>,
}

pub(super) struct PreparedAudio<'a> {
    pub(super) pcm: &'a [i16],
    pub(super) format: InputFormat,
    source_clock: Option<SourceClock>,
}

struct SourceClock {
    rate: u32,
    first: u64,
    output_first: u64,
    len: u32,
}

impl Preprocessing {
    pub(super) fn new(format: InputFormat, normalize: bool) -> Self {
        Self {
            format,
            normalization: normalize.then(|| Normalization::new(format)).flatten(),
        }
    }

    pub(super) fn prepare<'a>(
        &'a mut self,
        first: u64,
        pcm: &'a [i16],
        eof: bool,
        cancellation: &Cancellation,
    ) -> io::Result<PreparedAudio<'a>> {
        let Some(normalization) = &mut self.normalization else {
            return Ok(PreparedAudio {
                pcm,
                format: self.format,
                source_clock: None,
            });
        };
        let channels = usize::from(self.format.channels);
        let frames = pcm.len() / channels;
        let processed = normalization
            .input_end()
            .checked_sub(first)
            .filter(|&processed| processed <= frames as u64)
            .ok_or_else(|| {
                io::Error::other("Live preprocessing was given noncontiguous source windows.")
            })?;

        // Stateful stages consume only fresh input. Their overlap stays buffered on the processed clock.
        normalization.retain_from(first);
        for block in pcm[processed as usize * channels..].chunks(320 * channels) {
            cancellation.check()?;
            for frame in block.chunks_exact(channels) {
                normalization.accept(frame);
            }
        }
        if eof {
            normalization.finish();
        }
        let window = normalization.window();
        Ok(PreparedAudio {
            pcm: window.pcm,
            format: normalization::FORMAT,
            source_clock: Some(SourceClock {
                rate: self.format.sample_rate,
                first,
                output_first: window.first,
                len: frames as u32,
            }),
        })
    }
}

impl PreparedAudio<'_> {
    pub(super) fn restore_clock(&self, words: &mut [TimedWord]) {
        let Some(clock) = &self.source_clock else {
            return;
        };
        let frame = |value| {
            let output = u128::from(clock.output_first) + u128::from(value);
            let actual =
                (output * u128::from(clock.rate) / u128::from(self.format.sample_rate)) as u64;
            actual.saturating_sub(clock.first).min(u64::from(clock.len)) as u32
        };
        for word in words {
            word.start_frame = frame(word.start_frame).min(clock.len.saturating_sub(1));
            word.end_frame = word.end_frame.map(frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_clock_survives_a_context_start_between_output_samples() {
        let audio = PreparedAudio {
            pcm: &[0; 100],
            format: normalization::FORMAT,
            source_clock: Some(SourceClock {
                rate: 44_100,
                first: 4411,
                output_first: 1601,
                len: 200,
            }),
        };
        let mut words = [TimedWord {
            start_frame: 0,
            end_frame: Some(12),
            text: "word".into(),
        }];
        audio.restore_clock(&mut words);
        assert_eq!(words[0].start_frame, 1);
        assert_eq!(words[0].end_frame, Some(34));
    }

    #[test]
    fn overlapping_requests_reuse_samples_and_keep_the_final_fractional_frame() {
        let format = InputFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let pcm: Vec<i16> = (0..336_001)
            .flat_map(|frame| {
                let value = 1000 + (frame % 109) as i16;
                [value, value + 100]
            })
            .collect();
        let cancellation = Cancellation::default();
        let mut original = Preprocessing::new(format, false);
        let mut normalized = Preprocessing::new(format, true);
        let mut requests = Vec::new();
        for (first, end, eof) in [(0, 288_000, false), (192_000, 336_001, true)] {
            let source = &pcm[2 * first..2 * end];
            let off = original
                .prepare(first as u64, source, eof, &cancellation)
                .unwrap();
            let on = normalized
                .prepare(first as u64, source, eof, &cancellation)
                .unwrap();
            assert_eq!(off.format, format);
            assert_eq!(off.pcm.as_ptr(), source.as_ptr());
            assert_eq!(on.format, normalization::FORMAT);
            requests.push(on.pcm.to_vec());
        }
        assert!(requests[0].len() < 96_000);
        assert_eq!(
            requests[1].len(),
            48_001,
            "EOF keeps the fractional end frame"
        );
        assert_eq!(
            &requests[0][64_000..],
            &requests[1][..requests[0].len() - 64_000]
        );
    }

    #[test]
    fn enabled_but_unsupported_or_nonshrinking_input_keeps_the_original_route() {
        for (sample_rate, channels) in [(7_999, 4), (8_000, 1), (16_000, 1)] {
            let format = InputFormat {
                sample_rate,
                channels,
            };
            let mut preprocessing = Preprocessing::new(format, true);
            let pcm = vec![2026; usize::from(channels) * 32];
            let prepared = preprocessing
                .prepare(0, &pcm, true, &Cancellation::default())
                .unwrap();
            assert_eq!(prepared.format, format);
            assert_eq!(prepared.pcm.as_ptr(), pcm.as_ptr());
        }
    }

    #[test]
    fn two_eof_windows_share_the_same_fractional_44100_hz_overlap() {
        use super::super::owned_windows::OwnedWindows;

        let format = InputFormat {
            sample_rate: 44_100,
            channels: 2,
        };
        let mut pcm = vec![2048; 2 * 105_841];
        pcm.resize(2 * 141_123, 0);
        let mut windows = OwnedWindows::new(format).unwrap();
        let mut preprocessing = Preprocessing::new(format, true);
        let cancellation = Cancellation::default();
        windows
            .accept(&pcm, &mut |_, _, _| {
                panic!("the quiet cut still needs lookahead")
            })
            .unwrap();
        let mut requests = Vec::new();
        windows
            .finish(&mut |first, owned, input| {
                let prepared = preprocessing.prepare(first, input, true, &cancellation)?;
                requests.push((first, owned, prepared.pcm.to_vec()));
                Ok(())
            })
            .unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].1, 0..132_301);
        assert_eq!(requests[1].0, 88_201);
        assert_eq!(requests[1].1, 132_301..141_123);
        assert_eq!(requests[1].2, requests[0].2[32_001..]);
    }
}
