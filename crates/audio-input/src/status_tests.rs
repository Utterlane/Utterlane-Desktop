use super::{CaptureErrors, InputError, InputStatus, group_status};
use std::time::{Duration, Instant};

#[test]
fn terminal_routes_keep_the_first_concrete_failure() {
    let causes = [
        InputError::Input("native input disconnected".into()),
        InputError::Overrun,
        InputError::Consumer("spool write refused".into()),
    ];
    for (index, initial) in causes.iter().enumerate() {
        let routes = [
            InputStatus::Failed(initial.clone()),
            InputStatus::Failed(causes[(index + 1) % causes.len()].clone()),
        ];
        assert_eq!(group_status(routes.map(|status| (status, None))), InputStatus::Failed(initial.clone()));
    }
}

#[test]
fn route_failure_does_not_end_another_selected_input() {
    let lost = InputStatus::Failed(InputError::Overrun);
    assert_eq!(
        group_status([(lost.clone(), None), (InputStatus::Starting, None)]),
        InputStatus::Starting
    );
    assert_eq!(group_status([(lost, None), (InputStatus::Ready, None)]), InputStatus::Ready);
}

#[test]
fn terminal_cause_is_the_failure_of_the_last_surviving_route() {
    let first = Instant::now();
    let last = first + Duration::from_secs(30);
    let cause = InputError::Input("fallback disconnected".into());
    let routes = [
        (InputStatus::Failed(InputError::Overrun), Some(first)),
        (InputStatus::Failed(InputError::Consumer("route could not open".into())), None),
        (InputStatus::Failed(cause.clone()), Some(last)),
    ];
    assert_eq!(group_status(routes), InputStatus::Failed(cause));
}

#[test]
fn terminal_status_keeps_the_trigger_while_drain_reports_a_later_consumer_error() {
    let errors = CaptureErrors::default();
    errors.record(InputError::Overrun);
    let drain_failure = InputError::Consumer("spool write refused while draining".into());
    errors.record(drain_failure.clone());
    assert_eq!(errors.first(), Some(&InputError::Overrun));
    assert_eq!(errors.drain_error(), Some(&drain_failure));
}
