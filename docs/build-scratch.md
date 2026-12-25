# Desktop build scratch

Use the local batch workflow below for developer and QA builds that can materially grow a Cargo target. Its purpose is to keep worktree disposal independent of build storage, make space pressure visible before a build starts, and retain the exact bytes that passed acceptance.

## Design and verification plan

The four approved controls share one batch receipt. Use Python's standard library, as with the existing Desktop staging tools, so the same entry point works from PowerShell and from Linux/macOS shells. A global Cargo target or an existing warm directory would be simpler to point at, but neither establishes ownership or protects concurrent worktrees from stale or overwritten outputs. Separate shell implementations would duplicate the filesystem checks. The wrapper manages only its own newly registered targets; it does not migrate or adopt existing caches.

1. Exercise lane selection, low-space refusal and volume sampling with a synthetic Cargo process. Verify that Cargo receives `--locked --offline`, both output paths point outside the checkout, and a distinct worktree or feature choice yields a distinct lane.
2. Exercise promotion with a synthetic executable and acceptance receipt. Check both exact copies, the recorded paths and hashes, mismatch refusal, and repeat promotion without overwrite.
3. Exercise checked close on fixture targets. Confirm that a valid external pin survives removal, an in-target pin prevents removal, and an unverified consumer, missing or tampered pin, substituted target, nested checkout or unsafe filesystem entry leaves the target intact. Exercise intentional retention and an idle, unpinned warm repeat.

## Operating defaults

- Scratch is project-scoped and outside every registered checkout. A lane is specific to the checkout, effective toolchain, exact Cargo invocation (including feature, profile and target arguments), and an optional variant name for native inputs or local configuration. Changing these inputs selects another lane. Continue using the existing Cargo dependency cache. A target remains warm only while a batch is deliberately retained; never reuse an accepted executable's outstanding source path as a build target.
- The default reserve is **5 GiB**. A new lane requires an explicit peak seed from a comparable measured run, or a conservative documented estimate when no comparable peak exists. Keep the highest observed volume draw and the supplied floor for subsequent admissions. Use the same private scratch root for concurrent jobs; its coordinator allows only one admitted Cargo run at a time. Other tools or separate roots on that volume can still consume space.
- The release store is outside scratch and source checkouts. Promotion uses an independently approved executable SHA-256, preserves the acceptance receipt verbatim, records both retained paths and digests, and never overwrites a retained release. A copy does not retire a path-bound consumer.
- Closing is a checked, explicit operation. Keep receipts and required evidence outside the target; list exact protected files and their SHA-256 digests. Confirm that all readers and writers are stopped or excluded and that the pin list is complete before authorizing removal. Keep a target only with a documented reason. A missing proof, changed identity or interrupted operation is unresolved and does not authorize removal.

## Run a batch

Run from the checkout root with Git, an installed Rust toolchain, cached Cargo dependencies, and Python 3.11 or later. Use `python` in PowerShell and `python3` on Linux/macOS. Cargo receives `--locked --offline`; the wrapper still trusts the checkout, build scripts, toolchain, tests and local configuration. It is not a network sandbox for arbitrary child processes. Use `--toolchain` to select an already installed rustup toolchain. The lane fingerprints Cargo config files and requires an explicit peak if the config selects an unverified compiler or includes other files. Use `--variant` for native inputs or toolchain shims that change independently of those files. Use `build`, `check` or `test`; pass local manifest paths and keep output-routing or other CLI config overrides out of managed runs.

```powershell
# Example seed for a dry run only. Replace it with a comparable measured peak for production admission.
$peak = 8GB
python -B scripts/build_scratch.py run --dry-run --peak-bytes $peak -- build --release --manifest-path crates/iced-app/Cargo.toml
python -B scripts/build_scratch.py run --peak-bytes $peak -- build --release --manifest-path crates/iced-app/Cargo.toml
```

```sh
# Use the same admission rule on Linux/macOS.
peak=$((8 * 1024 * 1024 * 1024))
python3 -B scripts/build_scratch.py run --dry-run --peak-bytes "$peak" -- build --release --manifest-path crates/iced-app/Cargo.toml
python3 -B scripts/build_scratch.py run --peak-bytes "$peak" -- build --release --manifest-path crates/iced-app/Cargo.toml
```

