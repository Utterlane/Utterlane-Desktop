use iced::advanced::widget::{
    Id, Operation, operate,
    operation::{self, Focusable, Outcome, Scrollable, scrollable::AbsoluteOffset},
};
use iced::{Rectangle, Task, Vector};

/// Chain after ordinary Tab traversal. Scroll only the focused control's enclosing named viewports; preserve the reading position everywhere else.
pub(crate) fn reveal_focus<M: Send + 'static>() -> Task<M> {
    operate(reveal_operation())
}

#[derive(Clone)]
struct Viewport {
    id: Id,
    bounds: Rectangle,
    offset: Vector,
}

#[derive(Default)]
struct Find {
    next: Option<Viewport>,
    parents: Vec<Viewport>,
    scroll: Vec<(Id, f32)>,
}

impl Operation<Vec<(Id, f32)>> for Find {
    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        _: Rectangle,
        offset: Vector,
        _: &mut dyn Scrollable,
    ) {
        self.next = id.cloned().map(|id| Viewport { id, bounds, offset });
    }

    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<Vec<(Id, f32)>>)) {
        let depth = self.parents.len();
        if let Some(viewport) = self.next.take() {
            self.parents.push(viewport);
        }
        visit(self);
        self.parents.truncate(depth);
    }

    fn focusable(&mut self, _: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if !state.is_focused() {
            return;
        }
        let mut parents = self.parents.iter().rev().peekable();
        // A live transcript's editor is as tall as the full document. Reveal the fixed viewport instead so Tab leaves the user's reading position alone.
        let bounds = if parents.peek().is_some_and(|parent| parent.id == Id::from(super::LIVE_SCROLL)) {
            parents.next().unwrap().bounds
        } else {
            bounds
        };
        let mut y = bounds.y;
        for parent in parents {
            let top = parent.bounds.y;
            let bottom = top + parent.bounds.height;
            y -= parent.offset.y;
            let delta = if y < top {
                y - top
            } else {
                (y + bounds.height - bottom).max(0.)
            };
            if delta != 0. {
                self.scroll
                    .push((parent.id.clone(), (parent.offset.y + delta).max(0.)));
                y -= delta;
            }
        }
    }

    fn finish(&self) -> Outcome<Vec<(Id, f32)>> {
        if self.scroll.is_empty() {
            Outcome::None
        } else {
            Outcome::Some(self.scroll.clone())
        }
    }
}

struct Reveal(Vec<(Id, f32)>);
impl<M> Operation<M> for Reveal {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<M>)) {
        visit(self);
    }
    fn scrollable(
        &mut self,
        id: Option<&Id>,
        _: Rectangle,
        _: Rectangle,
        _: Vector,
        state: &mut dyn Scrollable,
    ) {
        if let Some((_, y)) = self.0.iter().find(|(target, _)| Some(target) == id) {
            state.scroll_to(AbsoluteOffset {
                x: None,
                y: Some(*y),
            });
        }
    }
}

pub(crate) fn reveal_operation<M: Send + 'static>() -> impl Operation<M> {
    operation::then(Find::default(), Reveal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focusing_overflowing_transcript_reveals_only_its_outer_viewport() {
        struct Focus;
        impl Focusable for Focus {
            fn is_focused(&self) -> bool { true }
            fn focus(&mut self) {}
            fn unfocus(&mut self) {}
        }
        let rect = |y, height| Rectangle { x: 0., y, width: 100., height };
        let workspace = Id::from("workspace");
        let mut find = Find {
            parents: vec![
                Viewport { id: workspace.clone(), bounds: rect(0., 300.), offset: Vector::ZERO },
                Viewport { id: Id::from(super::super::LIVE_SCROLL), bounds: rect(280., 82.), offset: Vector::new(0., 240.) },
            ],
            ..Default::default()
        };
        find.focusable(None, rect(280., 500.), &mut Focus);
        assert_eq!(find.scroll, vec![(workspace, 62.)]);
    }
}
