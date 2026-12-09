//! One idempotent operation for making the floating controls visible and keeping
//! their surface above ordinary application windows.
//!
//! The platform adapters answer two questions: what surface exists now, and how to
//! ask the desktop to show or raise it. This module owns the sequence so Home, the
//! tray, the global command paths, the idle dot and every internal re-show behave
//! the same. It also owns the fallback to a fresh surface when a platform cannot
//! re-assert the top-most band on the existing one.

/// What the platform can tell about the HUD's position in the window stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopMost {
    /// The surface is currently in the top-most band.
    Asserted,
    /// The surface exists and is visible but is not in the top-most band.
    NotAsserted,
    /// The platform exposes no cheap, reliable query for the band.
    Unknown,
}

/// The surface state a platform adapter reports before the ensure operation runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// There is no live surface; create one.
    Missing,
    /// A surface exists but is hidden; show it.
    Hidden,
    /// A surface exists and is visible; raise or re-assert it.
    Visible(TopMost),
}

/// What the ensure operation did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ensure {
    Created,
    Shown,
    Reasserted,
    Recreated,
}

/// A failure that the caller must handle. `RecreateUnavailable` means the adapter
/// cannot replace its own surface and the owner must close and reopen it while
/// preserving the HUD state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnsureError<E> {
    Surface(E),
    RecreateUnavailable,
    StillHidden,
    StillNotTopMost,
}

/// The narrow platform boundary used by [`ensure_visible_on_top`].
pub trait HudSurface {
    type Error;

    fn presence(&mut self) -> Result<Presence, Self::Error>;
    /// Show a hidden surface or raise an already visible one, setting top-most
    /// where the platform supports it.
    fn show_top_most(&mut self) -> Result<(), Self::Error>;
    /// Raise an already visible surface to the front of the top-most band.
    fn reassert_top_most(&mut self) -> Result<(), Self::Error>;
    /// Replace the surface with a new one whose top-most state is set at creation.
    /// The owner must preserve position, scale, expansion and live content.
    fn recreate_top_most(&mut self) -> Result<(), Self::Error>;
}

/// Show or raise the HUD exactly once, in the same order for every entry point.
///
/// A visible-but-not-top-most surface is re-asserted first. If the platform cannot
/// re-assert, the caller-owned recreation path runs; that is the only reliable
/// fallback for a window manager that refuses to raise an existing window.
pub fn ensure_visible_on_top<S: HudSurface>(
    surface: &mut S,
) -> Result<Ensure, EnsureError<S::Error>> {
    let before = surface.presence().map_err(EnsureError::Surface)?;
    match before {
        Presence::Missing => {
            surface.show_top_most().map_err(EnsureError::Surface)?;
            Ok(Ensure::Created)
        }
        Presence::Hidden => {
            surface.show_top_most().map_err(EnsureError::Surface)?;
            Ok(Ensure::Shown)
        }
        Presence::Visible(TopMost::Asserted | TopMost::Unknown) => {
            // Even an asserted surface can sit behind another top-most window. An
            // explicit show raises it to the front of its band without activating.
            surface.reassert_top_most().map_err(EnsureError::Surface)?;
            Ok(Ensure::Reasserted)
        }
        Presence::Visible(TopMost::NotAsserted) => {
            if surface.reassert_top_most().is_err() {
                surface
                    .recreate_top_most()
                    .map_err(|_| EnsureError::RecreateUnavailable)?;
                return verify_recreated(surface);
            }
            match surface.presence().map_err(EnsureError::Surface)? {
                // The platform cannot query the band, so the successful re-assert
                // call is the contract; its next safety audit verifies the effect.
                Presence::Visible(TopMost::Asserted | TopMost::Unknown) => {
                    Ok(Ensure::Reasserted)
                }
                Presence::Visible(TopMost::NotAsserted) | Presence::Hidden | Presence::Missing => {
                    surface
                        .recreate_top_most()
                        .map_err(|_| EnsureError::RecreateUnavailable)?;
                    verify_recreated(surface)
                }
            }
        }
    }
}

