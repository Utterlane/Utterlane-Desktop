//! Capture index. All integers are little-endian. The 18-byte header is `ULCS16L1` (inline PCM, legacy) or `ULCS16L2` (WAV parts), sample rate (u32), channel count (u16), IEEE CRC-32 over the preceding 14 bytes. PCM is interleaved signed 16-bit little-endian; a frame contains one sample per channel.
//!
//! Each record is kind (u8), payload length (u32), payload, IEEE CRC-32 over kind + length + payload. Kind 1 in v1 holds whole PCM frames; in v2 it holds the part ordinal, block byte count and PCM CRC-32 (all u32). Kind 2 is [inclusive start frame (u64), exclusive end frame (u64), UTF-8 text]; kind 3 is a zero-length stop. EOF without a valid stop denotes interruption. The bounded length limits memory even for malformed input; a damaged or partial record never authorizes skipping forward.

use crate::{PcmFormat, Record, State, Summary, Tail, invalid};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

pub(super) const HEADER_LEN: u64 = 18;
pub(super) const MAX_PAYLOAD: usize = 1024 * 1024;
pub(super) const PCM: u8 = 1;
pub(super) const SEGMENT: u8 = 2;
pub(super) const STOP: u8 = 3;

const MAGIC: &[u8; 8] = b"ULCS16L1";
const WAV_PARTS_MAGIC: &[u8; 8] = b"ULCS16L2";
const CRC_TABLE: [u32; 256] = {
    let mut values = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 {
                (value >> 1) ^ 0xedb8_8320
            } else {
                value >> 1
            };
            bit += 1;
        }
        values[i] = value;
        i += 1;
    }
    values
};

pub(super) fn checksum(parts: &[&[u8]]) -> u32 {
    let mut crc = u32::MAX;
    for part in parts {
        for &byte in *part {
            crc = (crc >> 8) ^ CRC_TABLE[((crc as u8) ^ byte) as usize];
        }
    }
    !crc
}

pub(super) fn write_header(file: &mut File, format: PcmFormat) -> io::Result<()> {
    let mut prefix = [0; 14];
    prefix[..8].copy_from_slice(WAV_PARTS_MAGIC);
    prefix[8..12].copy_from_slice(&format.sample_rate.to_le_bytes());
    prefix[12..].copy_from_slice(&format.channels.to_le_bytes());
    file.write_all(&prefix)?;
    file.write_all(&checksum(&[&prefix]).to_le_bytes())?;
    file.sync_all()
}

pub(super) fn read_header(file: &mut File) -> io::Result<(PcmFormat, bool)> {
    let mut header = [0; HEADER_LEN as usize];
    file.read_exact(&mut header)?;
    let has_parts = &header[..8] == WAV_PARTS_MAGIC;
    if (!has_parts && &header[..8] != MAGIC)
        || header[14..] != checksum(&[&header[..14]]).to_le_bytes()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or unsupported capture header",
        ));
    }
    let format = PcmFormat {
        sample_rate: u32::from_le_bytes(header[8..12].try_into().unwrap()),
        channels: u16::from_le_bytes(header[12..14].try_into().unwrap()),
    };
    format
        .validate()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok((format, has_parts))
}

pub(super) fn append(file: &mut File, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut prefix = [kind; 5];
    prefix[1..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    file.write_all(&prefix)?;
    file.write_all(payload)?;
    file.write_all(&checksum(&[&prefix, payload]).to_le_bytes())?;
    file.sync_all()
}

pub(super) fn valid_segment(start: u64, end: u64, frames: u64, text: &str) -> bool {
    start < end && end <= frames && !text.is_empty() && text.len() <= MAX_PAYLOAD - 16
}

// This decoder borrows one record at a time. A callback error (including a failed export) is an I/O error to propagate, never evidence of a damaged journal.
fn decode<'a>(kind: u8, data: &'a [u8], summary: &mut Summary) -> Option<Record<'a>> {
    match kind {
        PCM => {
            let align = summary.format.block_align() as usize;
            if data.is_empty() || !data.len().is_multiple_of(align) {
                return None;
            }
            summary.frames += (data.len() / align) as u64;
            Some(Record::Pcm(data))
        }
        SEGMENT if data.len() >= 16 => {
            let start_frame = u64::from_le_bytes(data[..8].try_into().unwrap());
            let end_frame = u64::from_le_bytes(data[8..16].try_into().unwrap());
            let text = std::str::from_utf8(&data[16..]).ok()?;
            if !valid_segment(start_frame, end_frame, summary.frames, text) {
                return None;
            }
            summary.segments += 1;
            Some(Record::Segment {
                start_frame,
                end_frame,
                text,
            })
        }
        _ => None,
    }
}

