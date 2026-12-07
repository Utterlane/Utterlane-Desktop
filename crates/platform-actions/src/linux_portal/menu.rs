//! The StatusNotifierItem menu is static: one root submenu and one row per tray entry.
//! Every D-Bus form below — a single property, grouped properties, the recursive layout
//! and the click mapping — is generated from [`TrayEntry`], so a host can never display a
//! label or identifier that this process would not dispatch.
//!
//! The strings are GVariant text: `parse()` turns each reply into a variant, and invalid
//! text becomes a D-Bus `InvalidArgs` error, which is why the device-independent building
//! is unit-tested without loading GIO.

use crate::{Intent, TrayEntry};

/// The D-Bus menu reserves id 0 for the root submenu. Tray rows keep their shared ids.
pub(super) const ROOT: i32 = 0;

/// A GVariant string literal. Labels are fixed ASCII today; escaping keeps this correct if
/// one ever contains a quote or a backslash.
pub(super) fn quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for character in text.chars() {
        if character == '\'' || character == '\\' {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('\'');
    quoted
}

fn entry(id: i32) -> Option<TrayEntry> {
    u16::try_from(id).ok().and_then(TrayEntry::from_id)
}

/// The menu rows in display order, with their D-Bus identifiers.
pub(super) fn rows() -> impl Iterator<Item = (i32, &'static str)> {
    TrayEntry::ALL
        .into_iter()
        .map(|entry| (i32::from(entry.id()), entry.label()))
}

/// The command a row dispatches. An unknown id is never dispatched.
pub(super) fn intent(id: i32) -> Option<Intent> {
    entry(id).map(TrayEntry::intent)
}

/// One property reply for `GetProperty`.
pub(super) fn property(id: i32, key: &str) -> Option<String> {
    if id == ROOT {
        return match key {
            "children-display" => Some("'submenu'".to_owned()),
            "visible" | "enabled" => Some("true".to_owned()),
            _ => None,
        };
    }
    let entry = entry(id)?;
    match key {
        "label" => Some(quote(entry.label())),
        "visible" | "enabled" => Some("true".to_owned()),
        _ => None,
    }
}

/// One `(ia{sv})` row without the surrounding array.
fn row_property(id: i32) -> Option<String> {
    if id == ROOT {
        Some(format!("({ROOT}, {{'children-display': <'submenu'>}})"))
    } else {
        entry(id).map(|entry| format!("({id}, {{'label': <{}>}})", quote(entry.label())))
    }
}

/// The `GetGroupProperties` reply. An empty request means every row, as the specification
/// requires; otherwise only the requested ids are returned.
pub(super) fn group_properties(requested: &[i32]) -> String {
    let rows: Vec<_> = std::iter::once(ROOT)
        .chain(rows().map(|(id, _)| id))
        .filter(|id| requested.is_empty() || requested.contains(id))
        .filter_map(row_property)
        .collect();
    format!("(@a(ia{{sv}}) [{}],)", rows.join(","))
}

/// The `GetLayout` reply for one node. The root lists its rows only when a depth is
/// requested, matching the original static layout.
pub(super) fn layout(id: i32, depth: i32) -> Option<String> {
    let row = if id == ROOT {
        let children = if depth == 0 {
            "@av []".to_owned()
        } else {
            let rows: Vec<_> = rows()
                .map(|(id, label)| format!("<({id}, {{'label': <{}>}}, @av [])>", quote(label)))
                .collect();
            format!("[{}]", rows.join(","))
        };
        format!("({ROOT}, {{'children-display': <'submenu'>}}, {children})")
    } else {
        let entry = entry(id)?;
        format!("({id}, {{'label': <{}>}}, @av [])", quote(entry.label()))
    };
    Some(format!("(uint32 1,{row})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_lists_settings_and_the_dashboard_label_in_table_order() {
        let layout = layout(ROOT, 2).unwrap();
        assert_eq!(
            layout,
            "(uint32 1,(0, {'children-display': <'submenu'>}, \
             [<(1, {'label': <'Utterlane Dashboard'>}, @av [])>,\
             <(2, {'label': <'Settings'>}, @av [])>,\
             <(3, {'label': <'Show HUD'>}, @av [])>,\
             <(4, {'label': <'Quit Utterlane'>}, @av [])>]))"
        );
        // The old entry label must not survive anywhere in the advertised menu.
        assert!(!layout.contains("Restore Utterlane"));
    }

    #[test]
    fn an_unrequested_depth_returns_an_empty_children_array() {
        assert_eq!(
            layout(ROOT, 0).unwrap(),
            "(uint32 1,(0, {'children-display': <'submenu'>}, @av []))"
        );
        assert_eq!(
            layout(3, 0).unwrap(),
            "(uint32 1,(3, {'label': <'Show HUD'>}, @av []))"
        );
        assert_eq!(layout(9, 0), None);
    }

    #[test]
    fn property_and_group_replies_map_each_id_to_the_same_entry() {
        assert_eq!(property(2, "label").as_deref(), Some("'Settings'"));
        assert_eq!(property(1, "label").as_deref(), Some("'Utterlane Dashboard'"));
        assert_eq!(property(0, "children-display").as_deref(), Some("'submenu'"));
        assert_eq!(property(4, "enabled").as_deref(), Some("true"));
        assert_eq!(property(5, "label"), None);
        assert_eq!(
            group_properties(&[]),
            "(@a(ia{sv}) [(0, {'children-display': <'submenu'>}),\
             (1, {'label': <'Utterlane Dashboard'>}),\
             (2, {'label': <'Settings'>}),\
             (3, {'label': <'Show HUD'>}),\
             (4, {'label': <'Quit Utterlane'>})],)"
        );
        assert_eq!(
            group_properties(&[2]),
            "(@a(ia{sv}) [(2, {'label': <'Settings'>})],)"
        );
        assert_eq!(intent(2), Some(Intent::Settings));
        assert_eq!(intent(1), Some(Intent::Restore));
        assert_eq!(intent(0), None);
        assert_eq!(intent(7), None);
    }

    #[test]
    fn quotes_are_escaped_for_gvariant_text() {
        assert_eq!(quote("plain"), "'plain'");
        assert_eq!(quote("it's\\"), "'it\\'s\\\\'");
    }
}
