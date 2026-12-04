# W7 implementation gates

The [accepted design](README.md) and [W5 contract](../../TODO.md#shared-app--renderer-contract-proposed-v1-for-w5w7) govern the renderer. The current authorized milestone is an installable component source candidate with portable lifecycle proof. The first native VM run remains an acceptance gate, not a condition for writing the code.

- [ ] Package lifecycle: implement explicit-root package install, enable, disable, reload and uninstall; test with an inert component in a temporary directory, including replacement/refusal behavior.
- [ ] Implement the host: use the wire format of the W6 shared endpoint; bind to one verified process/unique owner via an inherited socket, consume latest state/frame, and release the surface on lost admission. Keep the synthetic QML entry point and exercise the shared presentation tests.
- [ ] Verify the staged source, document the build and runtime commands, list unrun native checks in W7, and commit locally. The Desktop controller and portal owners remain responsible for the app-side publisher, launcher and shortcut bindings.

**Ruling:** Use W6's `uuas` Open, token-only directed Changed, typed ReportView and optional Close, taking the exact wire field names from W6 commit `0a6e227`. The original W7 table proposed another binding of the same accepted semantics; retaining it would force the app to choose a KDE dialect.
