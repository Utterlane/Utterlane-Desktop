//! Only the measured portion is painted over the track. Animation changes the stripes, never the measured boundary.
use super::{Message, finishing::Take, percentage};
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

const HEIGHT: f32 = 28.;
const STRIPE_TILE: f32 = 240.;
const STRIPE_PITCH: f32 = 12.;
const FRAME_TIME: Duration = Duration::from_millis(33);
static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
static STRIPES: LazyLock<svg::Handle> = LazyLock::new(|| {
    svg::Handle::from_memory(br#"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="28" viewBox="0 0 240 28"><defs><pattern id="stripe" width="12" height="28" patternUnits="userSpaceOnUse"><path d="M-17 28 1 0 M-5 28 13 0 M7 28 25 0" fill="none" stroke="white" stroke-width="2.5" opacity=".16"/></pattern></defs><rect width="240" height="28" fill="url(#stripe)"/></svg>"#.as_slice())
});

pub(super) fn view<'a>(take: &Take, bar_width: f32) -> Element<'a, Message> {
    let now = Instant::now();
    let compact = bar_width < 172.;
    let narrow = bar_width < 122.;
    let separate_track = take.reason().is_some();
    let fraction = take.fraction_at(now);
    let stale = take.estimate_unavailable_at(now);
    let track = Track { progress: fraction, replay: take.replay(), separate_track, animated: !stale };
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
        return container(column![labels, Element::new(track)].spacing(2))
            .padding([0, 3]).width(Fill).height(HEIGHT).align_y(Center)
            .style(|theme: &Theme| container::Style::default().color(theme.palette().text))
            .into();
    }
    stack![
        Element::new(track),
        container(labels)
            .width(Fill)
            .height(HEIGHT)
            .align_y(Center)
            .padding([0, if narrow { 3 } else { 8 }])
            .style(|theme: &Theme| container::Style::default().color(theme.palette().text)),
    ]
    .into()
}

struct Track {
    progress: Option<f64>,
    replay: bool,
    separate_track: bool,
    /// False while the shared tracker's remaining estimate is unavailable; the measured fill stays, motion stops.
    animated: bool,
}

impl Track {
    fn moving(&self) -> bool {
        self.animated && self.progress.is_some_and(|fraction| fraction > 0. && fraction < 1.)
    }

    fn height(&self) -> f32 {
        if self.separate_track { 6. } else { HEIGHT }
    }
}

