# Touch-friendly floating controls

A quick click or tap on the idle dot starts the selected recording mode as soon as the pointer is released inside the dot. A deliberate hold of at least one second opens the controls and allows the same pointer to move them. A mouse hover opens the controls after one continuous second. Hover never starts recording. Releasing outside, losing a finger, or moving beyond normal touch jitter before a quick release does not start recording.

Use the existing non-activating HUD window and its ordinary recording action. Keep the approved keyboard route for revealing and navigating the controls, the configured Start prerequisites, and authoritative feedback for capture state. Give the dot a larger hit area at ordinary zoom while keeping the visible idle indicator compact. Windows currently has this dot; macOS uses the existing expanded AppKit panel and Linux has no qualified non-activating HUD.

The dot grows into the rounded panel around the saved control-bar center and the contents appear as room becomes available; closing reverses that transition. Use a short easing curve, preserve the current presentation when a transition reverses, and honor **Settings → Floating controls → Animate HUD expansion** (on by default) and OS reduced motion. Neither starting recording nor reaching the final controls depends on animation; idle does not request animation frames.

The existing single native window is preferable to a separate touch overlay: it keeps non-activating behavior, screen clamping, focus and placement under one owner. A permanently full-sized transparent window would avoid animated native resizing but would intercept interactions with the application behind the dot.
