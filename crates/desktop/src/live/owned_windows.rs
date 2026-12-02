use super::InputFormat;
use std::{io, ops::Range};

pub(super) struct OwnedWindows {
    format: InputFormat,
    pcm: Vec<i16>,
    first: u64,
    owned_start: u64,
    due: Option<Cut>,
    quiet: u64,
    max_owned: u64,
}

#[derive(Clone, Copy)]
struct Cut {
    end: u64,
    early_only: bool,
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
                let regular_cut = owned >= self.max_owned
                    || (owned >= 3 * rate && self.quiet >= (rate * 3).div_ceil(5));
                let early_cut = self.owned_start == 0 && owned >= 5 * rate;
                if regular_cut || early_cut {
                    self.due = Some(Cut { end, early_only: !regular_cut });
                }
            }
            if let Some(cut) = self.due.filter(|cut| end >= cut.end + rate) {
                self.emit(cut.end, emit)?;
            }
        }
        Ok(())
    }

    pub(super) fn finish(
        &mut self,
        emit: &mut impl FnMut(u64, Range<u64>, &[i16]) -> io::Result<()>,
    ) -> io::Result<()> {
        // A cut scheduled only to show text sooner cannot help after EOF. Keep the original quiet and size cuts.
        if let Some(cut) = self.due.filter(|cut| !cut.early_only) {
            self.emit(cut.end, emit)?;
        }
        let end = self.end();
        if self.owned_start < end {
            self.emit(end, emit)?;
        }
        Ok(())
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
    fn eof_before_first_lookahead_decodes_the_whole_take_once() {
        let format = InputFormat { sample_rate: 16_000, channels: 1 };
        let mut windows = OwnedWindows::new(format).unwrap();
        let mut pcm = vec![1000; 88_000];
        pcm[87_999] = 1234;
        windows.accept(&pcm, &mut |_, _, _| panic!("the first cut still needs lookahead")).unwrap();
        let mut calls = Vec::new();
        windows.finish(&mut |start, owned, input| {
            calls.push((start, owned, input == pcm));
            Ok(())
        }).unwrap();
        assert_eq!(calls, [(0, 0..88_000, true)]);
    }

    #[test]
    fn early_authoritative_window_has_context_without_repeating_an_owned_interval() {
        let mut windows = OwnedWindows::new(InputFormat { sample_rate: 10, channels: 1 }).unwrap();
        let mut seen = Vec::new();
        let mut consume = |start, owned, input: &[i16]| {
            seen.push((start, owned, input.len()));
            Ok(())
        };
        windows.accept(&[1000; 179], &mut consume).unwrap();
        windows.finish(&mut consume).unwrap();
        assert_eq!(seen, [(0, 0..50, 60), (40, 50..150, 120), (140, 150..179, 39)]);
    }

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
                (0, 0..50, pcm[..120].to_vec()),
                (40, 50..150, pcm[80..320].to_vec()),
                (140, 150..215, pcm[280..].to_vec()),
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
