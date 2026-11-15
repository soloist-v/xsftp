//! A drop-down whose list is drawn by the app.
//!
//! The platform paints a native `<select>` popup itself, so its items cannot
//! follow the app's theme. This draws the list the same
//! way as the menus.

use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;

/// One entry: `value` is what the caller stores, `label` is what the list shows.
#[derive(Clone, PartialEq)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

/// Where the opened list sits, in the coordinate space of the element that
/// `position: fixed` is resolved against (the viewport, or a dialog once it
/// has a backdrop filter).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopupPlace {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub upward: bool,
}

/// The button's box and the origin of the fixed coordinate space, all in
/// viewport pixels, plus the viewport height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub left: f64,
    pub top: f64,
    pub bottom: f64,
    pub width: f64,
    pub origin_x: f64,
    pub origin_y: f64,
    pub viewport_height: f64,
}

const MENU_GAP: f64 = 4.0;
const MENU_MAX: f64 = 240.0;
const ROW_HEIGHT: f64 = 32.0;

impl Anchor {
    /// `[left, top, bottom, width, origin_x, origin_y, viewport_height]`.
    fn decode(raw: &[f64]) -> Option<Self> {
        let &[left, top, bottom, width, origin_x, origin_y, viewport_height] = raw else {
            return None;
        };
        Some(Self { left, top, bottom, width, origin_x, origin_y, viewport_height })
    }
}

impl PopupPlace {
    /// Below the button when the list fits there, otherwise above it.
    pub fn at(anchor: &Anchor, rows: usize) -> Self {
        let wanted = (rows as f64 * ROW_HEIGHT + 8.0).clamp(ROW_HEIGHT, MENU_MAX);
        let space_below = anchor.viewport_height - anchor.bottom;
        let upward = space_below < wanted && anchor.top > space_below;
        let top = if upward {
            anchor.top - anchor.origin_y - MENU_GAP
        } else {
            anchor.bottom - anchor.origin_y + MENU_GAP
        };
        Self { left: anchor.left - anchor.origin_x, top, width: anchor.width, upward }
    }

    fn style(&self) -> String {
        let shift = if self.upward { " transform: translateY(-100%);" } else { "" };
        format!("left: {left}px; top: {top}px; width: {width}px;{shift}", left = self.left, top = self.top, width = self.width)
    }
}

