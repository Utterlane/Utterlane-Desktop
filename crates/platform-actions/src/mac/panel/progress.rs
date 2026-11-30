use super::NSTextField;
use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send,
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSFont, NSGradient, NSGraphicsContext, NSTextAlignment, NSView,
    NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSOperationQueue, NSPoint, NSRect, NSSize, NSString,
    NSTimer, ns_string,
};
use std::{
    cell::{Cell, RefCell},
    ptr::NonNull,
    time::Instant,
};

pub(super) const HEIGHT: f64 = 28.;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Paint {
    fraction: Option<f64>,
    dark: bool,
}

struct TrackState {
    paint: Cell<Paint>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    epoch: Instant,
}

define_class!(
    #[unsafe(super(NSView))]
    #[name = "UtterlaneHudDecodeProgress"]
    #[ivars = TrackState]
    struct Track;

    impl Track {
        #[unsafe(method(utterlaneProgressFrame:))]
        fn frame(&self, _: &NSTimer) {
            if self.is_presented() {
                self.setNeedsDisplay(true);
            } else {
                self.refresh_animation();
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            let paint = self.ivars().paint.get();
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
            let phase = if self.ivars().timer.borrow().is_some() {
                (self.ivars().epoch.elapsed().as_secs_f64() / 1.85).fract() * 12.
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

impl Track {
    fn is_presented(&self) -> bool {
        !self.isHidden() && self.window().is_some_and(|window| window.isVisible())
    }

    fn refresh_animation(&self) {
        let moving = self.is_presented()
            && self
                .ivars()
                .paint
                .get()
                .fraction
                .is_some_and(|fraction| fraction > 0. && fraction < 1.)
            && !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        let mut timer = self.ivars().timer.borrow_mut();
        if moving == timer.is_some() {
            return;
        }
        if moving {
            // The timer invokes this track's one-argument selector on the main run loop. It never posts an Iced message.
            *timer = Some(unsafe {
                NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                    0.033,
                    self,
                    sel!(utterlaneProgressFrame:),
                    None,
                    true,
                )
            });
        } else if let Some(timer) = timer.take() {
            timer.invalidate();
        }
        self.setNeedsDisplay(true);
    }
}

fn rgb(hex: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift| f64::from((hex >> shift) & 255_u32) / 255.;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), alpha)
}

pub(super) struct Progress {
    track: Retained<Track>,
    title: Retained<NSTextField>,
    eta: Retained<NSTextField>,
    labels: RefCell<(String, String)>,
    motion_center: Retained<NSNotificationCenter>,
    motion_observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Progress {
    pub(super) fn new(mtm: MainThreadMarker, parent: &NSView) -> Self {
        let track: Retained<Track> = unsafe {
            msg_send![super(mtm.alloc::<Track>().set_ivars(TrackState {
                paint: Cell::default(),
                timer: RefCell::default(),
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
        let motion_center = NSWorkspace::sharedWorkspace().notificationCenter();
        let observed_track = track.clone();
        let on_motion_change = RcBlock::new(move |_: NonNull<NSNotification>| {
            observed_track.refresh_animation();
        });
        // Deliver on the main queue even if the system posts the workspace notification on another thread.
        let motion_observer = unsafe {
            motion_center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &on_motion_change,
            )
        };
        Self {
            track,
            title,
            eta,
            labels: RefCell::default(),
            motion_center,
            motion_observer,
        }
    }

    pub(super) fn visible(&self) -> bool {
        !self.track.isHidden()
    }

    pub(super) fn refresh_animation(&self) {
        self.track.refresh_animation();
    }

    pub(super) fn set(&self, fraction: Option<f64>, labels: Option<(&str, &str)>, dark: bool) {
        self.track.setHidden(labels.is_none());
        if let Some((normal, compact)) = labels {
            let paint = Paint { fraction, dark };
            if self.track.ivars().paint.replace(paint) != paint {
                self.track.setNeedsDisplay(true);
            }
            let mut labels = self.labels.borrow_mut();
            normal.clone_into(&mut labels.0);
            compact.clone_into(&mut labels.1);
            drop(labels);
            self.layout_labels();
        }
        self.refresh_animation();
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

impl Drop for Progress {
    fn drop(&mut self) {
        // This is the token returned by this center for our main-queue callback. Stop the timer too: it retains its target.
        unsafe {
            self.motion_center
                .removeObserver((&*self.motion_observer).as_ref())
        };
        if let Some(timer) = self.track.ivars().timer.borrow_mut().take() {
            timer.invalidate();
        }
    }
}