fn verify_recreated<S: HudSurface>(surface: &mut S) -> Result<Ensure, EnsureError<S::Error>> {
    match surface.presence().map_err(EnsureError::Surface)? {
        Presence::Visible(TopMost::Asserted | TopMost::Unknown) => Ok(Ensure::Recreated),
        Presence::Visible(TopMost::NotAsserted) => Err(EnsureError::StillNotTopMost),
        Presence::Hidden | Presence::Missing => Err(EnsureError::StillHidden),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Reassert {
        Works,
        Refuses,
        Ignored,
    }

    struct Fake {
        presence: Presence,
        reassert: Reassert,
        calls: Vec<&'static str>,
        content: Vec<&'static str>,
        recreated_content: Vec<&'static str>,
    }

    impl Fake {
        fn new(presence: Presence) -> Self {
            Self {
                presence,
                reassert: Reassert::Works,
                calls: Vec::new(),
                content: vec!["take-7", "expanded", "anchor-120x340"],
                recreated_content: Vec::new(),
            }
        }
    }

    impl HudSurface for Fake {
        type Error = &'static str;

        fn presence(&mut self) -> Result<Presence, Self::Error> {
            Ok(self.presence)
        }

        fn show_top_most(&mut self) -> Result<(), Self::Error> {
            self.calls.push("show");
            self.presence = Presence::Visible(TopMost::Asserted);
            Ok(())
        }

        fn reassert_top_most(&mut self) -> Result<(), Self::Error> {
            self.calls.push("reassert");
            match self.reassert {
                Reassert::Works => self.presence = Presence::Visible(TopMost::Asserted),
                Reassert::Refuses => return Err("refused"),
                Reassert::Ignored => {}
            }
            Ok(())
        }

        fn recreate_top_most(&mut self) -> Result<(), Self::Error> {
            self.calls.push("recreate");
            self.recreated_content = self.content.clone();
            self.presence = Presence::Visible(TopMost::Asserted);
            Ok(())
        }
    }

    #[test]
    fn a_missing_surface_is_created_and_a_hidden_one_is_shown() {
        let mut missing = Fake::new(Presence::Missing);
        assert_eq!(ensure_visible_on_top(&mut missing), Ok(Ensure::Created));
        assert_eq!(missing.calls, ["show"]);

        let mut hidden = Fake::new(Presence::Hidden);
        assert_eq!(ensure_visible_on_top(&mut hidden), Ok(Ensure::Shown));
        assert_eq!(hidden.calls, ["show"]);
    }

    #[test]
    fn a_visible_surface_is_raised_without_recreating_it() {
        let mut visible = Fake::new(Presence::Visible(TopMost::Asserted));
        assert_eq!(ensure_visible_on_top(&mut visible), Ok(Ensure::Reasserted));
        assert_eq!(visible.calls, ["reassert"]);
        assert!(visible.recreated_content.is_empty());
    }

    #[test]
    fn a_visible_but_not_top_most_surface_is_reasserted_when_the_platform_can() {
        let mut lost = Fake::new(Presence::Visible(TopMost::NotAsserted));
        assert_eq!(ensure_visible_on_top(&mut lost), Ok(Ensure::Reasserted));
        assert_eq!(lost.calls, ["reassert"]);
        assert!(lost.recreated_content.is_empty());
        assert_eq!(lost.presence, Presence::Visible(TopMost::Asserted));
    }

    #[test]
    fn a_refused_reassert_recreates_and_preserves_the_hud_state() {
        for refusal in [Reassert::Refuses, Reassert::Ignored] {
            let mut lost = Fake::new(Presence::Visible(TopMost::NotAsserted));
            lost.reassert = refusal;
            assert_eq!(ensure_visible_on_top(&mut lost), Ok(Ensure::Recreated));
            assert!(lost.calls.contains(&"recreate"));
            assert_eq!(lost.recreated_content, lost.content);
            assert_eq!(lost.presence, Presence::Visible(TopMost::Asserted));
        }
    }

    #[test]
    fn an_owner_that_cannot_recreate_reports_the_fallback_requirement() {
        struct NoRecreate(Fake);
        impl HudSurface for NoRecreate {
            type Error = &'static str;
            fn presence(&mut self) -> Result<Presence, Self::Error> {
                self.0.presence()
            }
            fn show_top_most(&mut self) -> Result<(), Self::Error> {
                self.0.show_top_most()
            }
            fn reassert_top_most(&mut self) -> Result<(), Self::Error> {
                self.0.reassert_top_most()
            }
            fn recreate_top_most(&mut self) -> Result<(), Self::Error> {
                Err("owner must recreate")
            }
        }
        let mut lost = NoRecreate(Fake::new(Presence::Visible(TopMost::NotAsserted)));
        lost.0.reassert = Reassert::Ignored;
        assert_eq!(
            ensure_visible_on_top(&mut lost),
            Err(EnsureError::RecreateUnavailable)
        );
    }
}
