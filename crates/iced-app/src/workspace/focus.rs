use iced::advanced::widget::{
    Id, Operation, operate,
    operation::{self, Focusable, Outcome, Scrollable, scrollable::AbsoluteOffset},
};
use iced::{Rectangle, Task, Vector};

/// Iced runs widget operations across all windows, and its default traversal steps through an unfocused state at either end. A dialog wraps within its own controls.
pub(crate) fn cycle_operation<M: Send + 'static>(
    scope: &'static str,
    backwards: bool,
) -> impl Operation<M> {
    use operation::focusable::{Count, count};

    struct Select {
        target: Option<usize>,
        index: usize,
    }

    impl<M> Operation<M> for Select {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<M>)) {
            visit(self);
        }

        fn focusable(&mut self, _: Option<&Id>, _: Rectangle, state: &mut dyn Focusable) {
            if self.target == Some(self.index) {
                state.focus();
            } else if state.is_focused() {
                state.unfocus();
            }
            self.index += 1;
        }
    }

    fn select(count: Count, backwards: bool) -> Select {
        let target = match (count.total, count.focused, backwards) {
            (0, _, _) => None,
            (total, None | Some(0), true) => Some(total - 1),
            (_, Some(index), true) => Some(index - 1),
            (_, None, false) => Some(0),
            (total, Some(index), false) => Some((index + 1) % total),
        };
        Select { target, index: 0 }
    }

    let traverse = if backwards {
        operation::then(count(), |count| select(count, true))
    } else {
        operation::then(count(), |count| select(count, false))
    };
    operation::scope(Id::from(scope), traverse)
}

pub(crate) fn cycle_focus<M: Send + 'static>(scope: &'static str, backwards: bool) -> Task<M> {
    operate(cycle_operation(scope, backwards)).chain(reveal_in(scope))
}

pub(crate) fn focus_first_in<M: Send + 'static>(window_scope: &'static str, content_scope: &'static str) -> Task<M> {
    operate(operation::scope(Id::from(window_scope), operation::focusable::unfocus()))
        .chain(operate(cycle_operation(content_scope, false)))
        .chain(reveal_in(window_scope))
}

pub(crate) fn focus_in<M: Send + 'static>(
    scope: &'static str,
    target: impl Into<Id>,
) -> Task<M> {
    operate(operation::scope(Id::from(scope), operation::focusable::focus(target.into())))
        .chain(reveal_in(scope))
}

pub(crate) fn focus_target_exists(scope: &'static str, target: &'static str) -> Task<bool> {
    // The operation has no outcome when the control is absent or disabled, even if its window still exists.
    operate(operation::scope(Id::from(scope), operation::focusable::is_focused(Id::from(target))))
}

fn reveal_in<M: Send + 'static>(scope: &'static str) -> Task<M> {
    operate(operation::scope(Id::from(scope), reveal_operation()))
}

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

    fn focusable(&mut self, id: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if !state.is_focused() {
            return;
        }
        let mut parents = self.parents.iter().rev();
        // A multiline editor lays out the whole document. Reveal its frame without scrolling its contents.
        let bounds = if id == Some(&Id::from(super::multiline::FOCUS_ID)) {
            parents.next().map_or(bounds, |parent| parent.bounds)
        } else {
            bounds
        };
        let mut y = bounds.y;
        for parent in parents {
            let top = parent.bounds.y;
            let bottom = top + parent.bounds.height;
            y -= parent.offset.y;
            let delta = if y < top || bounds.height > parent.bounds.height {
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
    fn reveal_places_the_start_of_an_overheight_control_in_view() {
        struct Focus;
        impl Focusable for Focus {
            fn is_focused(&self) -> bool { true }
            fn focus(&mut self) {}
            fn unfocus(&mut self) {}
        }
        let rect = |y, height| Rectangle { x: 0., y, width: 100., height };
        let viewport = Id::from("large-text-pane");
        let mut find = Find {
            parents: vec![Viewport { id: viewport.clone(), bounds: rect(0., 80.), offset: Vector::ZERO }],
            ..Default::default()
        };
        find.focusable(None, rect(40., 160.), &mut Focus);
        assert_eq!(find.scroll, vec![(viewport, 40.)]);
    }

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
        find.focusable(Some(&Id::from(super::super::multiline::FOCUS_ID)), rect(280., 500.), &mut Focus);
        assert_eq!(find.scroll, vec![(workspace, 62.)]);
    }
}
