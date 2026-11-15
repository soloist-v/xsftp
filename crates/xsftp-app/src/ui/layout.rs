//! How a window's tabs are arranged in panes. Pure functions over the tab list so
//! every rule can be tested without a UI.
//!
//! A pane is identified by the number stored in `TabModel::pane`; panes appear
//! left to right in ascending order. Tabs appear in a pane in the order they
//! have in the list.

use xsftp_core::{normalize_pane, pane_index, TabModel, TAB_BROWSER, TAB_TERMINAL};

/// Pane numbers in display order. A window always shows at least one pane.
pub fn pane_order(tabs: &[TabModel]) -> Vec<u32> {
    let mut panes: Vec<u32> = tabs.iter().map(|tab| pane_index(&tab.pane)).collect();
    panes.sort_unstable();
    panes.dedup();
    if panes.is_empty() {
        panes.push(0);
    }
    panes
}

/// 1-based place of `pane` from the left, for labels.
pub fn pane_position(tabs: &[TabModel], pane: u32) -> usize {
    pane_order(tabs)
        .iter()
        .position(|candidate| *candidate == pane)
        .map_or(1, |at| at + 1)
}

fn in_pane(tab: &TabModel, pane: u32) -> bool {
    pane_index(&tab.pane) == pane
}

/// The tab a pane shows: its active one, else its first.
fn shown_tab(tabs: &[TabModel], pane: u32) -> Option<&TabModel> {
    tabs.iter()
        .filter(|tab| in_pane(tab, pane))
        .find(|tab| tab.active)
        .or_else(|| tabs.iter().find(|tab| in_pane(tab, pane)))
}

/// How the selected tab can split into a new pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// The selected tab leaves for a new pane on the right.
    Move,
    /// The pane's only tab stays and a copy of it opens in the new pane.
    /// Only file browsers can be copied; a pane must never end up empty.
    Copy,
}

pub fn split_kind(tabs: &[TabModel], pane: u32) -> Option<Split> {
    let count = tabs.iter().filter(|tab| in_pane(tab, pane)).count();
    if count > 1 {
        Some(Split::Move)
    } else if shown_tab(tabs, pane).is_some_and(|tab| tab.kind == TAB_BROWSER) {
        Some(Split::Copy)
    } else {
        None
    }
}

/// Opens a new pane right after `pane` for the selected tab. Panes to the
/// right shift over. Returns the new pane's number, or `None` when the pane
/// cannot be split (see [`split_kind`]). `copy_id` names the copy for [`Split::Copy`].
pub fn split_after(
    tabs: &mut Vec<TabModel>,
    pane: u32,
    copy_id: impl FnOnce() -> String,
) -> Option<u32> {
    let kind = split_kind(tabs, pane)?;
    let selected = shown_tab(tabs, pane)?.clone();
    let new_pane = pane.saturating_add(1);
    for tab in tabs.iter_mut() {
        let index = pane_index(&tab.pane);
        if index >= new_pane {
            tab.pane = index.saturating_add(1).to_string();
        }
    }
    match kind {
        Split::Move => {
            for tab in tabs.iter_mut() {
                if tab.id == selected.id {
                    tab.pane = new_pane.to_string();
                    tab.active = true;
                }
            }
            if let Some(next) = tabs.iter_mut().find(|tab| in_pane(tab, pane)) {
                next.active = true;
            }
        }
        Split::Copy => {
            let mut copy = selected;
            copy.id = copy_id();
            copy.pane = new_pane.to_string();
            copy.active = true;
            tabs.push(copy);
        }
    }
    Some(new_pane)
}

