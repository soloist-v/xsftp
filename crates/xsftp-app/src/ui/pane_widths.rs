//! Pane widths, and the divider drag that changes them.
//!
//! Widths are kept as flex weights: each pane gets `flex: <weight> 1 0px`, and the
//! weights are the panes' pixel widths when last measured. The weights then split the
//! window the same way at any window size. The rule for a divider is local: moving it
//! trades width between the two panes next to it and nothing else changes, so their
//! combined width stays what it was.
//!
//! No stored weights (an empty list), or a list that does not match the number of
//! panes, means every pane is the same width.

use std::cell::RefCell;
use std::rc::Rc;

use dioxus::prelude::*;

use super::layout::pane_order;
use super::pointer;
use super::state::Shell;

/// The narrowest a pane may be dragged to, in CSS pixels.
pub const MIN_PANE_WIDTH: f64 = 160.0;

/// New widths after moving the divider right of pane `divider` by `delta` pixels
/// (negative moves it left). Only that pane and its right neighbour change, and
/// together they keep their total; neither goes under `min` (or half the total
/// when the two are already narrower than `2 * min`).
pub fn resize_pair(widths: &[f64], divider: usize, delta: f64, min: f64) -> Option<Vec<f64>> {
    let (left, right) = (*widths.get(divider)?, *widths.get(divider + 1)?);
    if !widths.iter().all(|width| width.is_finite() && *width > 0.0) || !delta.is_finite() {
        return None;
    }
    let total = left + right;
    let floor = min.min(total / 2.0);
    let new_left = (left + delta).clamp(floor, total - floor);
    let mut resized = widths.to_vec();
    resized[divider] = new_left;
    resized[divider + 1] = total - new_left;
    Some(resized)
}

/// The inline style of the pane at `place` (0-based, from the left) of `count` panes;
/// empty while the panes share the window equally.
pub fn pane_style(widths: &[f64], place: Option<usize>, count: usize) -> String {
    if widths.len() != count {
        return String::new();
    }
    match place.and_then(|place| widths.get(place)) {
        Some(weight) if weight.is_finite() && *weight > 0.0 => format!("flex: {weight:.3} 1 0px;"),
        _ => String::new(),
    }
}

/// Resize visible neighbours without replacing a collapsed pane's remembered
/// weight with the narrow rail's pixel width.
fn resize_visible(weights: &[f64], measured: &[f64], collapsed: &[bool], divider: usize, delta: f64) -> Option<Vec<f64>> {
    if weights.len() != measured.len() || collapsed.len() != measured.len()
        || *collapsed.get(divider)? || *collapsed.get(divider + 1)?
        || !weights.iter().all(|weight| weight.is_finite() && *weight > 0.0)
    { return None; }
    let resized = resize_pair(measured, divider, delta, MIN_PANE_WIDTH)?;
    if !collapsed.contains(&true) { return Some(resized); }
    let total_weight: f64 = weights.iter().zip(collapsed).filter(|(_, hidden)| !**hidden).map(|(weight, _)| weight).sum();
    let visible_width: f64 = resized.iter().zip(collapsed).filter(|(_, hidden)| !**hidden).map(|(width, _)| width).sum();
    Some(resized.iter().enumerate().map(|(at, width)| {
        if collapsed[at] { weights[at] } else { width * total_weight / visible_width }
    }).collect())
}

/// What a divider drag has seen so far.
struct Gesture {
    /// Pane widths when the press began; unknown until the page has measured them.
    start: Option<Vec<f64>>,
    x: f64,
    finished: bool,
}

/// Starts following the pointer for the divider right of pane `divider`.
pub fn press(mut shell: Shell, divider: usize, x: f64, y: f64, pointer_id: i32) {
    let order = pane_order(&shell.tabs.peek());
    let collapsed: Vec<_> = order.iter().map(|pane| shell.pane_collapsed.peek().contains(pane)).collect();
    if collapsed.get(divider).copied().unwrap_or(true) || collapsed.get(divider + 1).copied().unwrap_or(true) { return; }
    let weights = if shell.pane_widths.peek().len() == order.len() {
        shell.pane_widths.peek().clone()
    } else { vec![1.0; order.len()] };
    let gesture = Rc::new(RefCell::new(Gesture { start: None, x, finished: false }));
    shell.pane_resizing.set(true);

    let apply = move |mut shell: Shell, gesture: &Gesture| {
        let Some(start) = &gesture.start else {
            return;
        };
        if pane_order(&shell.tabs.peek()) != order { return; }
        if let Some(widths) = resize_visible(&weights, start, &collapsed, divider, gesture.x - x) {
            shell.pane_widths.set(widths);
        }
    };

    let measured = Rc::clone(&gesture);
    let apply_measured = apply.clone();
    spawn(async move {
        let widths = measure().await.filter(|widths| widths.len() == pane_order(&shell.tabs.peek()).len());
        let mut gesture = measured.borrow_mut();
        gesture.start = widths;
        apply_measured(shell, &gesture);
    });

    pointer::follow(pointer_id, x, y, move |pointer| {
        let mut gesture = gesture.borrow_mut();
        if gesture.finished {
            return;
        }
        gesture.x = pointer.x;
        apply(shell, &gesture);
        if pointer.is_final() || !pointer.primary_held {
            gesture.finished = true;
            shell.pane_resizing.set(false);
        }
    });
}

