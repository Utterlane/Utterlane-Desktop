//! One shared progress-bar module for every Iced progress indicator. The measured fill always ends
//! at the clamped progress boundary; animation only moves the Barber pole stripes and stops when
//! the estimate is unavailable or stale.
use crate::app::Message;
use crate::app::hud::{Take, percentage};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, renderer, svg, widget::Tree};
use iced::widget::{column, container, row, stack, text};
use iced::{
    Border, Center, Degrees, Element, Fill, Length, Point, Rectangle, Renderer, Size, Theme, color,
    gradient, mouse, window,
};
use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

pub(crate) use hud_core::ProgressBarStyle;

const STRIPE_TILE: f32 = 240.;
const STRIPE_PITCH: f32 = 12.;
const FRAME_TIME: Duration = Duration::from_millis(33);
static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
static STRIPES: LazyLock<svg::Handle> = LazyLock::new(|| {
    svg::Handle::from_memory(br#"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="28" viewBox="0 0 240 28"><defs><pattern id="stripe" width="12" height="28" patternUnits="userSpaceOnUse"><path d="M-17 28 1 0 M-5 28 13 0 M7 28 25 0" fill="none" stroke="white" stroke-width="2.5" opacity=".16"/></pattern></defs><rect width="240" height="28" fill="url(#stripe)"/></svg>"#.as_slice())
});

pub(crate) fn style_hint(style: ProgressBarStyle) -> &'static str {
    match style {
        ProgressBarStyle::BarberPole => {
            "Barber pole fills progress bars with the animated striped gradient used by floating controls."
        }
        ProgressBarStyle::Simplified => {
            "Simplified fills progress bars with one plain solid color and no moving stripes."
        }
    }
}

/// Shared progress track for every app surface. `fraction` is clamped to 0..=1; non-finite and
/// negative values draw an empty measured fill. `animated` disables only stripe motion while
/// preserving the measured fill, as when a finalization estimate is stale.
pub(crate) fn bar<'a, M: 'a>(
    style: ProgressBarStyle,
    fraction: Option<f64>,
    height: f32,
    replay: bool,
    animated: bool,
) -> Element<'a, M> {
    bar_element(style, fraction, height, replay, animated, false)
}

fn bar_element<'a, M: 'a>(
    style: ProgressBarStyle,
    fraction: Option<f64>,
    height: f32,
    replay: bool,
    animated: bool,
    inline_labels: bool,
) -> Element<'a, M> {
    Element::new(Bar {
        progress: fraction,
        height: height.max(1.),
        style,
        replay,
        animated,
        inline_labels,
    })
}

/// HUD finalization layout: labels stay readable over the rich track, and a replay reason sits in
/// a wrapping row with a separate measured track below. The shared [`bar`] owns all styling.
pub(crate) fn hud_finishing<'a>(
    take: &Take,
    bar_width: f32,
    style: ProgressBarStyle,
) -> Element<'a, Message> {
    let now = Instant::now();
    let compact = bar_width < 172.;
    let narrow = bar_width < 122.;
    let separate_track = take.reason().is_some();
    let fraction = take.fraction_at(now);
    let stale = take.estimate_unavailable_at(now);
    let track = bar_element(
        style,
        fraction,
        if separate_track { 6. } else { 28. },
        take.replay(),
        !stale,
        !separate_track,
    );
    let label = if separate_track {
        format!("{}%", percentage(fraction.unwrap_or(0.0)))
    } else {
        take.title().into()
    };
    let labels = row![
        text(label)
            .size(if narrow { 9 } else { 12 })
            .wrapping(text::Wrapping::None),
        text(take.measurement_at(now, compact))
            .size(if narrow { 9 } else { 11 })
            .wrapping(text::Wrapping::None)
            .width(Fill)
            .align_x(iced::alignment::Horizontal::Right),
    ]
    .spacing(if narrow { 2 } else { 4 })
    .align_y(Center);
    if separate_track {
        return container(column![labels, track].spacing(2))
            .padding([0, 3])
            .width(Fill)
            .height(28.)
            .align_y(Center)
            .style(|theme: &Theme| container::Style::default().color(theme.palette().text))
            .into();
    }
    stack![
        track,
        container(labels)
            .width(Fill)
            .height(28.)
            .align_y(Center)
            .padding([0, if narrow { 3 } else { 8 }])
            .style(|theme: &Theme| container::Style::default().color(theme.palette().text)),
    ]
    .into()
}