#[derive(Clone, Copy)]
pub(super) enum Audio<'a> {
    Inline,
    WavParts(&'a Path),
    CheckpointsOnly,
}

pub(super) fn scan(
    file: &mut File,
    format: PcmFormat,
    end: u64,
    audio: Audio<'_>,
    mut visit: impl FnMut(Record<'_>) -> io::Result<()>,
) -> io::Result<(Summary, u64)> {
    file.seek(SeekFrom::Start(HEADER_LEN))?;
    let mut position = HEADER_LEN;
    let mut data = Vec::new();
    let mut parts = match audio {
        Audio::WavParts(dir) => Some(crate::parts::Reader::new(dir)),
        _ => None,
    };
    let mut checkpoint_part = 0u32;
    let mut summary = Summary {
        format,
        frames: 0,
        segments: 0,
        state: State::Interrupted,
        tail: Tail::Clean,
    };
    while position < end {
        let remaining = end - position;
        let mut prefix = [0; 5];
        if summary.state == State::Completed {
            summary.tail = Tail::Damaged(remaining);
            break;
        }
        if remaining < prefix.len() as u64 {
            summary.tail = Tail::Short(remaining);
            break;
        }
        file.read_exact(&mut prefix)?;
        let size = u32::from_le_bytes(prefix[1..].try_into().unwrap()) as usize;
        if size > MAX_PAYLOAD || !matches!(prefix[0], PCM | SEGMENT | STOP) {
            summary.tail = Tail::Damaged(remaining);
            break;
        }
        let record_size = 5 + size as u64 + 4;
        if remaining < record_size {
            summary.tail = Tail::Short(remaining);
            break;
        }
        data.resize(size, 0);
        file.read_exact(&mut data)?;
        let mut trailer = [0; 4];
        file.read_exact(&mut trailer)?;
        if checksum(&[&prefix, &data]).to_le_bytes() != trailer {
            summary.tail = Tail::Damaged(remaining);
            break;
        }
        if prefix[0] == STOP && data.is_empty() {
            if let Some(parts) = &mut parts
                && !parts.fully_accounted()?
            {
                summary.tail = Tail::Damaged(remaining);
                break;
            }
            summary.state = State::Completed;
        } else if prefix[0] == PCM && matches!(audio, Audio::CheckpointsOnly) {
            // These counters check text ranges against durable index records. No PCM has been verified, and this summary must never leave the text reader.
            let Some((part, frames)) = crate::parts::checkpoint(&data, format.block_align())
                .filter(|(part, _)| *part == checkpoint_part
                    || summary.frames > 0 && checkpoint_part.checked_add(1) == Some(*part))
                .and_then(|(part, bytes)| {
                    summary.frames.checked_add((bytes / usize::from(format.block_align())) as u64)
                        .map(|frames| (part, frames))
                })
            else {
                summary.tail = Tail::Damaged(remaining);
                break;
            };
            checkpoint_part = part;
            summary.frames = frames;
        } else {
            let payload = match (&mut parts, prefix[0]) {
                (Some(parts), PCM) => parts.block(&data, format.block_align())?,
                _ => Some(data.as_slice()),
            };
            match payload.and_then(|bytes| decode(prefix[0], bytes, &mut summary)) {
                Some(record) => visit(record)?,
                None => {
                    summary.tail = Tail::Damaged(remaining);
                    break;
                }
            }
        }
        position += record_size;
    }
    Ok((summary, position))
}

struct WavRanges<'a> {
    reader: crate::parts::RangeReader<'a>,
    part: Option<u32>,
    offset: u64,
}

