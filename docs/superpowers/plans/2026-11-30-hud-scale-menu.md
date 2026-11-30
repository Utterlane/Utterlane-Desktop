# HUD Scale Menu Implementation Plan

> **For agentic workers:** Use `executing-plans` and track the checks below.

**Goal:** Change HUD magnification by one preset from the move-grip context menu.

**Architecture:** Derive adjacent presets from the saved UI preference. Iced and AppKit expose the same two actions and use the existing save route.

**Tech stack:** Rust, Iced, AppKit via objc2.

**Spec:** [HUD scale menu](../specs/2026-11-30-hud-scale-menu-design.md).

## Review focus

The actual grip must respond to right-click without dispatching a drag or a capture command. Keep Stop reachable with the menu open; clamp geometry near work-area edges. The next step comes from the saved preset even if a small monitor constrains the rendered scale.

- [x] Add regression checks for the grip routing, adjacent unequal presets, persisted choice, and both endpoints. The baseline grip test failed on the missing right-click action.
- [x] Add the Iced context menu, shared preset step, and corresponding macOS contextual menu. Reuse normal HUD geometry and preference persistence.
- [x] Verify the Iced and platform suites, the isolated Windows launch journey, and menu input with the actual Iced view. Record remaining native checks in `TODO.md`: the private desktop did not sustain pointer input for the menu, and the macOS adapter received a host-side type check only.
