//! Decode only at demonstrated quiet joins. If a continuous passage cannot fit in a bounded window, preserve the original full pass.
use super::QUIET_PEAK;
use capture_store::{PcmFormat, Record, Recovered};
use std::io;

const MAX_SAMPLES: usize = 1_048_576;
const MAX_BOUNDARIES: usize = 4096;
const MIN_STREAM_SECONDS: u64 = 32;

struct Plan {
    channels: usize,
    minimum: u64,
    maximum: u64,
    required_quiet: u64,
    start: u64,
    frames: u64,
    quiet: u64,
    last_quiet: Option<u64>,
    ends: Vec<u64>,
}

impl Plan {
    fn new(format: PcmFormat) -> Option<Self> {
        let rate = u64::from(format.sample_rate);
        let channels = usize::from(format.channels);
        let maximum = (rate * 18).min(MAX_SAMPLES.checked_div(channels)? as u64);
        if maximum < rate * 4 || rate == 0 { return None; }
        Some(Self { channels, minimum: rate * 4, maximum, required_quiet: (rate * 55).div_ceil(100),
            start: 0, frames: 0, quiet: 0, last_quiet: None, ends: Vec::new() })
    }

    fn accept(&mut self, pcm: &[u8]) -> bool {
        for frame in pcm.chunks_exact(self.channels * 2) {
            self.frames += 1;
            let quiet = frame.chunks_exact(2)
                .all(|pair| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs() <= QUIET_PEAK);
            self.quiet = if quiet { self.quiet + 1 } else { 0 };
            if self.frames - self.start > self.maximum {
                let Some(end) = self.last_quiet.take() else { return false };
                if self.ends.len() == MAX_BOUNDARIES { return false; }
                self.ends.push(end);
                self.start = end;
            }
            if self.frames - self.start >= self.minimum && self.quiet >= self.required_quiet {
                self.last_quiet = Some(self.frames);
            }
        }
        true
    }

    fn finish(mut self) -> Option<Vec<u64>> {
        if self.ends.last() != Some(&self.frames) {
            self.ends.push(self.frames);
        }
        (self.ends.len() > 1).then_some(self.ends)
    }
}

/// Read no more than one bounded PCM window at a time. A preliminary scan detects hard joins before any inference is spent or approximate text is shown.
pub(crate) fn decode(
    take: &mut Recovered,
    mut check: impl FnMut() -> io::Result<()>,
    mut window: impl FnMut(&[i16], u64) -> io::Result<()>,
) -> io::Result<bool> {
    let summary = take.summary();
    let Some(mut plan) = Plan::new(summary.format) else { return Ok(false); };
    // A native call has a substantial fixed cost. Prefer the quicker whole pass for short takes even if they contain safe joins.
    if summary.frames < u64::from(summary.format.sample_rate) * MIN_STREAM_SECONDS {
        return Ok(false);
    }
    let mut suitable = true;
    let scanned = take.visit(|record| {
        check()?;
        if let Record::Pcm(bytes) = record && !plan.accept(bytes) {
            suitable = false;
            return Err(io::Error::other("Continuous audio needs the full-source decoder."));
        }
        Ok(())
    });
    if !suitable { return Ok(false); }
    scanned?;
    let channels = plan.channels;
    let Some(boundaries) = plan.finish() else { return Ok(false); };
    let mut ends = boundaries.into_iter();
    let mut limit = ends.next().unwrap();
    let mut position = 0;
    let mut pcm = Vec::new();
    take.visit(|record| {
        check()?;
        if let Record::Pcm(mut bytes) = record {
            while !bytes.is_empty() {
                let frames = (limit - position).min((bytes.len() / (channels * 2)) as u64);
                let count = frames as usize * channels * 2;
                let (prefix, rest) = bytes.split_at(count);
                pcm.extend(prefix.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])));
                bytes = rest;
                position += (count / (channels * 2)) as u64;
                if position == limit {
                    window(&pcm, position)?;
                    pcm.clear();
                    limit = ends.next().unwrap_or(u64::MAX);
                }
            }
        }
        Ok(())
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use capture_store::Store;

    #[test]
    fn windows_cover_every_frame_and_report_each_completion_before_the_next_window() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let format = PcmFormat { sample_rate: 10, channels: 1 };
        let mut phrase = vec![900; 84];
        phrase.extend([0; 6]);
        let audio = phrase.repeat(4);
        let mut recorder = store.start("paused", format).unwrap();
        for block in audio.chunks(7) { recorder.append_pcm(block).unwrap(); }
        recorder.finish().unwrap();
        let mut take = store.recover("paused").unwrap();
        let mut decoded = Vec::new();
        assert!(decode(&mut take, || Ok(()), |pcm, end| {
            assert!(matches!((pcm[0], end), (900, 180) | (900, 360)));
            decoded.extend_from_slice(pcm);
            Ok(())
        }).unwrap());
        assert_eq!(decoded, audio);

        let mut recorder = store.start("continuous", format).unwrap();
        recorder.append_pcm(&[900; 360]).unwrap();
        recorder.finish().unwrap();
        assert!(!decode(&mut store.recover("continuous").unwrap(), || Ok(()), |_, _| {
            panic!("must not split continuous speech")
        }).unwrap());
    }
}
