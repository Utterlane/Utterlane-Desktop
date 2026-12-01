"""Exercise the shipped worker using its stdin/stdout protocol and real media."""

import argparse
import math
import struct
import subprocess
import tempfile
import time
import unittest
import wave
from pathlib import Path


def run(command, **options):
    return subprocess.run(command, stderr=subprocess.PIPE, timeout=30, **options)


class Protocol(unittest.TestCase):
    def setUp(self):
        self.assertTrue(WORKER.is_file(), "the native audio worker has not been built")
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.raw = b"".join(struct.pack("<h", round(12000 * math.sin(i * 2 * math.pi * 440 / 16000))) for i in range(16123))
        self.wav = self.root / "audio.unrelated-extension"
        with wave.open(str(self.wav), "wb") as wav:
            wav.setparams((1, 2, 16000, 0, "NONE", ""))
            wav.writeframes(self.raw)

    def invoke(self, mode, input_file):
        with input_file.open("rb") as source:
            return run([WORKER, mode], stdin=source, stdout=subprocess.PIPE)

    def decoded(self, media):
        probe = self.invoke("probe", media)
        self.assertEqual((probe.returncode, probe.stdout), (0, b""), probe.stderr)
        decode = self.invoke("decode", media)
        self.assertEqual(decode.returncode, 0, decode.stderr)
        return decode.stdout

    def transcode(self, *args):
        result = run([FFMPEG, "-nostdin", "-v", "error", *args], stdout=subprocess.DEVNULL)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_pcm_endianness_length_and_content(self):
        self.assertEqual(self.decoded(self.wav), self.raw)

    def test_real_3gp_amr(self):
        fixture = Path(__file__).parent / "fixtures" / "jfk-amr.3gp"
        self.assertEqual(fixture.read_bytes()[4:12], b"ftyp3gp4")
        pcm = self.decoded(fixture)
        self.assertEqual(len(pcm), 32000)
        self.assertGreater(max(abs(sample[0]) for sample in struct.iter_unpack("<h", pcm)), 500)

    def test_m4a_roundtrip(self):
        media = self.root / "retained.m4a"
        with media.open("wb") as output:
            encode = run([WORKER, "encode-m4a", "16000", "1"], input=self.raw, stdout=output)
        self.assertEqual(encode.returncode, 0, encode.stderr)
        self.assertIn(b"ftyp", media.read_bytes()[:12])
        pcm = self.decoded(media)
        # AAC frames may carry a padded tail. Verify the actual speech clock and signal, including the last partial input frame.
        self.assertGreaterEqual(len(pcm), len(self.raw) - 32)
        self.assertLess(len(pcm), len(self.raw) + 2048)
        samples = [v for v, in struct.iter_unpack("<h", pcm)]
        source = [v for v, in struct.iter_unpack("<h", self.raw)]
        dot = sum(x * y for x, y in zip(samples[1024:], source[1024:]))
        self.assertGreater(dot, 0.7 * sum(x * x for x in source[1024:]))
        if FFMPEG:
            # Inspect an independently demuxed ADTS header: profile 1 is AAC-LC, frequency index 8 is 16 kHz.
            adts = self.root / "stream.aac"
            self.transcode("-i", media, "-c:a", "copy", "-f", "adts", adts)
            header = adts.read_bytes()[:7]
            self.assertEqual((header[0], header[1] >> 4, header[2] >> 6, (header[2] >> 2) & 15), (255, 15, 1, 8))

    def test_seek_retained_aac_agrees_with_a_sequential_decode(self):
        for rate in (16000, 44100, 48000):
            with self.subTest(rate=rate):
                media = self.root / f"seek-{rate}.m4a"
                raw = b"".join(struct.pack("<h", round(9000 * math.sin(2 * math.pi * (220 * t + 32 * t * t))))
                               for t in (i / rate for i in range(10 * rate + 123)))
                with media.open("wb") as output:
                    encode = run([WORKER, "encode-m4a", str(rate), "1"], input=raw, stdout=output)
                self.assertEqual(encode.returncode, 0, encode.stderr)
                reference = self.decoded(media)
                position = 119467  # Between AAC packet and native-resampler frame boundaries.
                with media.open("rb") as source:
                    result = run([WORKER, "decode-from", str(position)], stdin=source, stdout=subprocess.PIPE)
                self.assertEqual(result.returncode, 0, result.stderr)
                expected = list(struct.iter_unpack("<h", reference[2 * position:]))
                actual = list(struct.iter_unpack("<h", result.stdout))
                self.assertLessEqual(abs(len(expected) - len(actual)), 1)
                error = sum((x - y) ** 2 for (x,), (y,) in zip(expected, actual))
                energy = sum(x * x for x, in expected)
                self.assertLess(error, energy * 0.01)

    def test_native_seek_leaves_fallback_formats_to_the_caller(self):
        with self.wav.open("rb") as source:
            result = run([WORKER, "decode-from", "46500"], stdin=source, stdout=subprocess.PIPE)
        self.assertEqual((result.returncode, result.stdout), (4, b""), result.stderr)
        self.assertEqual(self.decoded(self.wav), self.raw)

    def test_m4a_fragment_is_written_before_input_stops(self):
        media = self.root / "still-recording.m4a"
        raw = self.raw * 7
        with media.open("wb") as output:
            with subprocess.Popen(
                [WORKER, "encode-m4a", "16000", "1"],
                stdin=subprocess.PIPE, stdout=output, stderr=subprocess.DEVNULL,
            ) as encoder:
                try:
                    encoder.stdin.write(raw)
                    encoder.stdin.flush()
                    deadline = time.monotonic() + 5
                    while time.monotonic() < deadline:
                        if b"moof" in media.read_bytes():
                            break
                        self.assertIsNone(encoder.poll(), "encoder exited before Stop")
                        time.sleep(0.02)
                    else:
                        self.fail("no M4A fragment reached disk before Stop")
                    self.assertIsNone(encoder.poll())
                    encoder.stdin.close()
                    self.assertEqual(encoder.wait(timeout=5), 0)
                finally:
                    if encoder.poll() is None:
                        encoder.kill()
                        encoder.wait(timeout=5)
        self.assertLessEqual(abs(len(self.decoded(media)) - len(raw)), 2048)

    def test_resampled_stereo_crosses_fragment_boundaries(self):
        rate = 25000
        source = b"".join(struct.pack("<hh", sample, sample) for i in range(4 * rate + 97)
                          for sample in [round(9000 * math.sin(i * 2 * math.pi * 300 / rate))])
        media = self.root / "stereo.m4a"
        with media.open("wb") as output:
            result = run([WORKER, "encode-m4a", str(rate), "2"], input=source, stdout=output)
        self.assertEqual(result.returncode, 0, result.stderr)
        pcm = self.decoded(media)
        frames = len(pcm) // 2
        self.assertLess(abs(frames - 64062), 512)  # One partial 48 kHz AAC frame, resampled to 16 kHz.
        for second in range(4):
            block = struct.unpack("<16000h", pcm[second * 32000:(second + 1) * 32000])
            crossings = sum(a <= 0 < b for a, b in zip(block, block[1:]))
            self.assertLess(abs(crossings - 300), 8)

    def test_refuses_playlist_truncated_wav_and_unsupported_output(self):
        playlist = self.root / "private-name.m3u8"
        playlist.write_text(f"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n{self.wav.as_uri()}\n#EXT-X-ENDLIST\n")
        result = self.invoke("probe", playlist)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn(b"private-name", result.stderr)
        self.wav.write_bytes(self.wav.read_bytes()[:-901])
        self.assertNotEqual(self.invoke("decode", self.wav).returncode, 0)
        with (self.root / "refused").open("wb") as output:
            for args in (["encode-3gp", "16000", "1"], ["encode-m4a", "16000", "2"]):
                self.assertNotEqual(run([WORKER, *args], input=b"x", stdout=output).returncode, 0)

    def test_requires_regular_files_on_seekable_sides(self):
        self.assertNotEqual(run([WORKER, "probe"], input=self.wav.read_bytes(), stdout=subprocess.PIPE).returncode, 0)
        self.assertNotEqual(run([WORKER, "encode-m4a", "16000", "1"], input=self.raw, stdout=subprocess.PIPE).returncode, 0)

    def test_format_matrix(self):
        if not FFMPEG:
            self.skipTest("supply --ffmpeg for the synthetic codec matrix")
        for suffix, codec, muxer in (("wav", "pcm_f32le", "wav"), ("mp3", "libmp3lame", "mp3"),
                                     ("aac", "aac", "adts"), ("flac", "flac", "flac"),
                                     ("ogg", "libvorbis", "ogg"), ("opus", "libopus", "ogg"),
                                     ("webm", "libopus", "webm"), ("3gp", "aac", "3gp")):
            with self.subTest(suffix=suffix):
                media = self.root / ("encoded." + suffix)
                self.transcode("-i", self.wav, "-c:a", codec, "-ar", "48000", "-ac", "2", "-f", muxer, media)
                pcm = self.decoded(media)
                self.assertLess(abs(len(pcm) - len(self.raw)), 2200)
                self.assertGreater(max(v for v, in struct.iter_unpack("<h", pcm)), 500)

    def test_video_only_and_video_with_amr(self):
        if not FFMPEG:
            self.skipTest("supply --ffmpeg for the video-track cases")
        video = self.root / "silent.3gp"
        self.transcode("-f", "lavfi", "-i", "color=size=128x96:duration=1", "-c:v", "mpeg4", "-an", video)
        result = self.invoke("probe", video)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"audio", result.stderr.lower())
        mixed = self.root / "mixed.3gp"
        amr = Path(__file__).parent / "fixtures" / "jfk-amr.3gp"
        self.transcode("-i", video, "-i", amr, "-map", "0:v", "-map", "1:a", "-c", "copy", mixed)
        self.assertEqual(self.decoded(mixed), self.decoded(amr))

    def test_amr_wideband_with_discontinuous_transmission(self):
        if not FFMPEG:
            self.skipTest("supply --ffmpeg to mux synthetic AMR-WB frames")
        # Fifty 20 ms frames (RFC 4867 octet-aligned storage, mono): mode 0 speech then SID comfort noise. No speech recording or AMR encoder is required.
        source = self.root / "wideband.awb"
        source.write_bytes(b"#!AMR-WB\n" + (b"\x04" + bytes(17)) * 25 + (b"\x4c" + bytes(5)) * 25)
        media = self.root / "wideband.3gp"
        self.transcode("-i", source, "-c:a", "copy", "-f", "3gp", media)
        self.assertEqual(len(self.decoded(media)), 32000)

    def test_container_and_codec_are_both_restricted(self):
        if not FFMPEG:
            self.skipTest("supply --ffmpeg for disallowed container/codec pairs")
        for muxer, codec in (("matroska", "libopus"), ("webm", "libvorbis"), ("ogg", "flac"), ("wav", "adpcm_ima_wav")):
            with self.subTest(muxer=muxer):
                media = self.root / muxer
                self.transcode("-i", self.wav, "-c:a", codec, "-f", muxer, media)
                self.assertNotEqual(self.invoke("probe", media).returncode, 0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("worker", type=Path)
    parser.add_argument("--ffmpeg", type=Path)
    args, remaining = parser.parse_known_args()
    WORKER, FFMPEG = args.worker.resolve(), args.ffmpeg
    unittest.main(argv=[__file__, *remaining])
