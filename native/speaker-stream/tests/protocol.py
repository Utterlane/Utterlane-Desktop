"""Exercise the streaming worker with an explicitly supplied public WAV and local GGUF."""

import argparse
import hashlib
import itertools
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


def run(worker, model, pcm, batch, block_frames, observe=None):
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
                if observe is not None:
                    observe(row)
        process.stdin.close()
        assert process.wait(timeout=10) == 0
    assert abs(count * 160 - len(pcm) // 2) <= 256, (count, len(pcm))
    assert sum(count >= 5 for count in activity) >= 2, activity
    return count, forwards, time.perf_counter() - start


def synthetic_reference(pcm):
    """Construct two known voices, a short isolated utterance, overlap and a long return."""
    voices = [
        [sample for sample, in struct.iter_unpack("<h", pcm[520000:664000])],
        [sample for sample, in struct.iter_unpack("<h", pcm[880000:])],
    ]
    # A and B have clean enrollment regions; A returns after more than 40 s.
    # Offsets and clip sizes use the original 16 kHz sample clock.
    first, second = voices
    events = [
        (0, 0, first),
        (6, 1, second),
        (12, 1, second[12000:20000]),  # 500 ms utterance by B alone
        (16, 1, second),
        (26, 1, second),
        (35, 1, second),
        (45, 0, first),
        (47, 1, second),  # simultaneous distinct voices
    ]
    tracks = [[0] * (52 * 16000) for _ in voices]
    for offset, speaker, excerpt in events:
        start = offset * 16000
        tracks[speaker][start:start + len(excerpt)] = excerpt
    # Leave headroom for the overlap. Label speech from the isolated stems,
    # using the same fixed energy gate for a speaker throughout this mix.
    thresholds = [
        max(sum(sample * sample for sample in voice[i:i + 160])
            for i in range(0, len(voice), 160)) * 0.01
        for voice in voices
    ]
    reference = [
        {speaker for speaker, stem in enumerate(tracks)
         if sum(sample * sample for sample in stem[i:i + 160]) > thresholds[speaker]}
        for i in range(0, len(tracks[0]), 160)
    ]
    mixed = b"".join(struct.pack("<h", (a + b) // 2) for a, b in zip(*tracks))
    return mixed, reference


def score_reference(reference, rows):
    # Assign model channel IDs from clean early speech only, never from the
    # return or overlap regions. Then keep that assignment for the whole take.
    scores = [[0.0] * 8 for _ in range(2)]
    for expected, row in zip(reference[:1000], rows[:1000]):
        if len(expected) == 1:
            enrolled = scores[next(iter(expected))]
            for channel, probability in enumerate(row):
                enrolled[channel] += probability
    identity = max(itertools.permutations(range(8), 2),
                   key=lambda pair: scores[0][pair[0]] + scores[1][pair[1]])
    counts = {name: [0, 0] for name in ("isolated", "short_utterance", "return", "overlap")}
    for i, (expected, row) in enumerate(itertools.zip_longest(reference, rows, fillvalue=())):
        if not expected:
            continue
        active = {channel for channel, probability in enumerate(row) if probability > 0.5}
        wanted = {identity[speaker] for speaker in expected}
        category = "overlap" if len(expected) == 2 else "isolated"
        if category == "isolated" and 1200 <= i < 1250:
            category = "short_utterance"
        if category == "isolated" and i >= 4500 and expected == {0}:
            category = "return"
        counts[category][0] += active == wanted
        counts[category][1] += 1
    assert all(total for _, total in counts.values()), counts
    return identity, counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worker")
    parser.add_argument("speaker_model")
    parser.add_argument("wav", type=pathlib.Path)
    parser.add_argument("--reference-mix", action="store_true",
                        help="Also compare attribution on a synthetic mix of the pinned public sample.")
    args = parser.parse_args()
    with wave.open(str(args.wav), "rb") as wav:
        assert (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) == (16000, 1, 2)
        pcm = wav.readframes(wav.getnframes())
    digest = hashlib.sha256(args.wav.read_bytes()).hexdigest()
    print("WAV SHA-256:", digest)
    separate = run(args.worker, args.speaker_model, pcm, 1, 192000)
    batched = run(args.worker, args.speaker_model, pcm, 16, 192000)
    paced_blocks = run(args.worker, args.speaker_model, pcm, 16, 640)
    print(f"rows, forwards, seconds: batch 1={separate}, batch 16={batched}, 40 ms blocks={paced_blocks}")
    assert separate[0] == batched[0] == paced_blocks[0]
    assert 0 < batched[1] < separate[1] == paced_blocks[1]
    if args.reference_mix:
        assert digest == "89df66bf07244cdb967d5dea8c944f0920bc0ade2bb429a9c602947ea102784c"
        mixed, reference = synthetic_reference(pcm)
        for batch in (1, 16):
            rows = []
            received, forwards, seconds = run(args.worker, args.speaker_model, mixed, batch, 192000, rows.append)
            identity, scores = score_reference(reference, rows)
            print(f"reference batch {batch}: {received} rows, {forwards} forwards, {seconds:.2f} s, voice channels {identity}; exact-frame counts {scores}")


if __name__ == "__main__":
    main()
