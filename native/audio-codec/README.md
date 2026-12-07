# Utterlane audio codec worker

This optional standalone process links FFmpeg's public `libavformat`, `libavcodec`, `libavutil` and `libswresample` C APIs. The Rust application can build without FFmpeg. Build and install the helper with a separately obtained matching SDK when local codec support is needed. There is no runtime FFmpeg command, path argument or network input.

| Command | stdin | stdout |
| --- | --- | --- |
| `probe` | Seekable regular input file | Empty; success requires at least one decoded audio frame. |
| `decode` | Seekable regular input file | Signed 16-bit little-endian PCM, mono, 16 kHz, no header. May be a pipe. |
| `decode-from FRAME` | Seekable retained M4A/AAC file | Same PCM as `decode`, starting at the requested 16 kHz sample frame. |
| `encode-m4a RATE CHANNELS` | Interleaved signed 16-bit little-endian PCM, no header. May be a pipe. | Empty, seekable regular file opened by the caller. Writes fragmented M4A with software AAC-LC targeting 96 kb/s. |

Use inherited handles in binary mode. `probe` and `decode` rewind their input; callers sharing a file description must account for its cursor. `RATE` is the actual input clock in Hz and `CHANNELS` is 1–8 in FFmpeg's default layout. The encoder preserves standard AAC rates and resamples other positive rates up to 768 kHz to 48 kHz. The muxer writes short fragments rather than holding the entire recording's packet table until Stop. AAC may include encoder delay and trailing frame padding; the caller must retain the original sample count and rate for source timing.

`decode-from` uses the timestamp of the first ordinarily decoded AAC frame as its origin and prerolls two seconds before the target to warm the decoder and resampler. Use it for Utterlane's continuous retained M4A tracks with seeks beyond two seconds. An unavailable indexed seek returns status 4 with no PCM; older helpers return status 2. In both cases restart with `decode` on the same file description after the child exits, and discard the requested number of frames. Arbitrary imports may have timestamps that do not match the sequential playback clock; use the sequential path for those files.

Inputs are detected from content and checked by container and codec: PCM/float WAV, MP3, ADTS AAC, M4A/MP4 AAC, FLAC, Ogg Vorbis/Opus, WebM Opus, and 3GP AMR-NB, AMR-WB or AAC. A video track can coexist with supported audio; its frames are never decoded. Raw AMR, Matroska, playlists, and video-only files are outside the protocol. The custom file reader does not expose URLs, and secondary FFmpeg opens are denied. Pack a software decoder for every advertised input.

For AMR, enable the OpenCORE decoders in the packaged FFmpeg build. A phone can switch from speech frames to comfort-noise frames during a pause; a decoder that handles only speech can probe successfully and still fail halfway through a recording. The protocol suite includes that transition for AMR-WB.

Exit status zero means success; status 3 means the container has no supported audio track. Decode and encode must run to completion; partial stdout followed by failure is not a complete result. Diagnostics on stderr do not identify the source file. The caller owns cancellation, source identity checks, protected staging, verification and publication. Capture and lossless recovery must continue independently if this worker fails. There is no 3GP output command.

## Build and exercise

Use matching headers, linker inputs and runtime binaries from the **same** FFmpeg SDK/build for each target. The source targets the `AVChannelLayout` / `swr_alloc_set_opts2` API introduced in the FFmpeg 5.1 series, with the const AVIO write callback on FFmpeg 7 and newer. This is a source compatibility target, not binary compatibility across FFmpeg major versions. Qualify each shipped version and OS with the protocol suite.

```text
cmake -S native/audio-codec -B <build> -DFFMPEG_ROOT=<sdk> -DTEST_FFMPEG=<existing-test-ffmpeg>
cmake --build <build> --config Release
ctest --test-dir <build> -C Release --output-on-failure
cmake --install <build> --config Release --prefix <private-staging-directory>
```

`FFMPEG_ROOT` must have `include/libavformat/avformat.h`, sibling component headers, and `lib/` with matching link libraries. Without it CMake uses pkg-config. This project does not download FFmpeg. For packaging without tests use `-DBUILD_TESTING=OFF`; Python and the test-only CLI are not runtime dependencies. For shared builds, deploy the matching shared libraries and their transitive dependencies in the application's private loader location (including DLLs beside the helper on Windows); do not rely on an unrelated application's install directory.

For Windows x64, see the [pinned upstream SDK and SHA-256 values](ffmpeg-windows-x64.toml). Verify the complete ZIP before extracting it and the four DLLs before using them. Pass the extracted SDK directory as `FFMPEG_ROOT`. The build can copy the DLLs beside the worker for local testing; local installation stages them in `bin/` alongside the worker. Approved release packages put the worker and its matching DLLs beside the Utterlane executable with the notice set in [licenses](licenses/). If the dated upstream asset becomes unavailable, qualify a replacement SDK and update the pin rather than using a floating URL or arbitrary DLLs.

With `TEST_FFMPEG`, tests additionally manufacture synthetic input in each container, including mixed video/AMR and video-only 3GP. The checked-in `tests/fixtures/jfk-amr.3gp` is one second of the approved public JFK speech sample, remuxed without an AMR encoder. The source `crispasr/samples/jfk.amr` has SHA-256 `da49da52f36740c385ec508c2c14a4dc42efd11cd53fb535d05fd853a8e9b915`. Reproduce it with `ffmpeg -nostdin -ss 1 -t 1 -i jfk.amr -map 0:a:0 -map_metadata -1 -c:a copy -f 3gp jfk-amr.3gp`. The suite does not require the original file or the generator to exercise this fixture.

## Generate the FFmpeg source manifest

For the pinned Windows x64 SDK, add `-DSTAGE_FFMPEG_SOURCE_MANIFEST=ON` to the configure command above. With Python 3.11 or newer, the worker build then verifies the four DLL hashes and writes `FFmpeg-SOURCE.md` at the build root. `cmake --install` stages it in `bin/` beside the libraries and worker. The generator is offline and leaves the flag off for regular local builds.

To generate a standalone sidecar for the existing DLL-bearing Windows ZIP, without modifying or unpacking it:

```text
python native/audio-codec/source_manifest.py --windows-zip <windows-x64.zip> --output FFmpeg-SOURCE.md
```

The [source inventory](ffmpeg-windows-x64-sources.json) records the release recipe, upstream revisions, archive hashes and unresolved inputs. Update it together with the exact SDK pin when qualifying another upstream build. To regenerate an older manifest after updating the defaults, pass `--pin` and `--inventory` with the matching files from that build's source history. Hash verification identifies the DLL build; it does not verify that all upstream source links still resolve. The five former 0.13.3 attachments are historical entries in the manifest, not active downloads.

## Distribution boundary

Original worker source is Apache-2.0. The maintainer approved shipping the pinned Windows x64 codec worker and its four FFmpeg shared libraries in Utterlane release packages. A package must carry the matching LGPL v3 text, the captured build configuration, the third-party notices, the source record naming the exact SDK URL, byte size and SHA-256, the build recipe, and the source inventory. The notice set is [licenses](licenses/) and [the source record](ffmpeg-windows-x64-source-record.txt); [the packaging script](../../scripts/package_windows.py) refuses a package when any of it is missing. The SDK archive itself is not mirrored, and its build cache is not attached. Never place the worker in a package without its four DLLs and this notice set. The Desktop binary linking `crates/platform-actions` remains GPL-3.0-only.
