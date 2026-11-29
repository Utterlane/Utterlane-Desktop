# Utterlane graphical workspace

From the repository root, run `cargo run --locked --manifest-path crates/iced-app/Cargo.toml`. Once the pinned dependencies are cached, `--offline` also works. The `utterlane` executable opens the native Iced workspace. Speech recognition uses a separately installed local CrispASR executable and compatible speech model. Neither a model nor a speaker-labeling download is required to review an interrupted recording.

For a separate workspace, pass `-- --data-dir PATH` to `cargo run`. The executable also accepts `--no-tray` and `--no-shortcuts`. Those flags disable desktop integrations; they are not a substitute for isolating audio devices or the clipboard when testing.

Run `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml` for the window-independent checks. On Windows, `python -B crates/iced-app/tests/windows_iced_smoke.py PATH_TO_EXE` exercises the ordinary executable on a private desktop with a synthetic interrupted take and two color schemes. The harness requires local Python, pywin32, Pillow and Tesseract with English data. It records the exact binary hash, rendered windows, persisted deferral and original journal integrity. The [implementation plan](../../docs/superpowers/plans/2026-11-29-iced-desktop.md) distinguishes this recovery check from native capture, accessibility and cross-application delivery.

Original sources in this crate are Apache-2.0. The executable links the GPL-3.0-only `platform-actions` adapter: distribute that combined executable under GPL-3.0-only with corresponding source and applicable notices. Third-party software, artwork and models retain their own terms.
