"""Exercise the streaming worker with an explicitly supplied public WAV and local GGUF."""

import argparse
import hashlib
import math
import pathlib
import struct
import subprocess
import time
import wave


def read_exact(stream, size):
    data = stream.read(size)
    if len(data) != size:
        raise AssertionError(f"short worker response: {len(data)} of {size} bytes")
    return data


def run(worker, model, pcm, batch, block_frames):
    start = time.perf_counter()
    with subprocess.Popen(
        [worker, model, str(batch)], stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as process:
        assert read_exact(process.stdout, 8) == b"ULSP\x01\x00\x00\x00"
        count = forwards = 0
        activity = [0] * 8
        blocks = range(0, len(pcm), block_frames * 2)
        for offset in (*blocks, len(pcm)):
            chunk = pcm[offset:offset + block_frames * 2]
            process.stdin.write(struct.pack("<I", len(chunk) // 2) + chunk)
            process.stdin.flush()
            status, rows, work = struct.unpack("<III", read_exact(process.stdout, 12))
            assert status == 0
            assert rows <= 1400
            count += rows
            forwards += work
            available = (offset + len(chunk)) // 2
            lag_limit = ((9 + 4) * 80 * 16 + 256) if chunk else 256
            assert 0 <= available - count * 160 <= lag_limit, (available, count, lag_limit)
            probabilities = read_exact(process.stdout, rows * 8 * 4)
            for row in struct.iter_unpack("<8f", probabilities):
                assert all(math.isfinite(p) and 0 <= p <= 1 for p in row)
                best = max(range(8), key=row.__getitem__)
                if row[best] > 0.5:
                    activity[best] += 1
        process.stdin.close()
        assert process.wait(timeout=10) == 0
    assert abs(count * 160 - len(pcm) // 2) <= 256, (count, len(pcm))
    assert sum(count >= 5 for count in activity) >= 2, activity
    return count, forwards, time.perf_counter() - start


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worker")
    parser.add_argument("speaker_model")
    parser.add_argument("wav", type=pathlib.Path)
    args = parser.parse_args()
    with wave.open(str(args.wav), "rb") as wav:
        assert (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) == (16000, 1, 2)
        pcm = wav.readframes(wav.getnframes())
    print("WAV SHA-256:", hashlib.sha256(args.wav.read_bytes()).hexdigest())
    separate = run(args.worker, args.speaker_model, pcm, 1, 192000)
    batched = run(args.worker, args.speaker_model, pcm, 16, 192000)
    paced_blocks = run(args.worker, args.speaker_model, pcm, 16, 640)
    print(f"rows, forwards, seconds: batch 1={separate}, batch 16={batched}, 40 ms blocks={paced_blocks}")
    assert separate[0] == batched[0] == paced_blocks[0]
    assert 0 < batched[1] < separate[1] == paced_blocks[1]


if __name__ == "__main__":
    main()