fn next_anchor_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("xsftp-select-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

#[component]
pub fn Select(value: String, choices: Vec<Choice>, on_change: EventHandler<String>) -> Element {
    let anchor_id = use_hook(next_anchor_id);
    let mut open = use_signal(|| false);
    let mut place = use_signal(|| None::<PopupPlace>);
    let current = value.clone();
    let shown = choices
        .iter()
        .find(|choice| choice.value == current)
        .map(|choice| choice.label.clone())
        .unwrap_or_else(|| current.clone());
    let rows = choices.len();

    rsx! {
        div { class: "select",
            button {
                id: "{anchor_id}",
                class: "select-btn",
                r#type: "button",
                onclick: move |event| {
                    event.stop_propagation();
                    if open() {
                        open.set(false);
                        return;
                    }
                    let anchor_id = anchor_id.clone();
                    spawn(async move {
                        let Some(anchor) = measure(&anchor_id).await else {
                            return;
                        };
                        place.set(Some(PopupPlace::at(&anchor, rows)));
                        open.set(true);
                        loop {
                            let outcome = watch_outside(&anchor_id).await;
                            if outcome == Outside::Dismiss {
                                open.set(false);
                            }
                            if !rearm(outcome, *open.peek()) {
                                break;
                            }
                        }
                    });
                },
                span { class: "select-value", {shown} }
                svg {
                    class: "select-caret",
                    view_box: "0 0 10 6",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "1.5",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    path { d: "M1 1l4 4 4-4" }
                }
            }
            if open() {
                // Catches presses in the moment before the page-wide watcher is armed
                // (and wherever the watcher is unavailable).
                div {
                    class: "select-backdrop",
                    onpointerdown: move |event| {
                        event.stop_propagation();
                        open.set(false);
                    },
                    onclick: move |event| event.stop_propagation(),
                }
                if let Some(place) = place() {
                    div { id: "{anchor_id}-pop", class: "select-pop", style: "{place.style()}",
                        for choice in choices {
                            {
                                let picked = choice.value == current;
                                let next = choice.value.clone();
                                let label = choice.label.clone();
                                rsx! {
                                    button {
                                        key: "{choice.value}",
                                        class: if picked { "current" } else { "" },
                                        r#type: "button",
                                        onclick: move |event| {
                                            event.stop_propagation();
                                            open.set(false);
                                            on_change.call(next.clone());
                                        },
                                        span { class: "select-mark", if picked { "✓" } }
                                        span { class: "select-label", {label} }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Why a watcher ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outside {
    /// The user pressed outside the list, pressed Escape, or left the window.
    Dismiss,
    /// A press arrived while the list was not on the page (it closed, or has not
    /// been drawn yet). The list may still be open and needs a new watcher.
    Gone,
    /// A newer watcher took over, or the page could not run the watcher.
    Replaced,
}

impl Outside {
    fn from_verdict(verdict: &str) -> Self {
        match verdict {
            "dismiss" => Self::Dismiss,
            "gone" => Self::Gone,
            _ => Self::Replaced,
        }
    }
}

/// What to do once a watcher ended: keep watching only when the list is still
/// open and the watcher ended without having seen it.
fn rearm(outcome: Outside, still_open: bool) -> bool {
    outcome == Outside::Gone && still_open
}

/// Resolves when the open list should close: a press outside it and its button,
/// Escape, a resize, or the window losing focus (a click on the title bar or in
/// another application never reaches the page as a press).
///
/// A press outside is cancelled in the page together with the click that
/// follows it. Cancelling only the press is not enough: the list sits inside a
/// `<label>`, and a click on the label's text is forwarded to the button, which
/// would open the list again a moment after it closed.
async fn watch_outside(id: &str) -> Outside {
    let mut code = dioxus::document::eval(
        r#"
        const id = await dioxus.recv();
        const verdict = await new Promise((resolve) => {
            const previous = window.__xsftpSelectClose;
            if (previous) previous.stop('replaced');
            let settled = false;
            const stop = (verdict) => {
                if (settled) return;
                settled = true;
                window.removeEventListener('pointerdown', onPress, true);
                window.removeEventListener('mousedown', onPress, true);
                window.removeEventListener('keydown', onKey, true);
                window.removeEventListener('blur', onLeave, true);
                window.removeEventListener('resize', onLeave, true);
                if (window.__xsftpSelectClose && window.__xsftpSelectClose.stop === stop) window.__xsftpSelectClose = null;
                resolve(verdict);
            };
            const swallowNextClick = () => {
                const swallow = (event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    event.stopImmediatePropagation();
                    window.removeEventListener('click', swallow, true);
                };
                window.addEventListener('click', swallow, true);
                setTimeout(() => window.removeEventListener('click', swallow, true), 500);
            };
            const onPress = (event) => {
                const pop = document.getElementById(id + '-pop');
                if (!pop) { stop('gone'); return; }
                const button = document.getElementById(id);
                const target = event.target;
                if (target && ((pop.contains && pop.contains(target)) || (button && button.contains(target)))) return;
                event.preventDefault();
                event.stopPropagation();
                swallowNextClick();
                stop('dismiss');
            };
            const onKey = (event) => { if (event.key === 'Escape') stop('dismiss'); };
            const onLeave = (event) => { if (event.target === window) stop('dismiss'); };
            window.__xsftpSelectClose = { stop };
            window.addEventListener('pointerdown', onPress, true);
            window.addEventListener('mousedown', onPress, true);
            window.addEventListener('keydown', onKey, true);
            window.addEventListener('blur', onLeave, true);
            window.addEventListener('resize', onLeave, true);
        });
        dioxus.send(verdict);
        "#,
    );
    if code.send(id).is_err() {
        return Outside::Replaced;
    }
    Outside::from_verdict(&code.recv::<String>().await.unwrap_or_default())
}

async fn measure(id: &str) -> Option<Anchor> {
    let mut code = dioxus::document::eval(
        r#"
        const id = await dioxus.recv();
        const node = document.getElementById(id);
        if (!node) { dioxus.send([]); return; }
        const rect = node.getBoundingClientRect();
        let originX = 0, originY = 0;
        for (let el = node.parentElement; el && el !== document.documentElement; el = el.parentElement) {
            const style = getComputedStyle(el);
            const backdrop = style.backdropFilter || style.webkitBackdropFilter || "none";
            if (style.transform !== "none" || style.filter !== "none" || backdrop !== "none") {
                const box = el.getBoundingClientRect();
                originX = box.left;
                originY = box.top;
                break;
            }
        }
        dioxus.send([rect.left, rect.top, rect.bottom, rect.width, originX, originY, window.innerHeight]);
        "#,
    );
    if code.send(id).is_err() {
        return None;
    }
    Anchor::decode(&code.recv::<Vec<f64>>().await.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anchor(bottom: f64, viewport: f64) -> Anchor {
        Anchor { left: 100.0, top: bottom - 30.0, bottom, width: 180.0, origin_x: 0.0, origin_y: 0.0, viewport_height: viewport }
    }

    #[test]
    fn the_list_opens_below_the_button_when_it_fits() {
        let place = PopupPlace::at(&anchor(100.0, 800.0), 3);
        assert!(!place.upward);
        assert_eq!(place.top, 104.0);
        assert_eq!((place.left, place.width), (100.0, 180.0));
        assert!(!place.style().contains("translateY"));
    }

    #[test]
    fn the_list_opens_above_the_button_when_the_bottom_is_too_close() {
        let place = PopupPlace::at(&anchor(780.0, 800.0), 8);
        assert!(place.upward);
        assert_eq!(place.top, 746.0);
        assert!(place.style().contains("translateY(-100%)"));
    }

    #[test]
    fn coordinates_are_relative_to_the_dialog_that_clips_fixed_children() {
        let mut anchor = anchor(500.0, 800.0);
        anchor.origin_x = 40.0;
        anchor.origin_y = 60.0;
        let place = PopupPlace::at(&anchor, 2);
        assert_eq!((place.left, place.top), (60.0, 444.0));
    }

    #[test]
    fn verdicts_from_the_page_map_to_outcomes() {
        assert_eq!(Outside::from_verdict("dismiss"), Outside::Dismiss);
        assert_eq!(Outside::from_verdict("gone"), Outside::Gone);
        assert_eq!(Outside::from_verdict("replaced"), Outside::Replaced);
        assert_eq!(Outside::from_verdict(""), Outside::Replaced, "a failed script must not look like a dismissal");
    }

    #[test]
    fn a_watcher_is_re_armed_only_if_it_missed_a_list_that_is_still_open() {
        assert!(rearm(Outside::Gone, true));
        assert!(!rearm(Outside::Gone, false));
        assert!(!rearm(Outside::Dismiss, true));
        assert!(!rearm(Outside::Replaced, true));
    }

    #[test]
    fn a_measurement_needs_all_seven_numbers() {
        assert!(Anchor::decode(&[1.0, 2.0, 3.0]).is_none());
        let anchor = Anchor::decode(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]).expect("seven numbers");
        assert_eq!((anchor.left, anchor.viewport_height), (1.0, 7.0));
    }
}
