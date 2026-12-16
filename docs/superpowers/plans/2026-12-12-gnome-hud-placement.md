# GNOME HUD Placement Implementation Plan

> **For agentic workers:** Use `executing-plans` for inline work and `test-driven-development` for the real packaged renderer regression.

**Goal:** Replace GNOME's release-dependent grip drag with explicit Pick up, Place and Cancel while the editor keeps keyboard focus.

**Architecture:** Keep tentative geometry separate from the committed Shell-local anchor and monitor. Sample default-seat coordinates only while placing, reuse work-area clamping and hold the panel open through its existing report; the bounded Place/Cancel controls are real actor hit targets.

**Tech stack:** GNOME Shell GJS, Clutter/St, GLib, existing v1 publisher; Node 24 and Python package tests.

**Spec:** Maintainer-approved “How should the GNOME HUD grip move?” decision; historical alternatives and focus failure in [the native HUD handoff](../../wrap-ups/handoffs/linux-native-hud.md#gnome-grip-decision-for-the-next-course-review). Keep the pre-existing grip for Pick up and Place; preserve the browser mockup.

## Global constraints

- No Shell grabs, input forwarding, screen-sized reactive actors or idle polling. Preserve 115 ms hover, idle-dot tap/hold, Record/Stop, resize, keyboard and Shell stacking.
- Fresh primary grip down is the explicit placement action; its button-up never changes position. No physical mouse release ownership is asserted. Keep Cancel reachable at a clamp, and cancel on Hide, detach or disable.
- Base `69eb6be162eb4f10aa650d79aaa69f2e1e24b76f`; one local source commit; Desktop patch and integration belong to the lead. GNOME extension revision 1 and D-Bus v1 stay; app must embed the exact packaged renderer bytes.
- Source/test cap 40 active minutes; next course check within 25 active minutes of resumed work (sooner at a blocker). Do not book the guest or start material Cargo before Windows handoff clearance and measured admission; no install, acquisition, publication or cleanup outside the approved fixture lifecycle.

## Review focus

- Release-only, alternate-device and stale deliveries cannot place.
- The pointer can reach both actions on the moving panel, including after clamp and large movement.
- Hide, detach and disable tear down the sampler without changing the saved anchor, capture or external focus.
- Keyboard arrows and scale menu keep their existing meaning; Stop remains independent.
- Node actor stubs cannot prove native picking, modal ordering or editor input; keep those claims on the exact GNOME 50.1 Wayland app/ZIP pair.

## Task 1 · Ship the GNOME placement source candidate

- [x] Extend `native/gnome-hud/lifecycle.test.mjs` at the real packaged `Hud` actor bindings. Assert one grip press shows Place and Cancel without changing geometry; motion past the controls previews a clamped position; button-up orders and non-primary input never place; a fresh primary action commits; Cancel, Hide, detach and destroy restore or preserve the previous anchor. Check no Record, unchanged editor focus at the Shell seam and stopped sampling.
- [x] Run `python -B native/gnome-hud/package.test.py`; expect the package lifecycle to fail at visible placement after the first actual grip press on the old renderer.
- [x] Implement placement in `native/gnome-hud/utterlane-hud@utterlane.github.io/hud.js` using a separate preview anchor and one active sampling source. Reuse monitor selection and clamping; keep both buttons reachable when clamped by pausing movement over their shared band. Document the exception in the design kit, native guide and W6 handoff/ledger.
- [x] Run Node protocol and Python package suites; verify same-source Rust package matching against a synthetic pinned publisher. Record exact renderer/test ZIP digests in the handoff.
- [ ] Native 50.1, conditional: exact rebuilt app and paired ZIP, both themes, editor marker saved during active placement, Confirm/Cancel, clamp, collapse/115 ms reopen/no Record, and an overlapping Shell popup. Leave GNOME 46/48/full 50 matrix separate.
- [x] Audit scope and commit one Conventional Commit. The [handoff](../../wrap-ups/handoffs/linux-native-hud.md#gnome-grip-placement-candidate--2026-12-12) records the independent source review, review-fix regressions and exact next review target.

### Exact-branch review correction

- [x] Preserve `94ea403e4403b5d87a6ad3b721810dbe4639026b`. Start the successor from the same freshly verified live base and carry the original placement changes without a separate commit.
- [x] Reproduce the inert Place signal and missing Cancel traversal in the installed ZIP fixture. Exercise real renderer bindings through modeled St Return/Space, direct activation, and pointer-release `clicked` deliveries.
- [x] Reuse the stock activation, filtering current Clutter event provenance; keep Cancel in the visible and operable focus cycle. Return a focused Cancel to the grip before unmapping, and keep the keyboard visit alive across a stale collapse frame. Verify first Escape cancels and the second releases the visit without explicitly focusing the editor.
- [x] Re-run the portable package/protocol/publisher checks, repin the successor, and deliver it as one functional commit. Hold native execution until the lead acknowledges the exact reviewed candidate and coordinated admission.
