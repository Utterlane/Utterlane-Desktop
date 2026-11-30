use std::collections::VecDeque;

pub(super) fn next_job(
    waiting: &mut VecDeque<String>,
    live_busy: bool,
    limit: usize,
    active: usize,
    foreground_running: bool,
    is_live: impl Fn(&str) -> bool,
) -> Option<String> {
    if !foreground_running && let Some(position) = waiting.iter().position(|id| is_live(id)) {
        return waiting.remove(position);
    }
    if live_busy || foreground_running || active >= limit {
        return None;
    }
    waiting.pop_front()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_final_preempts_parallel_import_admission() {
        let mut waiting = VecDeque::from(["file-a".into(), "live".into(), "file-b".into()]);
        let live = |id: &str| id == "live";
        assert_eq!(next_job(&mut waiting, true, 2, 1, false, live).as_deref(), Some("live"));
        assert_eq!(next_job(&mut waiting, true, 2, 1, true, live), None);
        assert_eq!(next_job(&mut waiting, false, 1, 1, false, live), None);
        assert_eq!(next_job(&mut waiting, false, 2, 1, false, live).as_deref(), Some("file-a"));
        assert_eq!(next_job(&mut waiting, false, 2, 2, false, live), None);
        assert_eq!(next_job(&mut waiting, false, 2, 0, false, live).as_deref(), Some("file-b"));
    }
}
