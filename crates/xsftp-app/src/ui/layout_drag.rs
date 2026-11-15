//! Dragging tabs (to reorder them, or move them to another pane) and whole panes
//! (to reorder the panes). The webview's native drag and drop is switched off for
//! the shell, so this follows the pointer by hand, like the file list does.
//!
//! The gesture: `press` starts following the pointer, `drag_to` finds the drop
//! target under it, `release` applies the move.

use dioxus::prelude::*;
use xsftp_core::pane_index;

use super::layout::{move_pane, move_tab, move_tab_across, pane_lands_after, pane_of, tab_lands_after};
use super::pointer::{self, Phase};
use super::state::{keep_listings, persist_tabs, Shell};

// DOM attributes the markup in shell.rs carries (the rsx! macro needs them as literals):
// `data-xsftp-tab` on a tab button (its tab id) and `data-xsftp-pane` on a pane (its number).

#[derive(Clone, Debug, PartialEq)]
pub enum Dragged {
    Tab(String),
    Pane(u32),
}

/// Where the dragged item would land: next to `target` (a tab id or a pane
/// number, depending on what is dragged), after it or before it. With
/// `into_pane` the target is a pane (a tab dropped on it goes to its end).
#[derive(Clone, Debug, PartialEq)]
pub struct DropMarker {
    pub target: String,
    pub after: bool,
    pub into_pane: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutDrag {
    pub item: Dragged,
    x0: f64,
    y0: f64,
    pub x: f64,
    pub y: f64,
    /// False until the pointer has travelled far enough; a press that never moves is a click.
    pub moved: bool,
    pub marker: Option<DropMarker>,
    /// Identifies the newest drop-target lookup so a slow, older one cannot overwrite it.
    ticket: u64,
}

impl LayoutDrag {
    pub fn is_dragging_tab(&self, id: &str) -> bool {
        self.moved && matches!(&self.item, Dragged::Tab(dragged) if dragged == id)
    }

    pub fn is_dragging_pane(&self, pane: u32) -> bool {
        self.moved && matches!(&self.item, Dragged::Pane(dragged) if *dragged == pane)
    }

    /// `" drop-before"` / `" drop-after"` when the marker is on this tab.
    pub fn tab_marker_class(&self, id: &str) -> &'static str {
        match (&self.item, &self.marker) {
            (Dragged::Tab(_), Some(marker)) if self.moved && !marker.into_pane && marker.target == id => {
                marker_class(marker.after)
            }
            _ => "",
        }
    }

    /// `" drop-into"` when a dragged tab would land at the end of this pane.
    pub fn pane_into_class(&self, pane: u32) -> &'static str {
        match (&self.item, &self.marker) {
            (Dragged::Tab(_), Some(marker)) if self.moved && marker.into_pane && marker.target == pane.to_string() => {
                " drop-into"
            }
            _ => "",
        }
    }

    /// `" drop-before"` / `" drop-after"` when the marker is on this pane.
    pub fn pane_marker_class(&self, pane: u32) -> &'static str {
        match (&self.item, &self.marker) {
            (Dragged::Pane(_), Some(marker)) if self.moved && marker.target == pane.to_string() => {
                marker_class(marker.after)
            }
            _ => "",
        }
    }
}

fn marker_class(after: bool) -> &'static str {
    if after {
        " drop-after"
    } else {
        " drop-before"
    }
}

/// What the pointer is over.
struct Hit {
    tab: Option<String>,
    pane: Option<u32>,
}

/// Arms a drag and follows the pointer until it is released.
pub fn press(shell: Shell, item: Dragged, x: f64, y: f64, pointer_id: i32) {
    let mut start = shell;
    start.layout_drag.set(Some(LayoutDrag { item, x0: x, y0: y, x, y, moved: false, marker: None, ticket: 0 }));
    pointer::follow(pointer_id, x, y, move |pointer| {
        let mut shell = shell;
        match pointer.phase {
            Phase::Move => drag_to(shell, pointer.x, pointer.y, pointer.primary_held),
            Phase::Up => release(shell, pointer.x, pointer.y),
            Phase::Cancel => shell.layout_drag.set(None),
        }
    });
}

/// Follows the pointer. `primary_held` is whether the main button is still down;
/// when it is not (released outside the window, say) the gesture is dropped.
pub fn drag_to(mut shell: Shell, x: f64, y: f64, primary_held: bool) {
    let Some(mut drag) = shell.layout_drag.peek().clone() else {
        return;
    };
    if !primary_held {
        shell.layout_drag.set(None);
        return;
    }
    if !drag.moved && (x - drag.x0).hypot(y - drag.y0) < pointer::DRAG_DISTANCE {
        return;
    }
    drag.moved = true;
    drag.x = x;
    drag.y = y;
    drag.ticket = drag.ticket.wrapping_add(1);
    let ticket = drag.ticket;
    shell.layout_drag.set(Some(drag));
    spawn(async move {
        let hit = hit_under(x, y).await;
        let Some(current) = shell.layout_drag.peek().clone() else {
            return;
        };
        if current.ticket != ticket {
            return;
        }
        let marker = marker_for(shell, &current.item, &hit);
        if current.marker != marker {
            shell.layout_drag.set(Some(LayoutDrag { marker, ..current }));
        }
    });
}