/// Moves `dragged` to the place `target` has in their pane; the tabs in
/// between shift by one. Returns false (and changes nothing) when either tab
/// is unknown, they are the same, or they are in different panes.
pub fn move_tab(tabs: &mut [TabModel], dragged: &str, target: &str) -> bool {
    let Some(pane) = tabs
        .iter()
        .find(|tab| tab.id == dragged)
        .map(|tab| normalize_pane(&tab.pane))
    else {
        return false;
    };
    // Positions in the list of this pane's tabs, in display order.
    let slots: Vec<usize> = (0..tabs.len())
        .filter(|&at| normalize_pane(&tabs[at].pane) == pane)
        .collect();
    let from = slots.iter().position(|&at| tabs[at].id == dragged);
    let to = slots.iter().position(|&at| tabs[at].id == target);
    let (Some(from), Some(to)) = (from, to) else {
        return false;
    };
    if from == to {
        return false;
    }
    let mut shown: Vec<TabModel> = slots.iter().map(|&at| tabs[at].clone()).collect();
    let tab = shown.remove(from);
    shown.insert(to, tab);
    for (&at, tab) in slots.iter().zip(shown) {
        tabs[at] = tab;
    }
    true
}

/// The pane a tab is in.
pub fn pane_of(tabs: &[TabModel], id: &str) -> Option<u32> {
    tabs.iter()
        .find(|tab| tab.id == id)
        .map(|tab| pane_index(&tab.pane))
}

/// Moves `dragged` into another pane: right before the tab `before` (which must
/// be in that pane), or at the end of the pane when `before` is `None`. The
/// moved tab becomes the pane's selected tab; the pane it left selects its
/// first tab if it lost its selected one. Returns false (and changes nothing)
/// when the tab is unknown, already in `pane`, or `pane`/`before` do not match.
pub fn move_tab_across(
    tabs: &mut Vec<TabModel>,
    dragged: &str,
    pane: u32,
    before: Option<&str>,
) -> bool {
    let Some(at) = tabs.iter().position(|tab| tab.id == dragged) else {
        return false;
    };
    let source = pane_index(&tabs[at].pane);
    if source == pane {
        return false;
    }
    let valid = match before {
        Some(id) => tabs.iter().any(|tab| tab.id == id && in_pane(tab, pane)),
        None => tabs.iter().any(|tab| in_pane(tab, pane)),
    };
    if !valid {
        return false;
    }
    let was_selected = tabs[at].active;
    let mut tab = tabs.remove(at);
    tab.pane = pane.to_string();
    tab.active = true;
    for other in tabs.iter_mut().filter(|other| in_pane(other, pane)) {
        other.active = false;
    }
    let index = match before {
        Some(id) => tabs.iter().position(|other| other.id == id),
        None => tabs
            .iter()
            .rposition(|other| in_pane(other, pane))
            .map(|last| last + 1),
    };
    tabs.insert(index.unwrap_or(tabs.len()), tab);
    if was_selected
        && !tabs
            .iter()
            .any(|other| in_pane(other, source) && other.active)
    {
        if let Some(first) = tabs.iter_mut().find(|other| in_pane(other, source)) {
            first.active = true;
        }
    }
    true
}

/// Where a dragged tab lands relative to the tab it is dropped on, for the
/// drop marker: after it when dragging towards the end, else before it.
pub fn tab_lands_after(tabs: &[TabModel], dragged: &str, target: &str) -> Option<bool> {
    let pane = normalize_pane(&tabs.iter().find(|tab| tab.id == dragged)?.pane);
    let shown: Vec<&str> = tabs
        .iter()
        .filter(|tab| normalize_pane(&tab.pane) == pane)
        .map(|tab| tab.id.as_str())
        .collect();
    let from = shown.iter().position(|id| *id == dragged)?;
    let to = shown.iter().position(|id| *id == target)?;
    (from != to).then_some(from < to)
}

