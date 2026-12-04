use super::{HudMeter, progress::rgb, rect};
use crate::mac::hud_controls::waveform_columns;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send, rc::Retained};
use objc2_app_kit::{NSBezierPath, NSColor, NSGradient, NSGraphicsContext, NSView};
use objc2_foundation::{NSArray, NSRect};
use std::{cell::RefCell, rc::Rc, time::Instant};

pub(super) struct MeterState {
    meter: Rc<RefCell<HudMeter>>,
    gradient: RefCell<Option<Retained<NSGradient>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[name = "UtterlaneHudWaveform"]
    #[ivars = MeterState]
    pub(super) struct MeterView;

    impl MeterView {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            let bounds = self.bounds();
            let w = bounds.size.width as f32;
            let h = bounds.size.height;
            if w < 3. || h < 1. { return; }
            let radius = h / 2.;
            let background = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius);
            NSGraphicsContext::saveGraphicsState_class();
            background.addClip();
            if let Some(gradient) = self.ivars().gradient.borrow().as_ref() {
                gradient.drawInRect_angle(bounds, 0.);
            } else {
                rgb(0x365ecd, 1.).setFill();
                background.fill();
            }

            let meter = self.ivars().meter.borrow();
            let envelope = meter.wave.frame(Instant::now());
            let marks = NSBezierPath::bezierPath();
            for (x, level) in waveform_columns(envelope, w) {
                let bar = (h * f64::from(level) / 100.).max(1.);
                marks.appendBezierPathWithRoundedRect_xRadius_yRadius(
                    rect([f64::from(x), (h - bar) / 2., 2., bar]), 1., 1.,
                );
            }
            NSColor::whiteColor().setFill();
            marks.fill();
            NSGraphicsContext::restoreGraphicsState_class();
        }
    }
);

impl MeterView {
    pub(super) fn new(mtm: MainThreadMarker, meter: Rc<RefCell<HudMeter>>) -> Retained<Self> {
        unsafe {
            msg_send![super(mtm.alloc::<Self>().set_ivars(MeterState { meter, gradient: RefCell::new(None) })),
                initWithFrame: NSRect::ZERO]
        }
    }

    pub(super) fn theme(&self, dark: bool) {
        let colors = if dark {
            [0x6542aa, 0x3459b4, 0x086fac]
        } else {
            [0x7750bc, 0x365ecd, 0x067bc9]
        };
        *self.ivars().gradient.borrow_mut() = NSGradient::initWithColors(
            NSGradient::alloc(),
            &NSArray::from_retained_slice(&colors.map(|color| rgb(color, 1.))),
        );
        self.setNeedsDisplay(true);
    }
}
