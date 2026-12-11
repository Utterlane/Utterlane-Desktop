# Linux X11 HUD smoke — 2026-12-11-01

**Scope.** First-milestone native smoke on the single Ubuntu 26.04 LTS VM. It proves the X11 application builds after two test-only patches, opens the HUD without a speech model, and that the idle dot, hover expansion, collapse and EWMH properties are present. It is **not** a parity claim and not a full cell pass. The exact `26fd7ca` candidate does not compile on Linux without the two patches listed under Defects.

## Verdict

| Observation | Result |
| --- | --- |
| VM boot | Ubuntu 26.04.1 LTS on Hyper-V Gen2, UEFI, static SSH, 1920×1080 X11 |
| App build | succeeded only with two Linux test patches; binary SHA-256 `509001b0a62a4af49e70951e17f11d5d7c8ee842db425d48d15487bdb656e1ff` |
| HUD at launch | `Utterlane · Floating controls` created without ASR or an audio device |
| Idle dot | 44×44 at (760,60), fill `srgb(35,135,99)` = `#238763`, viewable |
| Hover | expanded to 400×40 and showed the complete control row |
| Leave | collapsed back to 44×44 |
| EWMH | utility type, `_NET_WM_STATE_ABOVE`, skip-taskbar, skip-pager, `WM_HINTS.input=False` |
| App log | no HUD show/configure error; ALSA "cannot find card 0" only because the VM has no audio device |
| Wayland | not tested in this milestone |

The HUD is visible in `idle-root.png`, `expanded-root.png` and `collapsed-root.png`; the window-only crops are `idle-hud.png`, `expanded-hud.png` and `collapsed-hud.png`.

## Candidate

- Product source: `26fd7ca`; archive SHA-256 `7d003875f779215ab1a611f430c137329f70561f148104b4a8187a5f5ba189f9`.
- Versions: `utterlane` 0.35.2, `platform-actions` 0.7.0.
- Test patches: `x11-activation-import.patch` and `ashpd-open-file-request.patch`; both are Linux-only build fixes and are included verbatim.
- Executable: `/home/hud/bin-utterlane-26fd7ca`; SHA-256 `509001b0a62a4af49e70951e17f11d5d7c8ee842db425d48d15487bdb656e1ff`; 122,042,736 bytes.
- Build: `cargo fetch --locked` then `cargo build --locked --offline --manifest-path crates/iced-app/Cargo.toml` with `CARGO_TARGET_DIR=/home/hud/build/utterlane-target`; rustc 1.100.1, cargo 1.100.1. The 1.7 GiB target was removed after copying the binary to the path above.
- Build receipts: `toolchain.txt`, `revision.txt`, `cargo-fetch.log`, `cargo-build.log` (first failure), `cargo-build2.log` (second failure), `cargo-build3.log` (success), `binary.txt`, `target-size.txt`.

## Environment

- Hyper-V Gen2, UEFI, Secure Boot off, 10 vCPU, 16 GiB RAM, Default Switch, static MAC `00:15:5d:3a:7b:10`, guest `172.17.176.10/20`.
- Ubuntu 26.04.1 LTS, kernel `7.0.0-44-generic`, Xorg 21.1.22, Openbox 3.6.1, picom 12.5 (xrender), 1920×1080 at 96 dpi.
- DRM: `hyperv_drm` on card1, `simpledrm` on card0; no `/dev/dri/renderD*`.
- Audio: no ALSA card; HUD-only run, no capture or ASR.
- Image: Ubuntu 26.04 LTS cloudimg amd64 OVA build 20261129, 811,018,240 bytes, SHA-256 `f5a7f43c409a829ee962e2f0845ab70138980c517839c95e2a3599b9fde6ffbf`, converted to a 40 GiB dynamic VHDX.
- Full setup record and the cloud-init ordering repair: `environment.md`.

## Cell status (smoke only; do not promote)

| Cell | Status | Witness | Limit / return gate |
| --- | --- | --- | --- |
| C1 capture state | PART | idle HUD and workspace shown; no false recording state | recording, Stop tail, transcribing, progress and idle-again not run; needs ASR/QA transport |
| C2 waveform | not run | — | needs real audio or the QA meter; not available |
| C3 dot | PART | idle green dot 44×44; hover opens; leave collapses | tap, hold, drag and release-outside not run |
| C4 collapse | PART | 44→400→44 observed at 100% | no 8 ms width trace, no mid-flight reversal, no OS-animation comparison |
| C5 progress | not run | — | needs ASR/QA transport |
| C6 scale | not run | — | scale presets not exercised |
| C7 drag | not run | — | move grip not dragged |
| C8 edge resize | not run | — | eight handles not exercised |
| C9 keyboard | not run | — | Keyboard control button/shortcut not entered |
| C10 global shortcut | not run | — | app launched with `--no-shortcuts` |
| C11 tray | not run | — | app launched with `--no-tray` |
| C12 focus theft | PART | `WM_HINTS.input=False` observed; HUD show produced no app error | no external editor, caret or foreground-window witness |
| C13 fallback | not run | — | no forced HUD/tray/shortcut failure |