/// The panes' current widths, left to right.
async fn measure() -> Option<Vec<f64>> {
    let mut code = dioxus::document::eval(
        r#"
        dioxus.send([...document.querySelectorAll('[data-xsftp-pane]')].map((pane) => pane.getBoundingClientRect().width));
        "#,
    );
    code.recv::<Vec<f64>>().await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(widths: &[f64]) -> f64 {
        widths.iter().sum()
    }

    #[test]
    fn a_divider_trades_width_between_its_two_panes_only() {
        let resized = resize_pair(&[300.0, 300.0, 400.0], 0, 100.0, 160.0).expect("valid");
        assert_eq!(resized, vec![400.0, 200.0, 400.0]);
        let resized = resize_pair(&[300.0, 300.0, 400.0], 1, -50.0, 160.0).expect("valid");
        assert_eq!(resized, vec![300.0, 250.0, 450.0]);
    }

    #[test]
    fn the_pair_keeps_its_total() {
        for delta in [-1000.0, -37.5, 0.0, 12.0, 1000.0] {
            let resized = resize_pair(&[250.0, 350.0, 500.0], 0, delta, 160.0).expect("valid");
            assert!((sum(&resized) - 1100.0).abs() < 1e-9, "delta {delta}");
            assert!((resized[0] + resized[1] - 600.0).abs() < 1e-9, "delta {delta}");
            assert_eq!(resized[2], 500.0);
        }
    }

    #[test]
    fn neither_pane_goes_under_the_minimum() {
        assert_eq!(resize_pair(&[300.0, 300.0], 0, -1000.0, 160.0), Some(vec![160.0, 440.0]));
        assert_eq!(resize_pair(&[300.0, 300.0], 0, 1000.0, 160.0), Some(vec![440.0, 160.0]));
    }

    #[test]
    fn two_panes_too_narrow_for_the_minimum_split_evenly_at_the_limit() {
        assert_eq!(resize_pair(&[100.0, 100.0], 0, 50.0, 160.0), Some(vec![100.0, 100.0]));
    }

    #[test]
    fn nonsense_changes_nothing() {
        assert_eq!(resize_pair(&[300.0, 300.0], 1, 10.0, 160.0), None, "no pane right of the last one");
        assert_eq!(resize_pair(&[], 0, 10.0, 160.0), None);
        assert_eq!(resize_pair(&[300.0, 0.0], 0, 10.0, 160.0), None);
        assert_eq!(resize_pair(&[300.0, f64::NAN], 0, 10.0, 160.0), None);
        assert_eq!(resize_pair(&[300.0, 300.0], 0, f64::INFINITY, 160.0), None);
    }

    #[test]
    fn style_follows_the_stored_widths_only_while_they_fit_the_panes() {
        let widths = [300.0, 600.0];
        assert_eq!(pane_style(&widths, Some(1), 2), "flex: 600.000 1 0px;");
        assert_eq!(pane_style(&widths, Some(0), 3), "", "a pane was added or removed");
        assert_eq!(pane_style(&[], Some(0), 2), "", "never resized");
        assert_eq!(pane_style(&widths, None, 2), "");
        assert_eq!(pane_style(&[0.0, 600.0], Some(0), 2), "");
    }

    #[test]
    fn resizing_visible_neighbours_preserves_collapsed_widths() {
        let weights = [240.0, 300.0, 460.0];
        let resized = resize_visible(&weights, &[36.0, 380.0, 584.0], &[true, false, false], 1, 80.0).unwrap();
        assert_eq!(resized[0], 240.0);
        assert!((sum(&resized) - sum(&weights)).abs() < 1e-9);
        assert!((resized[1] / resized[2] - 460.0 / 504.0).abs() < 1e-9);
        assert!(resize_visible(&weights, &[36.0, 380.0, 584.0], &[true, false, false], 0, 40.0).is_none());
    }
}
