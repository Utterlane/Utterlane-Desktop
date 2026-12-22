use super::{MacHudProgress, NSTextField};
use crate::ProgressBarStyle;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send, rc::Retained};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSFont, NSGradient, NSGraphicsContext, NSTextAlignment, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, ns_string};
use std::{
    cell::{Cell, RefCell},
    time::Instant,
};

pub(super) const HEIGHT: f64 = 28.;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Paint {
    fraction: Option<f64>,
    dark: bool,
    replay: bool,
    separate: bool,
    stale: bool,
    style: ProgressBarStyle,
}

struct TrackState {
    paint: Cell<Paint>,
    epoch: Instant,
}

define_class!(
    #[unsafe(super(NSView))]
    #[name = "UtterlaneHudDecodeProgress"]
    #[ivars = TrackState]
    struct Track;

    impl Track {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            let paint = self.ivars().paint.get();
            let mut bounds = self.bounds();
            if paint.separate {
                bounds.size.height = 6.;
            }
            let radius = bounds.size.height / 2.;
            let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius);
            let (background, colors) = if paint.dark {
                (0x202f47, [0x59448f, 0x2a4f85, 0x17647d])
            } else {
                (0xedf2fa, [0xc0b2ee, 0xa8c9f6, 0x8dd0ea])
            };
            rgb(background, 1.).setFill();
            shape.fill();

            let width = bounds.size.width * paint.fraction.unwrap_or(0.);
            if width <= 0. {
                return;
            }
            let fill = NSRect::new(bounds.origin, NSSize::new(width, bounds.size.height));
            NSGraphicsContext::saveGraphicsState_class();
            shape.addClip();
            NSBezierPath::bezierPathWithRect(fill).addClip();
            let colors = colors.map(|color| rgb(color, 1.));
            if paint.replay {
                rgb(if paint.dark { 0xD0B7FF } else { 0x7750BC }, 1.).setFill();
                NSBezierPath::fillRect(fill);
            } else if paint.style == ProgressBarStyle::Simplified {
                // The middle gradient color matches the solid HUD palette and keeps
                // inline AppKit labels readable in both appearances.
                rgb(if paint.dark { 0x2a4f85 } else { 0xa8c9f6 }, 1.).setFill();
                NSBezierPath::fillRect(fill);
            } else if let Some(gradient) = NSGradient::initWithColors(
                NSGradient::alloc(), &objc2_foundation::NSArray::from_retained_slice(&colors),
            ) {
                gradient.drawInRect_angle(bounds, 0.);
            } else {
                colors[1].setFill();
                NSBezierPath::fillRect(fill);
            }
            if paint.style == ProgressBarStyle::BarberPole
                && paint.fraction.is_some_and(|fraction| fraction > 0. && fraction < 1.)
            {
                let phase = if paint.stale {
                    0.
                } else {
                    (self.ivars().epoch.elapsed().as_secs_f64() / 1.85).fract() * 12.
                };
                let stripes = NSBezierPath::bezierPath();
                let mut x = phase - 24.;
                while x < width {
                    stripes.moveToPoint(NSPoint::new(x, 0.));
                    stripes.lineToPoint(NSPoint::new(x + 18., HEIGHT));
                    x += 12.;
                }
                stripes.setLineWidth(2.5);
                rgb(0xffffff, 0.16).setStroke();
                stripes.stroke();
            }
            NSGraphicsContext::restoreGraphicsState_class();
        }
    }
);

pub(super) fn rgb(hex: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift| f64::from((hex >> shift) & 255_u32) / 255.;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), alpha)
}

pub(super) struct Progress {
    track: Retained<Track>,
    title: Retained<NSTextField>,
    eta: Retained<NSTextField>,
    labels: RefCell<(String, String, String)>,
    active: Cell<bool>,
}

