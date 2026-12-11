# Linux HUD VM reproduction and first X11 smoke

This directory records the single Ubuntu VM used to qualify the native Linux HUD. The first milestone is a smoke test only: the app builds with two Linux test patches, opens the HUD without ASR, the idle dot is correct, hover expands the control bar, and the window carries the required EWMH properties. It is not a HUD parity claim and not a full cell pass. The committed evidence is in [`docs/qa/hud-parity/evidence/x11/2026-12-11-01/`](../../../docs/qa/hud-parity/evidence/x11/2026-12-11-01/manifest.md).

## Why this VM

Hyper-V is available and running on the Windows host; VirtualBox is present but QEMU is not. Ubuntu 26.04 LTS was chosen because its archive carries GNOME Shell 50.1 (one of the GNOME gates) and a recent Plasma, while one VM can host X11, GNOME, KDE and sway sequentially to limit storage. The image is the official cloud image, not an interactive ISO install:

- `ubuntu-26.04-server-cloudimg-amd64.ova`, build 20261129, 811,018,240 bytes, SHA-256 `f5a7f43c409a829ee962e2f0845ab70138980c517839c95e2a3599b9fde6ffbf`.
- Convert the OVA's VMDK to VHD with `VBoxManage clonemedium disk ... --format VHD`, then `Convert-VHD -VHDType Dynamic` and `Resize-VHD -SizeBytes 40GB`. VBoxManage is used only as an offline converter; the VM runs under Hyper-V.
- VM: Generation 2, UEFI, Secure Boot off, 10 vCPU, 16 GiB RAM, Default Switch, static MAC `00:15:5d:3a:7b:10`, static guest `172.17.176.10/20`. The 40 GiB VHDX remains dynamic.
- The seed is a NoCloud CIDATA ISO built by `make-seed-iso.py` with pycdlib and attached as a DVD. `cloud-init` reads it as `/dev/sr0`; the ISO's Joliet/Rock Ridge names are `user-data`, `meta-data` and `network-config`.

## Cloud-init ordering defect (important)

The first seed used `owner: hud:hud` in `write_files`. Cloud-init 26.2 runs `write_files` before `users_groups`, so the user did not exist yet: the module failed with `Unknown user or group: "hud"`, and the later users module left `/home/hud` owned by root. The two files owned by `hud` were not written. The VM was repaired over SSH with `chown -R hud:hud /home/hud`, the two session files installed manually, and `getty@tty1` restarted. The root-owned files had been written correctly. `cloud-init/user-data.example` shows the corrected pattern: write the files as `root:root`, then `chown -R hud:hud /home/hud` in `runcmd`. The actual failing run is recorded in the evidence's `environment.md`.

## Build

The exact source revision `26fd7ca` does **not** build on Linux without two one-line fixes. Both are Linux-only and are not visible to the Windows release build:

1. `crates/platform-actions/src/x11.rs` uses `crate::Activation` without importing it. Add `use crate::Activation;`.
2. `crates/iced-app/src/app/original.rs` imports `ashpd::desktop::open_uri::OpenUriRequest`, which pinned `ashpd 0.11.1` renamed to `OpenFileRequest`. Change the import and constructor name.

The patches are in `patches/`; `build.sh` applies them after extracting the exact source archive. The archive SHA-256 was `7d003875f779215ab1a611f430c137329f70561f148104b4a8187a5f5ba189f9`. The tested binary is `/home/hud/bin-utterlane-26fd7ca`, SHA-256 `509001b0a62a4af49e70951e17f11d5d7c8ee842db425d48d15487bdb656e1ff`, built with rustc/cargo 1.100.1 and `CARGO_TARGET_DIR=/home/hud/build/utterlane-target`. The 1.7 GiB target was removed after the binary was copied; `fstrim` ran and `Optimize-VHD -Mode Full` reduced the VHDX from 8,527,020,032 to 7,453,278,208 bytes.

## X11 session and smoke

`hud-x11-session` starts `xset`, `picom --backend xrender` and Openbox. Picom is required: without a compositor, the HUD's transparent 44×44 window shows a black square on X11. `hud-smoke.sh` launches the app with `--data-dir`, `--no-tray` and `--no-shortcuts`, removes only the SSH launch markers (`SSH_CONNECTION`, `SSH_CLIENT`, `SSH_TTY`) because the X11 adapter deliberately refuses SSH-forwarded displays, and captures root/window screenshots, `xprop`, `xwininfo` and the app log.

The observed first-milestone state was:

- `Utterlane · Floating controls` at 44×44, origin (760,60), fill `srgb(35,135,99)` = `#238763`.
- `_NET_WM_WINDOW_TYPE_UTILITY`, `_NET_WM_STATE_ABOVE`, `_NET_WM_STATE_SKIP_TASKBAR`, `_NET_WM_STATE_SKIP_PAGER`, `WM_HINTS.input=False`.
- Hover expanded it to 400×40 with the full control row; leaving collapsed it to 44×44.
- The workspace showed the first-run Guide. The app log had ALSA "cannot find card 0" messages because the VM has no audio device; no HUD show/configure error appeared.

ASR, capture, waveform motion, transcription progress, labels, tray, shortcuts, drag, resize, keyboard/caret, themes and scale were not exercised at this milestone.

## Wayland

Not tested yet. The VM exposes `hyperv_drm` on card1 and `simpledrm` on card0, with no `/dev/dri/renderD*`. Direct GNOME/KDE Wayland will therefore rely on software rendering and may need a nested compositor inside X11. The archive candidates are GNOME Shell 50.1, Plasma 6.6.7 and sway 1.11. GNOME 50 matches the gate; Plasma 6.6.7 is newer than the 6.4.5/6.5 gate, so exact Plasma-version coverage may need a different source later.

## Files

- `probe.sh` captures OS, kernel, DRM, X11, package and storage facts.
- `build.sh` extracts the pinned archive, applies the two patches, fetches and builds offline, and keeps the binary.
- `hud-smoke.sh` launches the X11 HUD and captures the smoke bundle.
- `hud-x11-session` is the Openbox session with picom.
- `make-seed-iso.py` builds the CIDATA ISO; `cloud-init/` holds the corrected example seed.
- `patches/` holds the two Linux test patches with their reasons.

No SSH private key, password or VM image is stored here. The test password and private key live only in the task's VM folder outside the repository. Replace `__PASSWORD__` and the sample key in `user-data.example` before building a new seed.
