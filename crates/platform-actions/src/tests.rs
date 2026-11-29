use super::*;

#[test]
fn bindings_are_independent_and_only_successes_are_released() {
    let mut tried = Vec::new();
    let registrations = register_each(|binding| {
        tried.push(binding);
        if binding == Shortcut::Notes {
            Err("already in use".into())
        } else {
            Ok(())
        }
    });
    assert_eq!(
        tried,
        [Shortcut::Record, Shortcut::Notes, Shortcut::Recents]
    );
    assert_eq!(
        registrations.failures,
        [(Shortcut::Notes, "already in use".to_string())]
    );
    let mut freed = Vec::new();
    registrations.release(|shortcut| freed.push(shortcut));
    assert_eq!(freed, [Shortcut::Record, Shortcut::Recents]);
}

fn target() -> Target {
    Target {
        window: 100,
        focus: 101,
        thread: 22,
        process: 33,
        birth: 44,
        caret: [1, 2, 3, 4],
    }
}

#[test]
fn wrong_window_process_control_or_caret_never_receives_text() {
    let original = target();
    for current in [
        None,
        Some(Target {
            window: 200,
            ..target()
        }),
        Some(Target {
            focus: 202,
            ..target()
        }),
        Some(Target {
            process: 12,
            ..target()
        }),
        Some(Target {
            thread: 12,
            ..target()
        }),
        Some(Target {
            birth: 55,
            ..target()
        }),
        Some(Target {
            caret: [1, 2, 3, 5],
            ..target()
        }),
    ] {
        let result = route(&original, current.as_ref(), |_| {
            panic!("wrong destination received text")
        });
        assert_eq!(result, Insertion::Fallback(Fallback::TargetChanged));
    }
    assert_eq!(
        route(&original, Some(&target()), |_| Insertion::Submitted),
        Insertion::Submitted
    );
}

#[test]
fn delivery_uncertainty_is_preserved_without_retry() {
    let mut calls = 0;
    let result = route(&target(), Some(&target()), |_| {
        calls += 1;
        Insertion::Unconfirmed
    });
    assert_eq!(result, Insertion::Unconfirmed);
    assert_eq!(calls, 1);
}