/// Moves pane `from` to the place pane `to` has; the panes in between shift by
/// one. Panes are renumbered `0..n`. Returns `(old, new)` for every pane so
/// callers can follow a pane they remember by number, or `None` (nothing
/// changed) when either pane is unknown or they are the same.
pub fn move_pane(tabs: &mut [TabModel], from: u32, to: u32) -> Option<Vec<(u32, u32)>> {
    let mut order = pane_order(tabs);
    let source = order.iter().position(|pane| *pane == from)?;
    let destination = order.iter().position(|pane| *pane == to)?;
    if source == destination {
        return None;
    }
    let pane = order.remove(source);
    order.insert(destination, pane);
    let renumbering: Vec<(u32, u32)> = order
        .iter()
        .enumerate()
        .map(|(position, old)| (*old, u32::try_from(position).unwrap_or(u32::MAX)))
        .collect();
    for tab in tabs.iter_mut() {
        let old = pane_index(&tab.pane);
        if let Some((_, new)) = renumbering.iter().find(|(candidate, _)| *candidate == old) {
            tab.pane = new.to_string();
        }
    }
    Some(renumbering)
}

/// The tabs worth saving: a terminal cannot be resumed after a restart, so it is left
/// out. Every pane that remains keeps one active tab, and a window never saves empty.
pub fn persistable(tabs: &[TabModel]) -> Vec<TabModel> {
    let mut kept: Vec<TabModel> = tabs
        .iter()
        .filter(|tab| tab.kind != TAB_TERMINAL)
        .cloned()
        .collect();
    for pane in pane_order(&kept) {
        if !kept.iter().any(|tab| in_pane(tab, pane) && tab.active) {
            if let Some(first) = kept.iter_mut().find(|tab| in_pane(tab, pane)) {
                first.active = true;
            }
        }
    }
    if kept.is_empty() {
        if let Some(template) = tabs.first() {
            kept.push(TabModel {
                id: format!("{}-home", template.id),
                window_id: template.window_id.clone(),
                kind: TAB_BROWSER.into(),
                session_id: Some(xsftp_core::LOCAL_SESSION_ID.into()),
                path: Some("~".into()),
                sort_index: 0,
                active: true,
                pane: xsftp_core::PANE_LEFT.into(),
            });
        }
    }
    kept
}

/// Session management now lives in a dialog. Keep the pane and active tab of an
/// older workspace usable by restoring its session tabs as local file browsers.
pub fn migrate_session_tabs(tabs: &mut [TabModel], local_home: &str) -> bool {
    let mut changed = false;
    for tab in tabs
        .iter_mut()
        .filter(|tab| tab.kind == xsftp_core::TAB_SESSIONS)
    {
        tab.kind = TAB_BROWSER.into();
        tab.session_id = Some(xsftp_core::LOCAL_SESSION_ID.into());
        tab.path = Some(xsftp_core::paths::normalize_home(local_home));
        changed = true;
    }
    changed
}

