# Deliberate differences between Utterlane Desktop and Mobile

This list records human-approved decisions about where Desktop and Mobile should behave differently, and why.

- **3GP is an input format on Desktop.** Desktop uses FFmpeg to read supported audio tracks in existing 3GP files, including AMR speech. Desktop saves live audio as WAV or M4A/AAC, never 3GP. Mobile also offers 3GP/AMR for saving recordings. Reading existing phone recordings does not require Desktop to ship an AMR encoder.

- **Imported audio belongs to its source.** Desktop should read an imported file in place and show its full original path in the transcript view. It may offer **Open original** while the file is available; if the file moves, the path remains visible so the person knows where to look. Desktop must not store or compress an audio copy of an import, even when saving live recordings to History is enabled. Mobile can [keep a private copy of shared audio](https://github.com/lrq3000/Utterlane/blob/ac53f2da37714af3a418e7598e92cdc08616e2bc/app/src/main/java/io/github/lrq3000/utterlane/transcribe/ImportedAudioCopy.kt#L17-L32): another app, such as a messenger, may grant only temporary access. Desktop users normally manage files directly, so copying would duplicate storage and make it unclear which file is the original.
