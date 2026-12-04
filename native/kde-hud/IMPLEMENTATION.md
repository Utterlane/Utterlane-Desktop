# W7 implementation gates

The [accepted design](README.md) and [W5 contract](../../TODO.md#shared-app--renderer-contract-proposed-v1-for-w5w7) govern the renderer. The current authorized milestone is an installable component source candidate with portable lifecycle proof. The first native VM run remains an acceptance gate, not a condition for writing the code.

- [x] Package lifecycle: explicit-root install, enable, disable, reload and uninstall. Use inert bytes in temporary directories, including replacement and integrity refusal.
- [x] Implement the host: use the W6 wire format; pin the app's unique owner via the inherited socket and broker credentials, consume latest state/frame, and release the surface on lost admission. Preserve the QML rehearsal and add a real local-bus synthetic publisher for later native testing.
- [x] Document build and runtime commands and defer unrun native checks in W7. The Desktop controller and portal owners remain responsible for the app-side publisher, launcher and shortcut bindings.

**Ruling:** Use W6's `uuas` Open, token-only directed Changed, typed ReportView and optional Close, taking the exact wire field names from W6 commit `0a6e227`. The original W7 table proposed another binding of the same accepted semantics; retaining it would force the app to choose a KDE dialect.

**Ruling:** Keep the test publisher separate from the component payload. Portable lifecycle proof uses dummy files; only an authorized VM can verify the exact native package, its input region and key focus. Do not let a Windows failure to compile a Linux host turn into an app platform gate.

**Review:** Normalize Qt sequence values at the presentation boundary and allow explicit Disable to revoke a malformed marker; both regressions failed before the fix. In the native host, read marker files without following links or blocking on non-regular files, shut down for compositor close/surface loss, and retry one failed view report after a fresh read. Native execution is still required to prove these host paths and to detect an ignored input mask or wrong Wayland role; the first VM gate tests those before ordinary interaction.