/// Where a dragged pane lands relative to the pane it is dropped on.
pub fn pane_lands_after(tabs: &[TabModel], from: u32, to: u32) -> Option<bool> {
    let order = pane_order(tabs);
    let source = order.iter().position(|pane| *pane == from)?;
    let destination = order.iter().position(|pane| *pane == to)?;
    (source != destination).then_some(source < destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xsftp_core::{LOCAL_SESSION_ID, TAB_SETTINGS};

    fn tab(id: &str, pane: u32, kind: &str, active: bool) -> TabModel {
        TabModel {
            id: id.into(),
            window_id: "w".into(),
            kind: kind.into(),
            session_id: Some(LOCAL_SESSION_ID.into()),
            path: Some("/".into()),
            sort_index: 0,
            active,
            pane: pane.to_string(),
        }
    }

    fn browser(id: &str, pane: u32, active: bool) -> TabModel {
        tab(id, pane, TAB_BROWSER, active)
    }

    /// `pane:id` for every tab in list order, e.g. `["0:a", "1:b"]`.
    fn layout(tabs: &[TabModel]) -> Vec<String> {
        tabs.iter()
            .map(|tab| format!("{}:{}", tab.pane, tab.id))
            .collect()
    }

    fn active(tabs: &[TabModel]) -> Vec<String> {
        tabs.iter()
            .filter(|tab| tab.active)
            .map(|tab| tab.id.clone())
            .collect()
    }

    #[test]
    fn terminals_are_not_saved_and_panes_keep_an_active_tab() {
        let tabs = [
            browser("a", 0, false),
            tab("t", 0, TAB_TERMINAL, true),
            tab("u", 1, TAB_TERMINAL, true),
            browser("b", 1, false),
        ];
        let saved = persistable(&tabs);
        assert_eq!(layout(&saved), ["0:a", "1:b"]);
        assert_eq!(active(&saved), ["a", "b"]);
    }

    #[test]
    fn a_window_of_only_terminals_saves_a_home_folder() {
        let saved = persistable(&[tab("t", 0, TAB_TERMINAL, true)]);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].kind, TAB_BROWSER);
        assert_eq!(saved[0].path.as_deref(), Some("~"));
        assert!(persistable(&[]).is_empty());
    }

    #[test]
    fn older_session_tabs_restore_as_browsers_in_the_same_pane() {
        let mut tabs = [
            browser("files", 0, true),
            tab("sessions", 1, xsftp_core::TAB_SESSIONS, true),
        ];
        let files = tabs[0].clone();
        assert!(migrate_session_tabs(&mut tabs, "~/Documents"));
        assert_eq!(tabs[0], files);
        assert_eq!(layout(&tabs), ["0:files", "1:sessions"]);
        assert_eq!(active(&tabs), ["files", "sessions"]);
        assert_eq!(tabs[1].kind, TAB_BROWSER);
        assert_eq!(tabs[1].session_id.as_deref(), Some(LOCAL_SESSION_ID));
        assert_eq!(tabs[1].path.as_deref(), Some("~/Documents"));
        assert!(!migrate_session_tabs(&mut tabs, "~"));
    }

    #[test]
    fn panes_are_ordered_and_a_window_always_has_one() {
        assert_eq!(pane_order(&[]), [0]);
        let tabs = [
            browser("a", 2, true),
            browser("b", 0, true),
            browser("c", 2, false),
        ];
        assert_eq!(pane_order(&tabs), [0, 2]);
    }

    #[test]
    fn panes_are_labelled_by_their_place_from_the_left() {
        let tabs = [browser("a", 4, true), browser("b", 9, true)];
        assert_eq!(pane_position(&tabs, 4), 1);
        assert_eq!(pane_position(&tabs, 9), 2);
        assert_eq!(pane_position(&tabs, 0), 1);
    }

    #[test]
    fn splitting_moves_the_selected_tab_to_a_new_pane_on_the_right() {
        let mut tabs = vec![
            browser("a", 0, false),
            browser("b", 0, true),
            browser("c", 0, false),
        ];
        assert_eq!(split_kind(&tabs, 0), Some(Split::Move));
        assert_eq!(
            split_after(&mut tabs, 0, || unreachable!("a move makes no copy")),
            Some(1)
        );
        assert_eq!(layout(&tabs), ["0:a", "1:b", "0:c"]);
        // Each pane shows exactly one tab: the moved one on the right, a remaining one on the left.
        assert_eq!(active(&tabs), ["a", "b"]);
    }

    #[test]
    fn splitting_pushes_the_panes_on_the_right_further_right() {
        let mut tabs = vec![
            browser("a", 0, true),
            browser("b", 0, false),
            browser("c", 1, true),
        ];
        assert_eq!(split_after(&mut tabs, 0, String::new), Some(1));
        assert_eq!(layout(&tabs), ["1:a", "0:b", "2:c"]);
        assert_eq!(pane_order(&tabs), [0, 1, 2]);
    }

    #[test]
    fn splitting_moves_any_kind_of_tab_when_the_pane_has_several() {
        let mut tabs = vec![browser("a", 0, false), tab("s", 0, TAB_SETTINGS, true)];
        assert_eq!(split_after(&mut tabs, 0, String::new), Some(1));
        assert_eq!(layout(&tabs), ["0:a", "1:s"]);
    }

    #[test]
    fn a_pane_with_one_browser_tab_opens_a_copy_instead() {
        let mut tabs = vec![browser("a", 0, true)];
        assert_eq!(split_kind(&tabs, 0), Some(Split::Copy));
        assert_eq!(split_after(&mut tabs, 0, || "copy".into()), Some(1));
        assert_eq!(layout(&tabs), ["0:a", "1:copy"]);
        assert_eq!(active(&tabs), ["a", "copy"]);
    }

    #[test]
    fn a_pane_with_one_non_browser_tab_cannot_be_split() {
        let mut tabs = vec![tab("s", 0, TAB_SETTINGS, true)];
        assert_eq!(split_kind(&tabs, 0), None);
        assert_eq!(split_after(&mut tabs, 0, String::new), None);
        assert_eq!(layout(&tabs), ["0:s"]);
    }

    #[test]
    fn dropping_a_tab_takes_the_place_of_the_target() {
        let mut tabs = vec![
            browser("a", 0, true),
            browser("b", 0, false),
            browser("c", 0, false),
            browser("x", 1, true),
        ];
        assert!(move_tab(&mut tabs, "a", "c"));
        assert_eq!(layout(&tabs), ["0:b", "0:c", "0:a", "1:x"]);
        assert!(move_tab(&mut tabs, "a", "b"));
        assert_eq!(layout(&tabs), ["0:a", "0:b", "0:c", "1:x"]);
    }

    #[test]
    fn reordering_one_pane_leaves_the_others_and_the_selection_alone() {
        let mut tabs = vec![
            browser("a", 0, false),
            browser("x", 1, true),
            browser("b", 0, true),
            browser("y", 1, false),
        ];
        assert!(move_tab(&mut tabs, "y", "x"));
        assert_eq!(layout(&tabs), ["0:a", "1:y", "0:b", "1:x"]);
        assert_eq!(active(&tabs), ["b", "x"]);
    }

    #[test]
    fn tabs_only_reorder_inside_their_own_pane() {
        let mut tabs = vec![
            browser("a", 0, true),
            browser("b", 0, false),
            browser("x", 1, true),
        ];
        let before = layout(&tabs);
        assert!(!move_tab(&mut tabs, "a", "x"), "different panes");
        assert!(!move_tab(&mut tabs, "a", "a"), "same tab");
        assert!(!move_tab(&mut tabs, "a", "missing"));
        assert!(!move_tab(&mut tabs, "missing", "a"));
        assert_eq!(layout(&tabs), before);
    }

    #[test]
    fn the_drop_marker_sits_after_the_target_when_dragging_forward() {
        let tabs = [
            browser("a", 0, true),
            browser("b", 0, false),
            browser("x", 1, true),
        ];
        assert_eq!(tab_lands_after(&tabs, "a", "b"), Some(true));
        assert_eq!(tab_lands_after(&tabs, "b", "a"), Some(false));
        assert_eq!(tab_lands_after(&tabs, "a", "a"), None);
        assert_eq!(tab_lands_after(&tabs, "a", "x"), None);
    }

    #[test]
    fn dropping_a_pane_takes_the_place_of_the_target_and_renumbers() {
        let mut tabs = vec![
            browser("a", 0, true),
            browser("b", 1, true),
            browser("c", 2, true),
            browser("d", 2, false),
        ];
        let renumbering = move_pane(&mut tabs, 0, 2).expect("moved");
        assert_eq!(layout(&tabs), ["2:a", "0:b", "1:c", "1:d"]);
        assert_eq!(renumbering, [(1, 0), (2, 1), (0, 2)]);

        let mut tabs = vec![
            browser("a", 0, true),
            browser("b", 1, true),
            browser("c", 2, true),
        ];
        move_pane(&mut tabs, 2, 0).expect("moved");
        assert_eq!(layout(&tabs), ["1:a", "2:b", "0:c"]);
    }

    #[test]
    fn moving_a_pane_closes_gaps_and_keeps_tab_order_inside_panes() {
        let mut tabs = vec![
            browser("a", 3, true),
            browser("b", 3, false),
            browser("c", 7, true),
        ];
        move_pane(&mut tabs, 3, 7).expect("moved");
        assert_eq!(layout(&tabs), ["1:a", "1:b", "0:c"]);
        assert_eq!(pane_order(&tabs), [0, 1]);
    }

    #[test]
    fn a_pane_dropped_on_itself_or_a_missing_pane_changes_nothing() {
        let mut tabs = vec![browser("a", 0, true), browser("b", 1, true)];
        let before = layout(&tabs);
        assert_eq!(move_pane(&mut tabs, 1, 1), None);
        assert_eq!(move_pane(&mut tabs, 0, 9), None);
        assert_eq!(move_pane(&mut tabs, 9, 0), None);
        assert_eq!(layout(&tabs), before);
    }

    #[test]
    fn the_pane_drop_marker_follows_the_drag_direction() {
        let tabs = [
            browser("a", 0, true),
            browser("b", 1, true),
            browser("c", 2, true),
        ];
        assert_eq!(pane_lands_after(&tabs, 0, 2), Some(true));
        assert_eq!(pane_lands_after(&tabs, 2, 0), Some(false));
        assert_eq!(pane_lands_after(&tabs, 1, 1), None);
        assert_eq!(pane_lands_after(&tabs, 1, 5), None);
    }

    #[test]
    fn a_tab_dropped_on_another_panes_tab_lands_before_it_and_is_selected() {
        let mut tabs = vec![
            browser("a", 0, true),
            browser("b", 0, false),
            browser("x", 1, true),
            browser("y", 1, false),
        ];
        assert!(move_tab_across(&mut tabs, "a", 1, Some("y")));
        assert_eq!(layout(&tabs), ["0:b", "1:x", "1:a", "1:y"]);
        // The moved tab is shown on the right; the left pane falls back to its first tab.
        assert_eq!(active(&tabs), ["b", "a"]);
    }

    #[test]
    fn a_tab_dropped_on_a_pane_goes_to_its_end() {
        let mut tabs = vec![
            browser("a", 0, true),
            browser("x", 1, true),
            browser("y", 1, false),
            browser("b", 0, false),
        ];
        assert!(move_tab_across(&mut tabs, "b", 1, None));
        assert_eq!(layout(&tabs), ["0:a", "1:x", "1:y", "1:b"]);
        assert_eq!(active(&tabs), ["a", "b"]);
    }

    #[test]
    fn moving_the_last_tab_out_empties_the_pane_and_leaves_the_others_selection() {
        let mut tabs = vec![
            browser("a", 0, true),
            browser("x", 1, true),
            browser("y", 1, false),
        ];
        assert!(move_tab_across(&mut tabs, "y", 0, None));
        assert_eq!(layout(&tabs), ["0:a", "0:y", "1:x"]);
        assert_eq!(active(&tabs), ["y", "x"]);
        assert!(move_tab_across(&mut tabs, "x", 0, Some("a")));
        assert_eq!(pane_order(&tabs), [0], "an emptied pane disappears");
        assert_eq!(layout(&tabs), ["0:x", "0:a", "0:y"]);
        assert_eq!(active(&tabs), ["x"]);
    }

    #[test]
    fn cross_pane_moves_reject_nonsense() {
        let mut tabs = vec![
            browser("a", 0, true),
            browser("b", 0, false),
            browser("x", 1, true),
        ];
        let before = layout(&tabs);
        assert!(!move_tab_across(&mut tabs, "a", 0, None), "already there");
        assert!(
            !move_tab_across(&mut tabs, "a", 1, Some("b")),
            "target is in another pane"
        );
        assert!(!move_tab_across(&mut tabs, "a", 1, Some("missing")));
        assert!(!move_tab_across(&mut tabs, "a", 7, None), "no such pane");
        assert!(!move_tab_across(&mut tabs, "missing", 1, None));
        assert_eq!(layout(&tabs), before);
        assert_eq!(pane_of(&tabs, "x"), Some(1));
        assert_eq!(pane_of(&tabs, "missing"), None);
    }
}
