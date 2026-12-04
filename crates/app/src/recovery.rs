use std::collections::BTreeSet;

#[cfg(any(test, feature = "workspace-ui"))]
use std::collections::BTreeMap;

#[cfg(any(test, feature = "workspace-ui"))]
use utterlane_desktop::recording::Take;

/// Decisions are scoped to the notice that is currently visible, never to a row number.
#[derive(Default)]
pub struct RecoveryList {
    pub ids: Vec<String>,
    pub deferred: BTreeSet<String>,
    pub reviewing: Option<String>,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub description: Option<(Take, String)>,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub presented: bool,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub export_outcomes: BTreeMap<String, Result<String, String>>,
}

impl RecoveryList {
    pub fn current(&self) -> Option<&str> {
        if let Some(id) = &self.reviewing
            && self.ids.contains(id)
            && !self.deferred.contains(id)
        {
            return Some(id);
        }
        self.ids
            .iter()
            .find(|id| !self.deferred.contains(*id))
            .map(String::as_str)
    }

    pub fn accepts(&self, id: &str) -> bool {
        !id.is_empty() && self.current() == Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferral_preserves_the_id_but_rejects_stale_discard() {
        let mut list = RecoveryList {
            ids: vec!["first".into(), "second".into()],
            ..Default::default()
        };
        assert!(list.accepts("first"));
        list.deferred.insert("first".into());
        assert_eq!(list.current(), Some("second"));
        assert!(!list.accepts("first"));
        list.deferred.insert("second".into());
        assert_eq!(list.current(), None);
        assert_eq!(list.ids.len(), 2);
    }
}