## Defects found at 26fd7ca

1. **Linux build break, `platform-actions/src/x11.rs`.** `activate_window` returns `io::Result<Activation>` and uses `Activation::Unavailable`/`Requested`, but the module does not import `crate::Activation`. `cargo build` stops with five `E0425`/`E0433` errors at lines 171, 181, 188, 207 and 223. The one-line test patch adds `use crate::Activation;`. Unpatched/patched SHA-256: `fd417278c9e3ec001d06d6ed0ca2ffc2c0583f29fc9f0787b8415fc0c25da750` / `6b1bb737d2c9ee4975b40267f6cf737e16577d31c84e1f8d2895aaebf14cf6b7`.
2. **Linux build break, `crates/iced-app/src/app/original.rs`.** Pinned `ashpd 0.11.1` no longer exposes `open_uri::OpenUriRequest`. The patch uses `OpenFileRequest`, whose `send_uri` and `response()` shape match the existing call. `E0432` at `original.rs:77`. Unpatched/patched SHA-256: `98becd94db8de0d0a91188c42e21616f01a5749e8e845ce203987b57319259ee` / `d1679406a86056d88a097e73d7669a21b15f50bd375b59980e1ebbf4badc47d3`.

Both defects are Linux-only and are invisible to the Windows release build. A Linux qualification of the exact revision is blocked until they are fixed in source. The smoke evidence is for **26fd7ca + two Linux test patches**, not exact `26fd7ca`.

The ALSA messages are an environment effect: the VM has no audio card. They are not evidence of a HUD defect.

## Storage

| Point | Host C: free | VHDX actual | Guest `/` used |
| --- | --- | --- | --- |
| Before image download | 62,318,551,040 B (58.04 GiB) | — | — |
| After VM disk creation | 55,791,349,760 B | 2,621,440,000 B | 2.6 GiB |
| After build | 49,400,385,536 B | 8,527,020,032 B | 6.2 GiB |
| After target removal, fstrim and `Optimize-VHD` | 50,330,112,000 B (46.87 GiB) | 7,453,278,208 B | 4.7 GiB |

`Optimize-VHD -Mode Full` ran with the VM stopped and saved 1,073,741,824 bytes. The 40 GiB virtual size is unchanged and the host retains more than 15 GiB free. The VM was restarted afterwards; Xorg, Openbox and picom are active, and the kept binary hash is unchanged.

## Wayland viability (unverified)

Direct Wayland was not attempted before the first milestone. The VM exposes `hyperv_drm` with a KMS card but no render node, so the likely paths are software rendering (llvmpipe/pixman) and, if a compositor cannot start on the KMS node, a nested compositor inside the X11 session. The available archive versions are GNOME Shell 50.1, Plasma 6.6.7 and sway 1.11; GNOME 50 matches the gate, while Plasma 6.6.7 is newer than the 6.4.5/6.5 gate and exact-version coverage would need a separate source. The next stage will install the desktops and record whether each starts on `hyperv_drm`, on a nested X11 compositor, or fails.

## Commands (abridged)

```text
curl -L -o ubuntu-26.04-server-cloudimg-amd64.ova https://cloud-images.ubuntu.com/releases/26.04/release/ubuntu-26.04-server-cloudimg-amd64.ova
sha256sum ubuntu-26.04-server-cloudimg-amd64.ova   # f5a7f43c...fde6ffbf
tar -xf ubuntu-26.04-server-cloudimg-amd64.ova
VBoxManage clonemedium disk ubuntu-resolute-26.04-cloudimg.vmdk utterlane-system.vhd --format VHD
Convert-VHD -Path utterlane-system.vhd -DestinationPath utterlane-system.vhdx -VHDType Dynamic
Resize-VHD -Path utterlane-system.vhdx -SizeBytes 40GB
New-VM -Name Utterlane-Linux-HUD -Generation 2 -MemoryStartupBytes 16GB -VHDPath ... -SwitchName "Default Switch"
# seed: pycdlib CIDATA ISO with user-data, meta-data, network-config; attach as DVD
# cloud-init repaired: chown -R hud:hud /home/hud; install session scripts; restart getty@tty1
cargo fetch --locked --manifest-path crates/iced-app/Cargo.toml
cargo build --locked --offline --manifest-path crates/iced-app/Cargo.toml
setsid env -u SSH_CONNECTION -u SSH_CLIENT -u SSH_TTY \
  /home/hud/bin-utterlane-26fd7ca --data-dir /home/hud/qa/workspace --no-tray --no-shortcuts
xdotool mousemove --window "$HUD" 22 22       # idle dot -> 400x40 hover
xdotool mousemove 100 500                     # leave -> 44x44
convert idle-hud.png -format '%[pixel:p{22,22}]' info:
```

