use super::NSTextField;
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
    animate: bool,
}

define_class!(
    #[unsafe(super(NSView))]
    #[name = "UtterlaneHudDecodeProgress"]
    #[ivars = (Cell<Paint>, Instant)]
    struct Track;

    impl Track {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            let paint = self.ivars().0.get();
            let bounds = self.bounds();
            let radius = HEIGHT / 2.;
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
            if let Some(gradient) = NSGradient::initWithColors(
                NSGradient::alloc(), &objc2_foundation::NSArray::from_retained_slice(&colors),
            ) {
                gradient.drawInRect_angle(bounds, 0.);
            } else {
                colors[1].setFill();
                NSBezierPath::fillRect(fill);
            }
            let phase = if paint.animate {
                (self.ivars().1.elapsed().as_secs_f64() / 1.85).fract() * 12.
            } else {
                0.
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
            NSGraphicsContext::restoreGraphicsState_class();
        }
    }
);

fn rgb(hex: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift| f64::from((hex >> shift) & 255_u32) / 255.;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), alpha)
}

pub(super) struct Progress {
    track: Retained<Track>,
    title: Retained<NSTextField>,
    eta: Retained<NSTextField>,
    labels: RefCell<(String, String)>,
}

impl Progress {
    pub(super) fn new(mtm: MainThreadMarker, parent: &NSView) -> Self {
        let track: Retained<Track> = unsafe {
            msg_send![super(mtm.alloc::<Track>().set_ivars((Cell::default(), Instant::now()))),
                initWithFrame: NSRect::ZERO]
        };
        let title = NSTextField::labelWithString(ns_string!("Transcribing"), mtm);
        let eta = NSTextField::labelWithString(ns_string!(""), mtm);
        eta.setAlignment(NSTextAlignment(2)); // NSTextAlignmentRight
        track.addSubview(&title);
        track.addSubview(&eta);
        track.setHidden(true);
        parent.addSubview(&track);
        Self {
            track,
            title,
            eta,
            labels: RefCell::default(),
        }
    }

    pub(super) fn visible(&self) -> bool {
        !self.track.isHidden()
    }

    pub(super) fn animating(&self) -> bool {
        self.visible() && self.track.ivars().0.get().animate
    }

    pub(super) fn redraw(&self) {
        if self.animating() {
            self.track.setNeedsDisplay(true);
        }
    }

    pub(super) fn set(
        &self,
        fraction: Option<f64>,
        labels: Option<(&str, &str)>,
        dark: bool,
        motion: bool,
    ) {
        self.track.setHidden(labels.is_none());
        if let Some((normal, compact)) = labels {
            let paint = Paint {
                fraction,
                dark,
                animate: motion && fraction.is_some_and(|value| value > 0. && value < 1.),
            };
            if self.track.ivars().0.replace(paint) != paint {
                self.track.setNeedsDisplay(true);
            }
            let mut labels = self.labels.borrow_mut();
            normal.clone_into(&mut labels.0);
            compact.clone_into(&mut labels.1);
            drop(labels);
            self.layout_labels();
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
        let title_width = if narrow { 54. } else { 76. };
        let text_color = rgb(
            if self.track.ivars().0.get().dark {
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
        self.eta
            .setStringValue(&NSString::from_str(if width < 172. {
                &labels.1
            } else {
                &labels.0
            }));
        self.title.setFrame(NSRect::new(
            NSPoint::new(inset, 5.),
            NSSize::new(title_width, 18.),
        ));
        self.eta.setFrame(NSRect::new(
            NSPoint::new(inset + title_width, 4.),
            NSSize::new((width - 2. * inset - title_width).max(0.), 18.),
        ));
    }
}
