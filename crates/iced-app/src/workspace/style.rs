use iced::theme::{Palette, palette};
use iced::widget::{button, container};
use iced::{Background, Border, Color, Font, Theme, color, font};
use std::sync::LazyLock;

#[derive(Clone, Copy)]
pub(super) struct Colors {
    pub dark: bool,
    pub bg: Color,
    pub paper: Color,
    pub ink: Color,
    pub muted: Color,
    pub blue: Color,
    pub on_primary: Color,
    pub tint: Color,
    pub on_tint: Color,
    pub line: Color,
    pub outline: Color,
    pub violet: Color,
    pub warning: Color,
    pub recording: Color,
    pub on_recording: Color,
    pub local: Color,
}

impl Colors {
    pub fn new(dark: bool) -> Self {
        let pair = |light, night| if dark { night } else { light };
        Self {
            dark,
            bg: pair(color!(0xF1F5FB), color!(0x0E1727)),
            paper: pair(Color::WHITE, color!(0x182438)),
            ink: pair(color!(0x15263F), color!(0xE9EFFC)),
            muted: pair(color!(0x617088), color!(0xADBAD0)),
            blue: pair(color!(0x155ECC), color!(0xA4C7FF)),
            on_primary: pair(Color::WHITE, color!(0x082957)),
            tint: pair(color!(0xEAF1FF), color!(0x233954)),
            on_tint: pair(color!(0x233E61), color!(0xD6E5FF)),
            line: pair(color!(0xE5EAF3), color!(0x29374D)),
            outline: pair(color!(0x748198), color!(0x8393AA)),
            violet: pair(color!(0x7750BC), color!(0xD0B7FF)),
            warning: pair(color!(0x8A4B0B), color!(0xFFBF7A)),
            recording: pair(color!(0xB3261E), color!(0xF2B8B5)),
            on_recording: pair(Color::WHITE, color!(0x48120F)),
            local: pair(color!(0x31896A), color!(0x72D9AC)),
        }
    }
}

pub(crate) fn replay_violet(theme: &Theme) -> Color {
    Colors::new(theme.extended_palette().is_dark).violet
}

/// Also usable as the host window theme so third-party Iced controls share the workspace accents.
pub fn theme(dark: bool) -> Theme {
    fn make(dark: bool) -> Theme {
        let c = Colors::new(dark);
        let palette = Palette {
            background: c.bg,
            text: c.ink,
            primary: c.blue,
            success: c.local,
            warning: c.warning,
            danger: c.recording,
        };
        Theme::custom_with_fn(
            if dark {
                "Blue Harmony Dark"
            } else {
                "Blue Harmony Light"
            },
            palette,
            |base| {
                let mut ext = palette::Extended::generate(base);
                let pair = |color, text| palette::Pair { color, text };
                ext.primary.base = pair(c.blue, c.on_primary);
                ext.primary.weak = pair(c.tint, c.on_tint);
                ext.secondary.base = pair(c.paper, c.ink);
                ext.secondary.strong = pair(c.tint, c.on_tint);
                ext.background.weakest = pair(c.paper, c.ink);
                ext.background.strong = pair(c.outline, c.ink);
                ext.danger.base = pair(c.recording, c.on_recording);
                ext.is_dark = dark;
                ext
            },
        )
    }
    static LIGHT: LazyLock<Theme> = LazyLock::new(|| make(false));
    static DARK: LazyLock<Theme> = LazyLock::new(|| make(true));
    if dark { DARK.clone() } else { LIGHT.clone() }
}

pub(super) fn semibold() -> Font {
    Font {
        weight: font::Weight::Semibold,
        ..Font::DEFAULT
    }
}

pub(super) fn border(color: Color, radius: f32, width: f32) -> Border {
    Border {
        color,
        width,
        radius: radius.into(),
    }
}

pub(super) fn surface(
    bg: Color,
    ink: Color,
    edge: Color,
    radius: f32,
    width: f32,
) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(bg.into()),
        text_color: Some(ink),
        border: border(edge, radius, width),
        ..Default::default()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Look {
    Nav(bool),
    List,
    Mode(bool),
    Command,
    Link,
    Primary,
    Danger,
    Record(bool),
}

pub(crate) const BUTTON_PADDING: [f32; 2] = [9., 13.];
pub(crate) const BUTTON_PADDING_SLIM: [f32; 2] = [6., 10.];

impl Look {
    pub(crate) fn style(self) -> impl Fn(&Theme, button::Status) -> button::Style {
        move |theme, status| {
            let c = Colors::new(theme.extended_palette().is_dark);
            let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let (mut bg, mut ink, mut edge, radius) = match self {
                Self::Nav(true) => (c.tint, c.blue, c.outline, 8.),
                Self::Nav(false) => (
                    if hovered { c.bg } else { Color::TRANSPARENT },
                    c.ink,
                    Color::TRANSPARENT,
                    8.,
                ),
                Self::List => (
                    if hovered { c.tint } else { c.paper },
                    if hovered { c.on_tint } else { c.ink },
                    Color::TRANSPARENT,
                    8.,
                ),
                Self::Mode(selected) => (
                    if selected { c.tint } else { c.paper },
                    if selected { c.on_tint } else { c.ink },
                    if selected || hovered {
                        c.blue
                    } else {
                        c.outline
                    },
                    11.,
                ),
                Self::Command => (
                    if hovered { c.tint } else { c.paper },
                    if hovered { c.on_tint } else { c.ink },
                    if hovered { c.blue } else { c.outline },
                    8.,
                ),
                Self::Link => (
                    if hovered { c.tint } else { Color::TRANSPARENT },
                    c.blue,
                    Color::TRANSPARENT,
                    6.,
                ),
                Self::Primary => (c.blue, c.on_primary, c.blue, 8.),
                Self::Danger => (c.recording, c.on_recording, c.recording, 8.),
                Self::Record(false) => (
                    if hovered {
                        color!(0xEAF1FF)
                    } else {
                        Color::WHITE
                    },
                    color!(0x082957),
                    Color::WHITE,
                    9.,
                ),
                Self::Record(true) => (c.recording, c.on_recording, c.recording, 9.),
            };
            if status == button::Status::Disabled {
                bg.a *= 0.55;
                ink.a *= 0.55;
                edge.a *= 0.55;
            }
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: ink,
                border: border(edge, radius, 1.),
                ..Default::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_button_variants_follow_blue_harmony() {
        for dark in [false, true] {
            let palette = theme(dark);
            let colors = Colors::new(dark);
            let command = Look::Command.style()(&palette, button::Status::Active);
            assert_eq!(command.background, Some(Background::Color(colors.paper)));
            assert_eq!(command.text_color, colors.ink);
            assert_eq!(command.border.color, colors.outline);
            assert_eq!(command.border.width, 1.);
            assert_eq!(command.border.radius, 8.0.into());

            let primary = Look::Primary.style()(&palette, button::Status::Active);
            assert_eq!(primary.background, Some(Background::Color(colors.blue)));
            assert_eq!(primary.text_color, colors.on_primary);

            let danger = Look::Danger.style()(&palette, button::Status::Active);
            assert_eq!(danger.background, Some(Background::Color(colors.recording)));
            assert_eq!(danger.text_color, colors.on_recording);
        }
    }
}