fn changed_range(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Replay only index records required to cover sorted, non-overlapping PCM
/// frame ranges. Every traversed index record is checksummed and structurally
/// validated; requested WAV blocks are read and checksummed individually while
/// unrequested payloads are skipped. Stops as soon as the last requested frame
/// has been delivered, and propagates visitor errors (including cancellation)
/// unchanged.
pub(super) fn scan_pcm_ranges(
    file: &mut File,
    format: PcmFormat,
    end: u64,
    audio: Audio<'_>,
    ranges: &[Range<u64>],
    mut visit: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    if ranges.is_empty() {
        return Ok(());
    }
    let align = usize::from(format.block_align());
    let frame_bytes = align;
    let total_requested: u64 = ranges
        .iter()
        .map(|range| range.end - range.start)
        .try_fold(0u64, |total, frames| total.checked_add(frames))
        .ok_or_else(|| changed_range("requested PCM frame count overflowed"))?;
    let mut position = HEADER_LEN;
    file.seek(SeekFrom::Start(HEADER_LEN))?;
    let mut audio_frames = 0u64;
    let mut delivered_frames = 0u64;
    let mut range_index = 0usize;
    let mut data = Vec::new();
    let mut pcm = Vec::new();
    let mut wav = match audio {
        Audio::WavParts(dir) => Some(WavRanges {
            reader: crate::parts::RangeReader::new(dir),
            part: None,
            offset: 0,
        }),
        Audio::Inline => None,
        Audio::CheckpointsOnly => {
            return Err(changed_range("ranged PCM reads require verified audio"));
        }
    };
    while position < end {
        let remaining = end - position;
        if remaining < 5 {
            return Err(changed_range(
                "capture journal ended before the requested PCM range",
            ));
        }
        let mut prefix = [0; 5];
        file.read_exact(&mut prefix)?;
        let size = u32::from_le_bytes(prefix[1..].try_into().unwrap()) as usize;
        if size > MAX_PAYLOAD || !matches!(prefix[0], PCM | SEGMENT | STOP) {
            return Err(changed_range("capture journal record changed during ranged replay"));
        }
        let record_size = 5 + size as u64 + 4;
        if remaining < record_size {
            return Err(changed_range(
                "capture journal ended inside a requested PCM range",
            ));
        }
        data.resize(size, 0);
        file.read_exact(&mut data)?;
        let mut trailer = [0; 4];
        file.read_exact(&mut trailer)?;
        if checksum(&[&prefix, &data]).to_le_bytes() != trailer {
            return Err(changed_range(
                "capture journal record fails its checksum during ranged replay",
            ));
        }
        position += record_size;
        match prefix[0] {
            STOP => {
                if !data.is_empty() {
                    return Err(changed_range("capture stop record changed during ranged replay"));
                }
            }
            SEGMENT => {
                if data.len() < 16 {
                    return Err(changed_range("capture segment record changed during ranged replay"));
                }
                let start_frame = u64::from_le_bytes(data[..8].try_into().unwrap());
                let end_frame = u64::from_le_bytes(data[8..16].try_into().unwrap());
                let Ok(text) = std::str::from_utf8(&data[16..]) else {
                    return Err(changed_range("capture segment text changed during ranged replay"));
                };
                if !valid_segment(start_frame, end_frame, audio_frames, text) {
                    return Err(changed_range("capture segment record changed during ranged replay"));
                }
            }
            PCM => {
                if let Some(wav) = &mut wav {
                    let Some((number, size)) = crate::parts::checkpoint(&data, format.block_align()) else {
                        return Err(changed_range("capture WAV checkpoint changed during ranged replay"));
                    };
                    let offset = match wav.part {
                        Some(previous) if number == previous => {
                            let offset = wav.offset;
                            wav.offset = offset
                                .checked_add(size as u64)
                                .ok_or_else(|| changed_range("capture WAV part offset overflowed"))?;
                            offset
                        }
                        Some(previous) if previous.checked_add(1) == Some(number) => {
                            wav.part = Some(number);
                            wav.offset = size as u64;
                            0
                        }
                        None if number == 0 => {
                            wav.part = Some(number);
                            wav.offset = size as u64;
                            0
                        }
                        _ => {
                            return Err(changed_range(
                                "capture WAV checkpoint part sequence changed during ranged replay",
                            ));
                        }
                    };
                    let block_start = audio_frames;
                    let block_frames = (size / align) as u64;
                    let block_end = block_start
                        .checked_add(block_frames)
                        .ok_or_else(|| changed_range("capture PCM frame clock overflowed"))?;
                    if range_index >= ranges.len()
                        || ranges[range_index].end <= block_start
                    {
                        if range_index < ranges.len() {
                            return Err(changed_range(
                                "requested PCM range was not covered by the journal",
                            ));
                        }
                        return Ok(());
                    }
                    if ranges[range_index].start < block_end {
                        let expected_checksum = u32::from_le_bytes(data[8..12].try_into().unwrap());
                        wav.reader.read_verified(number, offset, size, expected_checksum, &mut pcm)?;
                        deliver_pcm(
                            ranges,
                            &mut range_index,
                            block_start,
                            block_end,
                            &pcm[..size],
                            frame_bytes,
                            &mut delivered_frames,
                            &mut visit,
                        )?;
                    }
                    audio_frames = block_end;
                } else {
                    if data.is_empty() || !data.len().is_multiple_of(align) {
                        return Err(changed_range("capture inline PCM changed during ranged replay"));
                    }
                    let block_start = audio_frames;
                    let block_frames = (data.len() / align) as u64;
                    let block_end = block_start
                        .checked_add(block_frames)
                        .ok_or_else(|| changed_range("capture PCM frame clock overflowed"))?;
                    if range_index < ranges.len() && ranges[range_index].end <= block_start {
                        return Err(changed_range(
                            "requested PCM range was not covered by the journal",
                        ));
                    }
                    if range_index < ranges.len() && ranges[range_index].start < block_end {
                        deliver_pcm(
                            ranges,
                            &mut range_index,
                            block_start,
                            block_end,
                            &data,
                            frame_bytes,
                            &mut delivered_frames,
                            &mut visit,
                        )?;
                    }
                    audio_frames = block_end;
                }
                if range_index >= ranges.len() {
                    if delivered_frames != total_requested {
                        return Err(changed_range("requested PCM ranges were only partially delivered"));
                    }
                    return Ok(());
                }
            }
            _ => unreachable!(),
        }
    }
    Err(changed_range(
        "capture journal ended before the requested PCM range",
    ))
}

#[allow(clippy::too_many_arguments)]
fn deliver_pcm(
    ranges: &[Range<u64>],
    range_index: &mut usize,
    block_start: u64,
    block_end: u64,
    bytes: &[u8],
    frame_bytes: usize,
    delivered_frames: &mut u64,
    visit: &mut impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    while *range_index < ranges.len() && ranges[*range_index].start < block_end {
        let range = &ranges[*range_index];
        if range.end <= block_start {
            return Err(changed_range(
                "requested PCM range was not covered by the journal",
            ));
        }
        let from = range.start.max(block_start);
        let to = range.end.min(block_end);
        if from < to {
            let first = usize::try_from(from - block_start)
                .ok()
                .and_then(|frames| frames.checked_mul(frame_bytes))
                .ok_or_else(|| changed_range("requested PCM range offset overflowed"))?;
            let last = usize::try_from(to - block_start)
                .ok()
                .and_then(|frames| frames.checked_mul(frame_bytes))
                .ok_or_else(|| changed_range("requested PCM range offset overflowed"))?;
            let slice = bytes
                .get(first..last)
                .ok_or_else(|| changed_range("requested PCM block is incomplete"))?;
            *delivered_frames = delivered_frames
                .checked_add(to - from)
                .ok_or_else(|| changed_range("requested PCM frame count overflowed"))?;
            visit(from, slice)?;
        }
        if range.end <= block_end {
            *range_index += 1;
        } else {
            break;
        }
    }
    Ok(())
}

pub(super) fn wav_header(s: Summary) -> io::Result<Vec<u8>> {
    let align = s.format.block_align();
    let size = s
        .frames
        .checked_mul(align as u64)
        .ok_or_else(|| invalid("PCM size overflow"))?;
    let mut header = Vec::with_capacity(80);
    let data_size = if size <= u64::from(u32::MAX - 36) {
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&(size as u32 + 36).to_le_bytes());
        header.extend_from_slice(b"WAVE");
        size as u32
    } else {
        // RF64 (EBU Tech 3306): leave 32-bit sizes as sentinels; ds64 contains exact RIFF size, PCM byte count and sample-frame count.
        let riff_size = size
            .checked_add(72)
            .ok_or_else(|| invalid("RF64 size overflow"))?;
        header.extend_from_slice(b"RF64\xff\xff\xff\xffWAVEds64");
        header.extend_from_slice(&28u32.to_le_bytes());
        header.extend_from_slice(&riff_size.to_le_bytes());
        header.extend_from_slice(&size.to_le_bytes());
        header.extend_from_slice(&s.frames.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        u32::MAX
    };
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&s.format.channels.to_le_bytes());
    header.extend_from_slice(&s.format.sample_rate.to_le_bytes());
    header.extend_from_slice(&(s.format.sample_rate * align as u32).to_le_bytes());
    header.extend_from_slice(&align.to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_size.to_le_bytes());
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_capture_exports_rf64_with_exact_64_bit_sizes_and_frame_count() {
        let summary = Summary {
            format: PcmFormat {
                sample_rate: 48_000,
                channels: 2,
            },
            frames: 1 << 30,
            segments: 0,
            state: State::Completed,
            tail: Tail::Clean,
        };
        let header = wav_header(summary).unwrap();
        let bytes = header.as_slice();
        assert_eq!(bytes.len(), 80);
        assert_eq!(&bytes[..20], b"RF64\xff\xff\xff\xffWAVEds64\x1c\0\0\0");
        assert_eq!(&bytes[20..28], &4_294_967_368u64.to_le_bytes());
        assert_eq!(&bytes[28..36], &4_294_967_296u64.to_le_bytes());
        assert_eq!(&bytes[36..44], &1_073_741_824u64.to_le_bytes());
        assert_eq!(&bytes[44..52], b"\0\0\0\0fmt ");
        assert_eq!(&bytes[72..], b"data\xff\xff\xff\xff");
    }
}