A dry run allocates nothing. A real run prints its receipt path to stderr before launching Cargo, then returns JSON with the absolute `target`, `receipt`, exit status and space measurements. The target contains Cargo's intermediate and final outputs and the child `TEMP`/`TMP`/`TMPDIR`. The receipt lives beside it. The threshold is inclusive (`free >= peak + reserve`); `--reserve-bytes` overrides the default when an approved host budget requires it. Subsequent runs with the same lane may omit `--peak-bytes`. The observed high-water mark is the starting free space minus the minimum sampled free space on the actual volume, sampled once a second and at exit. Short peaks can fall between samples, and other disk activity can mask or inflate the result. A quiet warm repeat does not lower the existing peak budget. Account separately for shared dependency caches, tools that write outside the target, and release-store copies.

By default on Windows, the roots are `%LOCALAPPDATA%\UtterlaneDesktop\build-scratch` and `%LOCALAPPDATA%\UtterlaneDesktop\release-store`. On Linux they are `utterlane-desktop/build-scratch` under `$XDG_CACHE_HOME` (or `~/.cache`) and `utterlane-desktop/release-store` under `$XDG_DATA_HOME` (or `~/.local/share`). On macOS they are `~/Library/Caches/UtterlaneDesktop/build-scratch` and `~/Library/Application Support/UtterlaneDesktop/release-store`. Use global `--scratch` and `--store` options **before** the subcommand to select separate, private local roots. Use the same roots for `run`, `promote` and `close`. When a shorter Windows scratch path is required, keep the explicit lane root directly under `%TEMP%` (for example `%TEMP%\u`); a nested folder or drive mapping can still push long link inputs past the 260-character limit (`LNK1104`, recorded in `COMMON_PITFALLS.md`). The wrapper refuses a scratch or store path directly at a drive or filesystem root. The lock coordinates runs under one scratch root; raw Cargo and separate roots do not participate. Do not configure this workflow to take ownership of an old shared target.

## Promote accepted bytes and close

After acceptance, use its independently recorded executable digest. The version and platform identify the candidate; the digest separates distinct accepted bytes. The JSON result names the exact stored executable, verbatim acceptance receipt, both hashes, and the promotion receipt. Repeating the same promotion verifies its existing entry. A managed batch that supplied the executable or acceptance receipt records the promotion receipt's digest and blocks teardown if promotion is incomplete or changed.

```powershell
python -B scripts/build_scratch.py promote 0.29.5 windows-x64 $exe $acceptanceReceipt --sha256 $approvedDigest
python -B scripts/build_scratch.py close $batchReceipt --pin $evidencePath $evidenceDigest --confirm-safe
```

For Linux/macOS, substitute `python3`, a platform label such as `linux-x64` or `macos-arm64`, and quote the path variables (`"$exe"`, `"$acceptanceReceipt"`, `"$batchReceipt"`, `"$evidencePath"`). Omit `--pin` when there are no additional retained files; repeat it for each exact path and SHA-256. For a promotion made from an external staging location, add `--release PATH_TO_PROMOTION_JSON RECEIPT_SHA256` to `close`, using the `receipt` and `receipt_sha256` returned at promotion. Log the owner, reason and review date for ongoing consumers in the acceptance evidence or in the retention reason.

`--confirm-safe` authorizes removal of the exact registered target only. Use it after stopping or excluding outside consumers and filesystem changes (including mounts) for the entire check and removal, reviewing the full chain of required path-bound evidence, and saving required files outside the target. The target is detached into a private, unique quarantine path and rechecked before deleting its contents. For a live or intentionally warm batch, use `close RECEIPT --keep "reason, owner and review date"`; include in-target pins if their exact paths are still needed. `run --resume RECEIPT --confirm-safe -- <same Cargo invocation>` can reuse an idle, intentionally retained target when it has no redirects, in-target pins or accepted release. Use the same lane inputs (including toolchain and variant). An accepted batch never resumes in place.

If close reports `unresolved`, the receipt gives the reason and any quarantine path. Restore missing or changed pins from verified copies before retrying. An in-target pin keeps its path protected; retiring or migrating it requires a separately reviewed retention decision. If `writer.json` remains after interruption, the tool cannot prove Cargo and its descendants exited. Reconcile the exact receipt and writer lifecycle under a separately authorized maintenance window. A partially removed or replaced target is never blindly retried. `clean` covers the registered Cargo target; signed packages, logs, receipts, and shared caches have their own retention lifecycles.

## Verify the tooling

Run `python -B tests/test_build_scratch.py` (or `python3 -B tests/test_build_scratch.py`). It uses separately created fixture checkouts and targets, a synthetic Cargo process, controlled free-space readings and synthetic release bytes. The dry run above separately exercises the real volume probe. The tests neither compile the Desktop application nor modify the real build and release stores.
