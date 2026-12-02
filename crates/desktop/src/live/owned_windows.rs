use super::InputFormat;
use std::{io, ops::Range};

pub(super) struct OwnedWindows {
    format: InputFormat,
    pcm: Vec<i16>,
    first: u64,
    owned_start: u64,
    due: Option<u64>,
    quiet: u64,
    max_owned: u64,
}

impl OwnedWindows {
    pub(super) fn new(format: InputFormat) -> Option<Self> {
        let rate = u64::from(format.sample_rate);
        let max_frames = 1_048_576_u64.checked_div(u64::from(format.channels))?;
        let max_owned = (10 * rate).min(max_frames.saturating_sub(2 * rate));
        (rate > 0 && max_owned >= 3 * rate).then(|| Self {
            format,
            pcm: Vec::new(),
            first: 0,
            owned_start: 0,
            due: None,
            quiet: 0,
            max_owned,
        })
    }

    pub(super) fn accept(
        &mut self,
        pcm: &[i16],
        emit: &mut impl FnMut(u64, Range<u64>, &[i16]) -> io::Result<()>,
    ) -> io::Result<()> {
        let channels = usize::from(self.format.channels);
        if !pcm.len().is_multiple_of(channels) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "partial PCM frame",
            ));
        }
        let rate = u64::from(self.format.sample_rate);
        for frame in pcm.chunks_exact(channels) {
            self.pcm.extend_from_slice(frame);
            let end = self.end();
            if self.due.is_none() {
                self.observe(frame.iter().all(|sample| sample.unsigned_abs() < 200));
                let owned = end - self.owned_start;
                if owned >= self.max_owned
                    || (owned >= 3 * rate && self.quiet >= (rate * 3).div_ceil(5))
                {
                    self.due = Some(end);
                }
            }
            if let Some(boundary) = self.due.filter(|cut| end >= cut + rate) {
                self.emit(boundary, emit)?;
            }
        }
        Ok(())
    }

    pub(super) fn finish(
        &mut self,
        emit: &mut impl FnMut(u64, Range<u64>, &[i16]) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(boundary) = self.due {
            self.emit(boundary, emit)?;
        }
        let end = self.end();
        if self.owned_start < end {
            self.emit(end, emit)?;
        }
        Ok(())
    }

    pub(super) fn initial_draft(&self) -> Option<(u64, &[i16])> {
        let frames = 4 * u64::from(self.format.sample_rate);
        (self.owned_start == 0 && self.due.is_none() && self.end() >= frames)
            .then(|| (frames, &self.pcm[..frames as usize * usize::from(self.format.channels)]))
    }

    fn end(&self) -> u64 {
        self.first + (self.pcm.len() / usize::from(self.format.channels)) as u64
    }

    fn observe(&mut self, quiet: bool) {
        self.quiet = if quiet { self.quiet + 1 } else { 0 };
    }

    fn emit(
        &mut self,
        end: u64,
        emit: &mut impl FnMut(u64, Range<u64>, &[i16]) -> io::Result<()>,
    ) -> io::Result<()> {
        emit(self.first, self.owned_start..end, &self.pcm)?;
        let channels = usize::from(self.format.channels);
        let keep = self
            .first
            .max(end.saturating_sub(u64::from(self.format.sample_rate)));
        let drop = (keep - self.first) as usize * channels;
        self.pcm.copy_within(drop.., 0);
        self.pcm.truncate(self.pcm.len() - drop);
        self.owned_start = end;
        self.first = keep;
        self.due = None;
        // The retained context after the cut is at most one second, below the minimum owned window.
        let owned = (end - self.first) as usize * channels;
        self.quiet = self.pcm[owned..]
            .rchunks_exact(channels)
            .take_while(|frame| frame.iter().all(|sample| sample.unsigned_abs() < 200))
            .count() as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_cuts_keep_context_but_only_own_each_frame_once() {
        let format = InputFormat {
            sample_rate: 10,
            channels: 2,
        };
        let mut windows = OwnedWindows::new(format).unwrap();
        let pcm: Vec<_> = (0..215).flat_map(|i| [1000 + i, -1000 - i]).collect();
        let mut seen = Vec::new();
        let mut consume = |start, owned, input: &[i16]| {
            seen.push((start, owned, input.to_vec()));
            Ok(())
        };
        for block in pcm.chunks(14) {
            windows.accept(block, &mut consume).unwrap();
        }
        windows.finish(&mut consume).unwrap();
        assert_eq!(
            seen,
            vec![
                (0, 0..100, pcm[..220].to_vec()),
                (90, 100..200, pcm[180..420].to_vec()),
                (190, 200..215, pcm[380..].to_vec()),
            ]
        );
    }

    #[test]
    fn a_quiet_cut_waits_for_lookahead_and_finishes_a_short_tail() {
        let mut windows = OwnedWindows::new(InputFormat {
            sample_rate: 10,
            channels: 1,
        })
        .unwrap();
        let mut seen = Vec::new();
        let mut consume = |start, owned, input: &[i16]| {
            seen.push((start, owned, input.len()));
            Ok(())
        };
        windows.accept(&[1000; 24], &mut consume).unwrap();
        windows.accept(&[0; 6], &mut consume).unwrap();
        windows.accept(&[1000; 3], &mut consume).unwrap();
        windows.finish(&mut consume).unwrap();
        assert_eq!(seen, [(0, 0..30, 33), (20, 30..33, 13)]);
    }
}