#[cfg(test)]
pub(crate) fn hud_finishing_background<'a>(
    take: &Take,
    style: ProgressBarStyle,
) -> Element<'a, Message> {
    let now = Instant::now();
    let stale = take.estimate_unavailable_at(now);
    bar_element(
        style,
        take.fraction_at(now),
        28.,
        take.replay(),
        !stale,
        true,
    )
}

#[derive(Clone, Copy)]
struct Bar {
    progress: Option<f64>,
    height: f32,
    style: ProgressBarStyle,
    replay: bool,
    animated: bool,
    inline_labels: bool,
}

impl Bar {
    fn fraction(&self) -> f32 {
        self.progress
            .filter(|value| value.is_finite())
            .unwrap_or(0.)
            .clamp(0., 1.) as f32
    }

    fn moving(&self) -> bool {
        self.style == ProgressBarStyle::BarberPole
            && self.animated
            && self.fraction() > 0.
            && self.fraction() < 1.
    }
}

impl<M> Widget<M, Theme, Renderer> for Bar {
    fn size(&self) -> Size<Length> {
        Size::new(Fill, Length::Fixed(self.height))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, Fill, self.height)
    }

    fn update(
        &mut self,
        _: &mut Tree,
        event: &iced::Event,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        _: &Rectangle,
    ) {
        if let iced::Event::Window(window::Event::RedrawRequested(now)) = event
            && self.moving()
        {
            shell.request_redraw_at(*now + FRAME_TIME);
        }
    }

    fn draw(
        &self,
        _: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
        use iced::advanced::{renderer::Renderer as _, svg::Renderer as _};
        let bounds = layout.bounds();
        if bounds.width <= 0. || bounds.height <= 0. {
            return;
        }
        let dark = theme.extended_palette().is_dark;
        let (track_color, colors) = if dark {
            (
                color!(0x202f47),
                [color!(0x59448f), color!(0x2a4f85), color!(0x17647d)],
            )
        } else {
            (
                color!(0xedf2fa),
                [color!(0xc0b2ee), color!(0xa8c9f6), color!(0x8dd0ea)],
            )
        };
        let quad = renderer::Quad {
            bounds,
            border: Border::default().rounded(bounds.height / 2.),
            ..Default::default()
        };
        renderer.fill_quad(quad, track_color);
        let filled = Rectangle {
            width: bounds.width * self.fraction(),
            ..bounds
        };
        if filled.width <= 0. {
            return;
        }
        renderer.with_layer(filled, |renderer| {
            if self.replay {
                renderer.fill_quad(quad, crate::workspace::replay_violet(theme));
            } else if self.style == ProgressBarStyle::Simplified {
                // Solid fill for ordinary bars uses the theme primary; inline HUD labels need
                // the gradient's mid-fill luminance so theme ink keeps strong contrast in both schemes.
                let fill = if self.inline_labels {
                    colors[1]
                } else {
                    theme.extended_palette().primary.base.color
                };
                renderer.fill_quad(quad, fill);
            } else {
                renderer.fill_quad(
                    quad,
                    gradient::Linear::new(Degrees(90.))
                        .add_stop(0., colors[0])
                        .add_stop(0.5, colors[1])
                        .add_stop(1., colors[2]),
                );
            }
        });
        if self.style != ProgressBarStyle::BarberPole {
            return;
        }
        // Keep the pattern inside the rounded ends. The solid fill still occupies the entire measured width.
        let edge = (bounds.height / 7.).round().clamp(1., 4.);
        let inset_x = (bounds.height * (5. / 28.)).round().clamp(1., 5.);
        let stripe_left = bounds.x + inset_x;
        let stripe_right = (bounds.x + bounds.width - inset_x).min(filled.x + filled.width);
        if stripe_right <= stripe_left {
            return;
        }
        let clip = Rectangle {
            x: stripe_left,
            y: bounds.y + edge,
            width: stripe_right - stripe_left,
            height: (bounds.height - 2. * edge).max(0.),
        };
        if clip.height <= 0. {
            return;
        }
        let phase = if self.moving() {
            (EPOCH.elapsed().as_secs_f32() / 1.85).fract() * STRIPE_PITCH
        } else {
            0.
        };
        let mut x = bounds.x + phase - STRIPE_PITCH;
        renderer.with_layer(clip, |renderer| {
            while x < stripe_right {
                renderer.draw_svg(
                    svg::Svg::new(STRIPES.clone()),
                    Rectangle::new(
                        Point::new(x, bounds.y),
                        Size::new(STRIPE_TILE, bounds.height),
                    ),
                    clip,
                );
                x += STRIPE_TILE;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::{clipboard, renderer::Headless};
    use iced::{Color, Font, Pixels, window::RedrawRequest};
    use std::path::PathBuf;

    fn render_mode(
        style: ProgressBarStyle,
        progress: Option<f64>,
        height: f32,
        replay: bool,
        animated: bool,
        dark: bool,
        inline_labels: bool,
    ) -> Vec<u8> {
        let size = Size::new(200., height);
        let bounds = Rectangle::with_size(size);
        let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let mut element = bar_element::<()>(
            style,
            progress,
            height,
            replay,
            animated,
            inline_labels,
        );
        let mut tree = Tree::new(element.as_widget());
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, size),
        );
        use iced::advanced::renderer::Renderer as _;
        renderer.reset(bounds);
        element.as_widget().draw(
            &tree,
            &mut renderer,
            &crate::workspace::theme(dark),
            &renderer::Style::default(),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &bounds,
        );
        renderer.screenshot(Size::new(200, height.ceil() as u32), 1., Color::TRANSPARENT)
    }

    fn render(
        style: ProgressBarStyle,
        progress: Option<f64>,
        height: f32,
        replay: bool,
        animated: bool,
        dark: bool,
    ) -> Vec<u8> {
        render_mode(
            style,
            progress,
            height,
            replay,
            animated,
            dark,
            false,
        )
    }

    fn contrast_ratio(foreground: [u8; 4], background: [u8; 4]) -> f64 {
        fn luminance(color: [u8; 4]) -> f64 {
            let channel = |value: u8| {
                let value = f64::from(value) / 255.;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(color[0])
                + 0.7152 * channel(color[1])
                + 0.0722 * channel(color[2])
        }
        let first = luminance(foreground);
        let second = luminance(background);
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }

    fn pixel(pixels: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let index = (y * width + x) * 4;
        [
            pixels[index],
            pixels[index + 1],
            pixels[index + 2],
            pixels[index + 3],
        ]
    }

    fn has_stripe(pixels: &[u8], x: usize, rows: std::ops::Range<usize>) -> bool {
        let (low, high) = rows.fold((u8::MAX, u8::MIN), |(low, high), y| {
            let column = pixel(pixels, 200, x, y);
            (
                low.min(column[0]).min(column[1]).min(column[2]),
                high.max(column[0]).max(column[1]).max(column[2]),
            )
        });
        high > low + 5
    }

    #[test]
    fn measured_fill_ends_at_the_progress_boundary_in_both_styles_and_themes() {
        for style in ProgressBarStyle::ALL {
            for dark in [false, true] {
                let empty = render(style, None, 28., false, true, dark);
                let quarter = render(style, Some(0.25), 28., false, true, dark);
                let full = render(style, Some(1.), 28., false, true, dark);
                let at = |pixels: &[u8], x: usize| pixel(pixels, 200, x, 14);
                assert_ne!(at(&quarter, 48), at(&empty, 48), "{style:?} dark={dark}");
                for x in 50..198 {
                    assert_eq!(
                        at(&quarter, x),
                        at(&empty, x),
                        "{style:?} dark={dark} x={x}"
                    );
                }
                assert_ne!(at(&full, 198), at(&empty, 198), "{style:?} dark={dark}");
                // Clamping and non-finite values never overflow or shrink with negative widths.
                assert_eq!(render(style, Some(-0.4), 28., false, true, dark), empty);
                assert_eq!(render(style, Some(f64::NAN), 28., false, true, dark), empty);
                assert_eq!(render(style, Some(1.4), 28., false, true, dark), full);
                // The rounded far corner stays transparent even when the gradient reaches the whole track.
                assert_eq!(full[(200 - 1) * 4 + 3], 0);
            }
        }
    }

    #[test]
    fn barber_pole_and_simplified_render_distinct_fills_in_both_themes() {
        for dark in [false, true] {
            let rich = render(
                ProgressBarStyle::BarberPole,
                Some(0.6),
                28.,
                false,
                true,
                dark,
            );
            let plain = render(
                ProgressBarStyle::Simplified,
                Some(0.6),
                28.,
                false,
                true,
                dark,
            );
            assert_ne!(
                pixel(&rich, 200, 60, 14),
                pixel(&plain, 200, 60, 14),
                "styles must be visually distinct in dark={dark}"
            );
            let expected = if dark {
                [0xa4, 0xc7, 0xff, 255]
            } else {
                [0x15, 0x5e, 0xcc, 255]
            };
            assert_eq!(pixel(&plain, 200, 20, 14), expected);
            assert!(
                has_stripe(&rich, 24, 7..21),
                "Barber pole keeps its soft stripes in dark={dark}"
            );
            let right = (0.7 * 200.) as usize;
            assert_eq!(
                pixel(&rich, 200, right, 14),
                pixel(&plain, 200, right, 14),
                "both styles use the same track outside the measured fill"
            );
        }
    }

    #[test]
    fn simplified_inline_hud_fill_matches_gradient_luminance_for_readable_labels() {
        for dark in [false, true] {
            let theme = crate::workspace::theme(dark);
            let expected_fill = if dark {
                [0x2a, 0x4f, 0x85, 255]
            } else {
                [0xa8, 0xc9, 0xf6, 255]
            };
            let primary = if dark {
                [0xa4, 0xc7, 0xff, 255]
            } else {
                [0x15, 0x5e, 0xcc, 255]
            };
            let inline = render_mode(
                ProgressBarStyle::Simplified,
                Some(1.),
                28.,
                false,
                false,
                dark,
                true,
            );
            let plain = render_mode(
                ProgressBarStyle::Simplified,
                Some(1.),
                28.,
                false,
                false,
                dark,
                false,
            );
            assert_eq!(pixel(&inline, 200, 100, 14), expected_fill);
            assert_eq!(pixel(&plain, 200, 100, 14), primary);
            for x in [30, 60, 100, 140, 170] {
                assert_eq!(
                    pixel(&inline, 200, x, 14),
                    expected_fill,
                    "Simplified is a solid fill with no stripes"
                );
            }
            let text = theme.palette().text.into_rgba8();
            assert!(
                contrast_ratio(expected_fill, text) >= 4.5,
                "inline HUD fill contrast in dark={dark}: {}",
                contrast_ratio(expected_fill, text)
            );
            assert!(
                contrast_ratio(expected_fill, text) > contrast_ratio(primary, text),
                "HUD simplified fill must improve contrast over primary in dark={dark}"
            );
        }
    }

    #[test]
    fn replay_uses_blue_harmony_violet_only_in_the_measured_fill_for_both_styles() {
        for style in ProgressBarStyle::ALL {
            for (dark, violet) in [(false, [119, 80, 188, 255]), (true, [208, 183, 255, 255])] {
                let pixels = render(style, Some(0.5), 6., true, true, dark);
                // The first row is outside the stripe inset and the rounded ends.
                assert_eq!(pixel(&pixels, 200, 20, 0), violet, "{style:?} dark={dark}");
                assert_ne!(pixel(&pixels, 200, 140, 2), violet, "{style:?} dark={dark}");
                if style == ProgressBarStyle::BarberPole {
                    assert!(
                        has_stripe(&pixels, 34, 1..5),
                        "replay keeps Barber pole stripes"
                    );
                }
            }
        }
    }

    #[test]
    fn only_active_barber_pole_fill_schedules_stripes_and_simplified_or_stale_never_does() {
        let now = Instant::now();
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let size = Size::new(200., 28.);
        let redraw = |style, progress, animated| {
            let mut bar = Bar {
                progress,
                height: 28.,
                style,
                replay: false,
                animated,
                inline_labels: false,
            };
            let mut tree = Tree::new(&bar as &dyn Widget<(), Theme, Renderer>);
            let node = <Bar as Widget<(), Theme, Renderer>>::layout(
                &mut bar,
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, size),
            );
            let mut messages: Vec<()> = Vec::new();
            let mut shell = Shell::new(&mut messages);
            <Bar as Widget<(), Theme, Renderer>>::update(
                &mut bar,
                &mut tree,
                &iced::Event::Window(window::Event::RedrawRequested(now)),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut clipboard::Null,
                &mut shell,
                &Rectangle::with_size(size),
            );
            let request = shell.redraw_request();
            drop(shell);
            assert!(messages.is_empty());
            request
        };
        for (progress, expected) in [
            (None, false),
            (Some(0.), false),
            (Some(0.4), true),
            (Some(1.), false),
        ] {
            let request = redraw(ProgressBarStyle::BarberPole, progress, true);
            assert_eq!(
                request,
                if expected {
                    (now + FRAME_TIME).into()
                } else {
                    RedrawRequest::Wait
                }
            );
        }
        // The simplified fill never animates or requests redraws.
        assert_eq!(
            redraw(ProgressBarStyle::Simplified, Some(0.4), true),
            RedrawRequest::Wait
        );
        // A stale estimate keeps its measured fill but must not schedule animation frames or redraws.
        let stale = Bar {
            progress: Some(0.4),
            height: 28.,
            style: ProgressBarStyle::BarberPole,
            replay: false,
            animated: false,
            inline_labels: false,
        };
        assert!(!stale.moving());
        let empty = render(
            ProgressBarStyle::BarberPole,
            Some(0.4),
            28.,
            false,
            false,
            false,
        );
        assert_ne!(
            pixel(&empty, 200, 48, 14),
            pixel(
                &render(ProgressBarStyle::BarberPole, None, 28., false, false, false),
                200,
                48,
                14
            )
        );
        assert_eq!(
            redraw(ProgressBarStyle::BarberPole, Some(0.4), false),
            RedrawRequest::Wait
        );
    }

    fn source(path: &str) -> String {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(root.join("src").join(path)).unwrap()
    }

    fn rust_sources(directory: &std::path::Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_sources(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }

    #[test]
    fn every_progress_site_uses_the_shared_module() {
        assert!(source("app/hud/view.rs").contains("crate::progress::hud_finishing"));
        for site in [
            "surfaces.rs",
            "surfaces/library.rs",
            "workspace/statistics.rs",
            "preferences/view.rs",
            "workspace/guide.rs",
        ] {
            assert!(
                source(site).contains("crate::progress::bar"),
                "{site} must draw through the shared progress module"
            );
        }
        let mut files = Vec::new();
        rust_sources(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        for file in files {
            let relative = file
                .strip_prefix(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src"))
                .unwrap();
            if relative == std::path::Path::new("progress.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(
                !text.contains("iced::widget::progress_bar"),
                "{} must not import Iced's separate progress_bar widget",
                relative.display()
            );
            for line in text.lines() {
                let code = line.split("//").next().unwrap_or("");
                let stripped = code.replace("progress_bar_style", "");
                assert!(
                    !stripped.contains("progress_bar") && !stripped.contains("progress_bar("),
                    "{} must call crate::progress instead of a local progress bar: {line}",
                    relative.display()
                );
            }
        }
        assert!(
            !PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src/app/hud/progress_bar.rs")
                .exists(),
            "the retired HUD-only styling module must stay removed"
        );
    }
}
