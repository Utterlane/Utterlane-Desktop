# Animated pill switch for Pre-normalize

**Intent.** The Pre-normalize to 16 kHz setting should read as a physical two-state control, not an instant colour swap. The maintainer chose the Gradient Sweep track with the On/Off text from Squash & State; the squash itself is not included.

**Chosen design.** A custom Iced widget, 52 × 26 device-independent pixels, used in Settings → Advanced beside the unchanged label and information icon.

- **Off.** A muted track with a 1 px control outline, a 20 px light knob at the left with a 1 px border, and a muted **Off** label at the right.
- **On.** A violet-to-blue linear gradient across the track, the knob at the right in the on-primary colour, and an **On** label at the left in the on-primary colour.
- **Transition.** 180 ms ease-out for the knob's 26 px travel; the gradient fades in while the state labels crossfade. Frames are requested only while the knob is moving.
- **Reduced motion.** When the operating system disables client-area animation, the switch jumps directly to the new state.
- **Input.** A pointer release inside the switch publishes the existing capture-preference request; keyboard Enter and Space keep working through the existing `keyboard_choice` wrapper around the switch and label. A disabled switch is shown at 55% opacity and ignores input.
- **Drawing limit.** Only rounded quads, borders, solid and alpha fills, a linear gradient, and text are used. There is no blur, drop shadow, or CSS-only composition.

**Approaches considered.** Classic Pill (current colours, 1 px elevation), Outlined Rail (paper track and solid knob), Gradient Sweep (violet-to-blue gradient), Squash & State (stretching knob and inline state text). The chosen design combines the Gradient Sweep track with the state text. The built-in Iced `toggler` cannot animate; a view-level animation would rebuild and repaint the whole Settings pane every frame, so a custom widget is the smallest correct implementation. The previous instant switch was rejected because it does not meet the request.

**Constraints.** Iced 0.14 and Tiny-Skia; no new dependency; both Blue Harmony themes; the preference message, label, and tooltip stay unchanged; the model catalog is not touched.

**Acceptance.** Unit tests for the animation settling and redraw scheduling, pointer activation, disabled behaviour, and distinct off/on/mid rendering; the full Iced suite; the existing Advanced GUI journey in both themes, including keyboard activation, persistence, and the tooltip; still frames of the off and on states.

**Left to the builder.** Exact colour interpolation values, text metrics, and the focus-ring relationship.

**Decision record.** The maintainer selected the Gradient Sweep track with the On/Off text after reviewing the four live mockups on 2026-12-03.