## Evidence hashes

SHA-256, lowercase, over the exact bytes; the manifest itself is not hashed.

| File | SHA-256 | Bytes |
| --- | --- | ---: |
| `app.log` | `0a5bda844b0618fc824716c7110478301b6b187dd8fb082de2682d1c3de61c4d` | 4280 |
| `ashpd-open-file-request.patch` | `48f48df8320a604efc426dced5c63ca183e170c74182ea7e770bb0dbc5675538` | 612 |
| `binary.txt` | `3611209c20c131639b6c3725877367abd876b289ffbfde34fcf4d5008796c104` | 373 |
| `candidate.json` | `3f27dce253c53e3e33e7ce3b5f9e1f325b97e83b7235d5becd8d8fbfc8654904` | 3353 |
| `cargo-build.log` | `04d4065a9752c60a59d72679e066997db70ccbdfaf302a3cae6c530bcaa6b7e5` | 15972 |
| `cargo-build2.log` | `06138a9484db79ba412270d7337532a1769b1e14048625469221a01d22ffec55` | 1656 |
| `cargo-build3.log` | `fd174db36ff662486450cccf18c1f096976a0018a203a10d69d75b38b37faf35` | 849 |
| `cargo-fetch.log` | `dc313b12dbac94b85d0c3111ccbec7eecda51420b6ccbff621fcc15fa30b9da7` | 20783 |
| `collapsed-hud-xwininfo.txt` | `2d01f82968dbdaf1aab6557eb1d7a85c65aaba3e3406de25187c5eb84f9aaba9` | 597 |
| `collapsed-hud.png` | `a20294f8ce3ed0ae7bf244ff757247d16e2f93d5a0a2bd703448a87cf13af1ef` | 330 |
| `collapsed-root.png` | `1e720ae077c0411c83aa7ea7e966d3b85f0f0d8ba2cce3e4dd1ec493f28fd70e` | 85743 |
| `dot-color.txt` | `8756066fad99f883693c430676055ec2aad8b7debe38c29546bae1e67b310414` | 148 |
| `environment.md` | `b4d9245f13c6e637b3173c2a93c3fe64608985a8b83e8a8bbd27ba86ec57f0b7` | 9468 |
| `expanded-hud-xwininfo.txt` | `4de408e9a84d7a11643cf475d0601f1c9bb8bb34f6a3c0a3ccad04468ba6738c` | 597 |
| `expanded-hud.png` | `2460c7289fa792552d898a8adf06a9faa23a9eaff0446a976f5f78fa86de6888` | 4478 |
| `expanded-root.png` | `084656c8c5f5ed78713fcdbf3bb2c0b83f803d15e6565910224dacdabbe3a8f0` | 90156 |
| `idle-hud-props.txt` | `3e0e02b8c8f2e8d83aba1ef1d0f85a417b77ee07743179cde8cd023a495781e2` | 9513 |
| `idle-hud-xwininfo.txt` | `2d01f82968dbdaf1aab6557eb1d7a85c65aaba3e3406de25187c5eb84f9aaba9` | 597 |
| `idle-hud.png` | `a20294f8ce3ed0ae7bf244ff757247d16e2f93d5a0a2bd703448a87cf13af1ef` | 330 |
| `idle-root.png` | `2c2a2bb9307c5520b3aff24cbd87e257671a477f32c02ee9e4d4d955f92c1f1f` | 86807 |
| `launch.txt` | `da6bcd7266e49360ee3a07fdf4c684583ca62e8377e76d57c72c0d43c9471bce` | 908 |
| `revision.txt` | `edee7809c1e37852c13a6f79aa47502ed98c1c96552c9d79703c704ad33fed4c` | 133 |
| `root-tree.txt` | `4968759142f4126417f667d5c16f76b663b9e617ecf46929b5dfaacf751eb138` | 10335 |
| `summary.txt` | `ea33fcf44b7c1339bf4ba7e21cbd9eb322b5862537fc0663b1e26df136931f0f` | 4523 |
| `target-size.txt` | `d43bdc022d8630719b752bdd646c5409cb1297f7042edc7e204321b02d92e3be` | 38 |
| `toolchain.txt` | `940f6cdb109acbbfd92f19f62e12e02859869f1d57933f44196a313a823e784a` | 74 |
| `windows.txt` | `b055eee6af405328ac0b7c19cae73410f5f37c763acf9fd18e2917573c1b9f1a` | 16 |
| `x11-activation-import.patch` | `06f86e2ea7ac2aa6ff2bab130b039fb76713e9212122275622831dc62bc91f23` | 250 |