/// Ends the gesture; if the item was dragged onto a valid target, moves it there.
pub fn release(mut shell: Shell, x: f64, y: f64) {
    let Some(drag) = shell.layout_drag.peek().clone() else {
        return;
    };
    shell.layout_drag.set(None);
    if !drag.moved {
        return;
    }
    spawn(async move {
        let hit = hit_under(x, y).await;
        apply(shell, &drag.item, &hit);
    });
}

fn marker_for(shell: Shell, item: &Dragged, hit: &Hit) -> Option<DropMarker> {
    let tabs = shell.tabs.peek();
    match item {
        Dragged::Tab(dragged) => {
            let source = pane_of(&tabs, dragged)?;
            match hit.tab.as_deref() {
                Some(target) => {
                    let target_pane = pane_of(&tabs, target)?;
                    if target_pane == source {
                        let after = tab_lands_after(&tabs, dragged, target)?;
                        Some(DropMarker { target: target.to_string(), after, into_pane: false })
                    } else {
                        Some(DropMarker { target: target.to_string(), after: false, into_pane: false })
                    }
                }
                None => {
                    let pane = hit.pane.filter(|pane| *pane != source)?;
                    Some(DropMarker { target: pane.to_string(), after: false, into_pane: true })
                }
            }
        }
        Dragged::Pane(from) => {
            let to = hit.pane?;
            let after = pane_lands_after(&tabs, *from, to)?;
            Some(DropMarker { target: to.to_string(), after, into_pane: false })
        }
    }
}

fn apply(mut shell: Shell, item: &Dragged, hit: &Hit) {
    let mut tabs = shell.tabs.peek().clone();
    let mut focus = None;
    match item {
        Dragged::Tab(dragged) => {
            let Some(source) = pane_of(&tabs, dragged) else {
                return;
            };
            match (hit.tab.as_deref(), hit.pane) {
                (Some(target), _) => {
                    let Some(target_pane) = pane_of(&tabs, target) else {
                        return;
                    };
                    if target_pane == source {
                        if !move_tab(&mut tabs, dragged, target) {
                            return;
                        }
                    } else {
                        if !move_tab_across(&mut tabs, dragged, target_pane, Some(target)) {
                            return;
                        }
                        focus = Some(target_pane);
                    }
                }
                (None, Some(pane)) => {
                    if !move_tab_across(&mut tabs, dragged, pane, None) {
                        return;
                    }
                    focus = Some(pane);
                }
                (None, None) => return,
            }
        }
        Dragged::Pane(from) => {
            let Some(to) = hit.pane else {
                return;
            };
            let old_order = super::layout::pane_order(&tabs);
            let Some(renumbering) = move_pane(&mut tabs, *from, to) else {
                return;
            };
            shell.pane_collapsed.with_mut(|collapsed| {
                *collapsed = collapsed.iter().filter_map(|pane| renumbering.iter().find(|(old, _)| old == pane).map(|(_, new)| *new)).collect();
            });
            if shell.pane_widths.peek().len() == old_order.len() {
                let weights = shell.pane_widths.peek().clone();
                let reordered = super::layout::pane_order(&tabs).iter().map(|pane| {
                    let old = renumbering.iter().find(|(_, new)| new == pane).map(|(old, _)| old).unwrap();
                    weights[old_order.iter().position(|pane| pane == old).unwrap()]
                }).collect();
                shell.pane_widths.set(reordered);
            }
            // Panes are renumbered; keep the focus on the pane it was on.
            let focused = pane_index(&shell.focus.peek());
            if let Some((_, new)) = renumbering.iter().find(|(old, _)| *old == focused) {
                focus = Some(*new);
            }
        }
    }
    // Panes may be renumbered or tabs re-parented, which re-mounts their file
    // lists; let those reuse what they already show instead of listing again.
    keep_listings(shell);
    shell.tabs.set(tabs);
    if let Some(pane) = focus {
        shell.focus.set(pane.to_string());
    }
    persist_tabs(shell);
}

async fn hit_under(x: f64, y: f64) -> Hit {
    let mut code = dioxus::document::eval(
        r#"
        const point = await dioxus.recv();
        const el = document.elementFromPoint(point[0], point[1]);
        const tab = el && el.closest('[data-xsftp-tab]');
        const pane = el && el.closest('[data-xsftp-pane]');
        dioxus.send([
            tab ? (tab.getAttribute('data-xsftp-tab') || '') : '',
            pane ? (pane.getAttribute('data-xsftp-pane') || '') : ''
        ]);
        "#,
    );
    let none = Hit { tab: None, pane: None };
    if code.send([x, y]).is_err() {
        return none;
    }
    let parts: Vec<String> = code.recv().await.unwrap_or_default();
    if parts.len() != 2 {
        return none;
    }
    Hit {
        tab: Some(parts[0].clone()).filter(|id| !id.is_empty()),
        pane: parts[1].parse().ok(),
    }
}
