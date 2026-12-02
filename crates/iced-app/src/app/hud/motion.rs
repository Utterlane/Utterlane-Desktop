use iced::{Point, Rectangle, Vector, touch};
use std::time::{Duration, Instant};

pub(super) const DOT_DELAY: Duration = Duration::from_secs(1);
pub(super) const DOT_SIDE: f32 = 44.;
const SLOP: f32 = 8.;
const DURATION: Duration = Duration::from_millis(180);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Pointer {
    Mouse,
    Finger(touch::Finger),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Press {
    pub pointer: Pointer,
    start: Instant,
    origin: Point,
    last: Point,
    moved: bool,
    #[cfg(windows)]
    mouse_capture: Option<Instant>,
}

impl Press {
    pub fn new(pointer: Pointer, start: Instant, origin: Point) -> Self {
        Self {
            pointer, start, origin, last: origin, moved: false,
            #[cfg(windows)]
            mouse_capture: None,
        }
    }

    pub fn held(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.start) >= DOT_DELAY
    }

    pub fn hold_ready(&self, now: Instant) -> bool {
        #[cfg(windows)]
        if self.pointer == Pointer::Mouse && self.mouse_capture.is_none() {
            return false;
        }
        self.held(now)
    }

    #[cfg(windows)]
    pub fn capture_probe(&self, now: Instant) -> bool {
        self.pointer == Pointer::Mouse && self.held(now)
            && self.mouse_capture.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(100))
    }

    #[cfg(windows)]
    pub fn started(&self) -> Instant {
        self.start
    }

    #[cfg(windows)]
    pub fn confirm_capture(&mut self, now: Instant) {
        self.mouse_capture = Some(now);
    }

    pub fn moved(&mut self, point: Point) -> Vector {
        self.moved |= point.distance(self.origin) >= SLOP;
        let delta = point - self.last;
        self.last = point;
        delta
    }

    pub fn crossed_slop(&self) -> bool {
        self.moved
    }

    pub fn tap(&self, now: Instant, inside: bool) -> bool {
        inside && !self.moved && !self.held(now)
    }
}

#[derive(Default)]
pub(super) struct Morph {
    value: f32,
    target: f32,
    running: Option<(Instant, f32)>,
}

impl Morph {
    pub fn at(&mut self, now: Instant, expanded: bool, animate: bool) -> f32 {
        let target = if expanded { 1. } else { 0. };
        if !animate {
            self.value = target;
            self.target = target;
            self.running = None;
            return self.value;
        }
        if let Some((started, from)) = self.running {
            let t = (now.saturating_duration_since(started).as_secs_f32() / DURATION.as_secs_f32()).min(1.);
            let eased = t * t * (3. - 2. * t);
            self.value = mix(from, self.target, eased);
            if t == 1. {
                self.running = None;
                self.value = self.target;
            }
        }
        if target != self.target {
            self.target = target;
            self.running = (self.value != target).then_some((now, self.value));
        }
        self.value
    }

    pub fn moving(&self) -> bool {
        self.running.is_some()
    }
}

pub(super) fn mix(from: f32, to: f32, reveal: f32) -> f32 {
    from + (to - from) * reveal
}

pub(super) fn between(dot: Rectangle, panel: Rectangle, reveal: f32) -> Rectangle {
    Rectangle {
        x: mix(dot.x, panel.x, reveal),
        y: mix(dot.y, panel.y, reveal),
        width: mix(dot.width, panel.width, reveal),
        height: mix(dot.height, panel.height, reveal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stationary_release_before_one_second_starts_recording() {
        let start = Instant::now();
        let mut press = Press::new(Pointer::Finger(touch::Finger(9)), start, Point::new(20., 20.));
        assert!(press.tap(start + Duration::from_millis(999), true));
        assert!(!press.tap(start + Duration::from_millis(50), false));
        assert!(press.held(start + DOT_DELAY));
        assert!(!press.tap(start + DOT_DELAY, true));
        press.moved(Point::new(21., 21.));
        assert!(press.tap(start + Duration::from_millis(50), true));
        press.moved(Point::new(29., 20.));
        press.moved(Point::new(20., 20.));
        assert!(!press.tap(start + Duration::from_millis(50), true));
    }

    #[test]
    fn geometry_morphs_in_both_directions_and_retargeting_does_not_jump() {
        let start = Instant::now();
        let later = start + Duration::from_millis(80);
        let mut motion = Morph::default();
        assert_eq!(motion.at(start, false, false), 0.);
        assert_eq!(motion.at(start, true, true), 0.);
        let reached = motion.at(later, true, true);
        assert!((0.2..0.9).contains(&reached));
        assert_eq!(motion.at(later, false, true), reached);
        assert!(motion.at(later + Duration::from_millis(40), false, true) < reached);
        assert_eq!(motion.at(later + Duration::from_secs(1), false, true), 0.);
        assert_eq!(motion.at(later + Duration::from_secs(1), true, false), 1.);
        let dot = Rectangle { x: -420., y: 180., width: 44., height: 44. };
        let panel = Rectangle { x: -598., y: 182., width: 400., height: 40. };
        let midpoint = between(dot, panel, 0.5);
        assert_eq!(midpoint.center(), dot.center());
        assert_eq!(midpoint.width, 222.);
    }
}