impl Progress {
    pub(super) fn new(mtm: MainThreadMarker, parent: &NSView) -> Self {
        let track: Retained<Track> = unsafe {
            msg_send![super(mtm.alloc::<Track>().set_ivars(TrackState {
                paint: Cell::default(),
                epoch: Instant::now(),
            })),
                initWithFrame: NSRect::ZERO]
        };
        let title = NSTextField::labelWithString(ns_string!("Transcribing"), mtm);
        let eta = NSTextField::labelWithString(ns_string!(""), mtm);
        eta.setAlignment(NSTextAlignment::Right);
        track.addSubview(&title);
        track.addSubview(&eta);
        track.setHidden(true);
        parent.addSubview(&track);
        Self {
            track,
            title,
            eta,
            labels: RefCell::default(),
            active: Cell::new(false),
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.active.get()
    }

    pub(super) fn separate(&self) -> bool {
        self.visible() && self.track.ivars().paint.get().separate
    }

    pub(super) fn show_track(&self, show: bool) {
        self.track.setHidden(!show);
    }

    pub(super) fn moving(&self) -> bool {
        let paint = self.track.ivars().paint.get();
        self.visible()
            && !self.track.isHidden()
            && !paint.stale
            && paint.style == ProgressBarStyle::BarberPole
            && paint
                .fraction
                .is_some_and(|fraction| fraction > 0. && fraction < 1.)
    }

    pub(super) fn frame(&self) {
        self.track.setNeedsDisplay(true);
    }

    pub(super) fn set(&self, fraction: Option<f64>, display: Option<&MacHudProgress<'_>>, dark: bool) {
        let labels = display.map(|progress| (progress.title, progress.normal_eta, progress.compact_eta));
        let active = labels.is_some();
        let changed_visibility = self.active.replace(active) != active;
        if !active && changed_visibility {
            self.show_track(false);
        }
        if let Some((title, normal, compact)) = labels {
            let paint = Paint {
                fraction, dark,
                replay: display.is_some_and(|progress| progress.replay),
                separate: display.is_some_and(|progress| progress.reason.is_some()),
                stale: display.is_some_and(|progress| progress.stale),
                style: display.map_or(ProgressBarStyle::BarberPole, |progress| progress.progress_style),
            };
            let previous = self.track.ivars().paint.replace(paint);
            if previous != paint || changed_visibility {
                self.track.setNeedsDisplay(true);
            }
            if previous.fraction != fraction || changed_visibility {
                unsafe {
                    super::utterlane_hud_progress_ax(&self.track, fraction.unwrap_or(-1.));
                }
            }
            let mut labels = self.labels.borrow_mut();
            if labels.0 != title || labels.1 != normal || labels.2 != compact
                || previous.dark != dark || previous.separate != paint.separate
                || changed_visibility
            {
                title.clone_into(&mut labels.0);
                normal.clone_into(&mut labels.1);
                compact.clone_into(&mut labels.2);
                drop(labels);
                self.layout_labels();
            }
        }
    }

    pub(super) fn set_frame(&self, frame: NSRect) {
        self.track.setFrame(frame);
        self.layout_labels();
    }

    fn layout_labels(&self) {
        let width = self.track.bounds().size.width;
        let narrow = width < 122.;
        let inset = if narrow { 4. } else { 8. };
        let title_width = if self.separate() { 32. } else if narrow { 54. } else { 94. };
        let text_color = rgb(
            if self.track.ivars().paint.get().dark {
                0xf6f8ff
            } else {
                0x142641
            },
            1.,
        );
        self.title.setTextColor(Some(&text_color));
        self.eta.setTextColor(Some(&text_color));
        self.title
            .setFont(Some(&NSFont::systemFontOfSize(if narrow {
                9.
            } else {
                12.
            })));
        self.eta.setFont(Some(&NSFont::systemFontOfSize(if narrow {
            9.
        } else {
            11.
        })));
        let labels = self.labels.borrow();
        self.title.setStringValue(&NSString::from_str(&labels.0));
        self.eta
            .setStringValue(&NSString::from_str(if width < 172. {
                &labels.2
            } else {
                &labels.1
            }));
        let lift = if self.separate() { 4. } else { 0. };
        self.title.setFrame(NSRect::new(
            NSPoint::new(inset, 5. + lift),
            NSSize::new(title_width, 18.),
        ));
        self.eta.setFrame(NSRect::new(
            NSPoint::new(inset + title_width, 4. + lift),
            NSSize::new((width - 2. * inset - title_width).max(0.), 18.),
        ));
    }
}