impl Widget<Message, Theme, Renderer> for Track {
    fn size(&self) -> Size<Length> {
        Size::new(Fill, Length::Fixed(self.height()))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, Fill, self.height())
    }

    fn update(
        &mut self,
        _: &mut Tree,
        event: &iced::Event,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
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
        let dark = theme.extended_palette().is_dark;
        let (track, colors) = if dark {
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
            border: Border::default().rounded(self.height() / 2.),
            ..Default::default()
        };
        renderer.fill_quad(quad, track);
        let fraction = self.progress.unwrap_or(0.);
        let filled = Rectangle {
            width: bounds.width * fraction as f32,
            ..bounds
        };
        if filled.width <= 0. {
            return;
        }
        renderer.with_layer(filled, |renderer| {
            if self.replay {
                renderer.fill_quad(quad, crate::workspace::replay_violet(theme));
            } else {
                renderer.fill_quad(quad, gradient::Linear::new(Degrees(90.))
                    .add_stop(0., colors[0])
                    .add_stop(0.5, colors[1])
                    .add_stop(1., colors[2]));
            }
        });
        // Keep the pattern inside the rounded ends. The solid fill still occupies the entire measured width.
        let stripe_left = bounds.x + 5.;
        let stripe_right = (bounds.x + bounds.width - 5.).min(filled.x + filled.width);
        if stripe_right <= stripe_left {
            return;
        }
        let edge = if self.separate_track { 1. } else { 4. };
        let clip = Rectangle {
            x: stripe_left,
            y: bounds.y + edge,
            width: stripe_right - stripe_left,
            height: bounds.height - 2. * edge,
        };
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
                    Rectangle::new(Point::new(x, bounds.y), Size::new(STRIPE_TILE, HEIGHT)),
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

    #[test]
    fn painted_fill_ends_at_measured_boundary_in_both_themes() {
        for dark in [false, true] {
            let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            let size = Size::new(200., HEIGHT);
            let bounds = Rectangle::with_size(size);
            let mut render = |progress| {
                let mut track = Track { progress, replay: false, separate_track: false, animated: true };
                let mut tree = Tree::new(&track as &dyn Widget<Message, Theme, Renderer>);
                let node =
                    track.layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
                use iced::advanced::renderer::Renderer as _;
                renderer.reset(bounds);
                track.draw(
                    &tree,
                    &mut renderer,
                    &super::super::theme(dark),
                    &renderer::Style::default(),
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &bounds,
                );
                renderer.screenshot(Size::new(200, 28), 1., Color::TRANSPARENT)
            };
            let empty = render(None);
            let quarter = render(Some(0.25));
            let full = render(Some(1.));
            let pixel = |x: usize| (14 * 200 + x) * 4;
            assert_ne!(&quarter[pixel(48)..pixel(49)], &empty[pixel(48)..pixel(49)]);
            assert_eq!(
                &quarter[pixel(50)..pixel(198)],
                &empty[pixel(50)..pixel(198)]
            );
            assert_ne!(
                &full[pixel(198)..pixel(199)],
                &empty[pixel(198)..pixel(199)]
            );
            let has_stripe = (18..34).any(|x| {
                let stripe_column = (7..21).map(|y| quarter[(y * 200 + x) * 4]);
                let (low, high) = stripe_column.fold((u8::MAX, u8::MIN), |(low, high), pixel| {
                    (low.min(pixel), high.max(pixel))
                });
                high > low + 5
            });
            assert!(has_stripe, "the measured fill has visible soft stripes");
            // The far corner stays transparent even when the gradient reaches the whole track.
            assert_eq!(full[(200 - 1) * 4 + 3], 0);
        }
    }

    #[test]
    fn replay_uses_blue_harmony_violet_only_in_the_measured_fill() {
        for (dark, violet) in [(false, [119, 80, 188]), (true, [208, 183, 255])] {
            let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            let theme = super::super::theme(dark);
            let size = Size::new(100., 6.);
            let bounds = Rectangle::with_size(size);
            let mut track = Track { progress: Some(0.5), replay: true, separate_track: true, animated: true };
            let mut tree = Tree::new(&track as &dyn Widget<Message, Theme, Renderer>);
            let node = track.layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
            track.draw(&tree, &mut renderer, &theme, &renderer::Style::default(),
                Layout::new(&node), mouse::Cursor::Unavailable, &bounds);
            let pixels = renderer.screenshot(Size::new(100, 6), 1., Color::WHITE);
            // The first row is outside the stripe inset and the rounded ends.
            assert_eq!(pixels[20 * 4..20 * 4 + 3], violet);
            assert_ne!(pixels[70 * 4..70 * 4 + 3], violet);
        }
    }

    #[test]
    fn both_inline_labels_paint_at_the_minimum_waveform_width() {
        let mut finishing = super::super::Finishing::default();
        finishing.start("fixture".into(), String::new());
        let now = Instant::now();
        for (completed, elapsed) in [(0, 0), (1, 0), (2, 4), (4, 12)] {
            finishing.progress(
                "fixture",
                local_asr::DecodeProgress {
                    completed,
                    total: 4,
                },
                now + Duration::from_secs(elapsed),
            );
            let mut ui = view(finishing.visible(false).unwrap(), 100.);
            let mut tree = Tree::new(ui.as_widget());
            let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            let size = Size::new(100., HEIGHT);
            let bounds = Rectangle::with_size(size);
            let layout = ui.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, size),
            );
            ui.as_widget().draw(
                &tree,
                &mut renderer,
                &super::super::theme(false),
                &renderer::Style::default(),
                Layout::new(&layout),
                mouse::Cursor::Unavailable,
                &bounds,
            );
            let pixels = renderer.screenshot(Size::new(200, 56), 2., Color::WHITE);
            for (left, right) in [(5, 90), (124, 194)] {
                let ink = (18..39).any(|y| (left..right).any(|x| pixels[(y * 200 + x) * 4] < 80));
                assert!(
                    ink,
                    "text must remain on both sides of the compact progress track"
                );
            }
        }
    }

    #[test]
    fn only_active_measured_stripes_request_redraws() {
        let now = Instant::now();
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let size = Size::new(200., HEIGHT);
        for (progress, redraw) in [
            (None, false),
            (Some(0.), false),
            (Some(0.4), true),
            (Some(1.), false),
        ] {
            let mut track = Track { progress, replay: false, separate_track: false, animated: true };
            let mut tree = Tree::new(&track as &dyn Widget<Message, Theme, Renderer>);
            let node = track.layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            track.update(
                &mut tree,
                &iced::Event::Window(window::Event::RedrawRequested(now)),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut clipboard::Null,
                &mut shell,
                &Rectangle::with_size(size),
            );
            assert_eq!(
                shell.redraw_request(),
                if redraw {
                    (now + FRAME_TIME).into()
                } else {
                    RedrawRequest::Wait
                }
            );
            assert!(messages.is_empty());
        }
        // A stale estimate keeps its measured fill but must not schedule animation frames or redraws.
        let mut track = Track { progress: Some(0.4), replay: false, separate_track: false, animated: false };
        assert!(!track.moving());
        let mut tree = Tree::new(&track as &dyn Widget<Message, Theme, Renderer>);
        let node = track.layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        track.update(
            &mut tree,
            &iced::Event::Window(window::Event::RedrawRequested(now)),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &renderer,
            &mut clipboard::Null,
            &mut shell,
            &Rectangle::with_size(size),
        );
        assert_eq!(shell.redraw_request(), RedrawRequest::Wait);
        assert!(messages.is_empty());
    }

    #[test]
    fn stale_finalization_hud_shows_estimate_unavailable_without_animation() {
        use utterlane_desktop::finalization::{
            SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
        };
        let start = Instant::now() - Duration::from_secs(8);
        let mut finishing = super::super::Finishing::default();
        finishing.begin_at("fixture".into(), String::new(), None, start);
        finishing.speech(
            "fixture",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::UnsafeJoin,
                    frames: 1_000,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            start,
        );
        finishing.speech(
            "fixture",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder { completed: 1, total: 4 },
            },
            start + Duration::from_secs(2),
        );
        let take = finishing.visible(false).unwrap();
        assert!(take.estimate_unavailable_at(Instant::now()));
        let ui = view(take, 200.);
        let words = crate::surfaces::surface_words(ui);
        assert!(words.iter().any(|word| word == "Estimate unavailable"), "{words:?}");
        assert!(words.iter().all(|word| !word.starts_with('≈')), "{words:?}");
        assert!(
            words.iter().any(|word| word == "25%"),
            "the measured percentage remains visible: {words:?}"
        );
    }
}
