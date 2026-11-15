//! Follows one pointer from a press to its release with window-level listeners.
//!
//! Gestures that used to hang on `setPointerCapture` lived or died with the
//! element holding the capture: when a re-render replaced that element, or the
//! capture request lost its race with the first move, the release was never
//! seen and the drag silently did nothing. Window listeners do not depend on
//! any element, so the release is always delivered.

use dioxus::prelude::*;

/// Pointer travel, in CSS pixels, before a press counts as a drag.
pub const DRAG_DISTANCE: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Move,
    /// The button was released. The click that follows a real drag is swallowed.
    Up,
    /// The browser took the pointer away (touch scroll, window deactivation).
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerState {
    pub phase: Phase,
    pub x: f64,
    pub y: f64,
    pub shift: bool,
    /// Ctrl, or Cmd on macOS.
    pub command: bool,
    /// Whether the primary button is still down.
    pub primary_held: bool,
}

impl PointerState {
    /// Decodes the `[phase, x, y, shift, command, held]` tuple the script sends.
    fn decode(raw: &(String, f64, f64, bool, bool, bool)) -> Option<Self> {
        let phase = match raw.0.as_str() {
            "move" => Phase::Move,
            "up" => Phase::Up,
            "cancel" => Phase::Cancel,
            _ => return None,
        };
        Some(Self { phase, x: raw.1, y: raw.2, shift: raw.3, command: raw.4, primary_held: raw.5 })
    }

    pub fn is_final(&self) -> bool {
        self.phase != Phase::Move
    }
}

/// Calls `on_event` for every move of the pointer, then once for its release.
/// `(x0, y0)` is where it went down; the click after a drag longer than
/// [`DRAG_DISTANCE`] is suppressed so releasing over a row does not select it.
pub fn follow(pointer_id: i32, x0: f64, y0: f64, mut on_event: impl FnMut(PointerState) + 'static) {
    spawn(async move {
        let mut code = dioxus::document::eval(
            r#"
            const [id, x0, y0, threshold] = await dioxus.recv();
            await new Promise((resolve) => {
                let dragged = false;
                const send = (phase, e) => dioxus.send([
                    phase, e.clientX, e.clientY, e.shiftKey, e.ctrlKey || e.metaKey, (e.buttons & 1) === 1
                ]);
                const move = (e) => {
                    if (e.pointerId !== id) return;
                    if (Math.hypot(e.clientX - x0, e.clientY - y0) >= threshold) dragged = true;
                    send('move', e);
                };
                const end = (e) => {
                    if (e.pointerId !== id) return;
                    window.removeEventListener('pointermove', move, true);
                    window.removeEventListener('pointerup', end, true);
                    window.removeEventListener('pointercancel', end, true);
                    if (dragged && e.type === 'pointerup') {
                        const swallow = (ev) => { ev.stopPropagation(); ev.preventDefault(); };
                        window.addEventListener('click', swallow, true);
                        setTimeout(() => window.removeEventListener('click', swallow, true), 80);
                    }
                    send(e.type === 'pointerup' ? 'up' : 'cancel', e);
                    resolve();
                };
                window.addEventListener('pointermove', move, true);
                window.addEventListener('pointerup', end, true);
                window.addEventListener('pointercancel', end, true);
            });
            "#,
        );
        if code.send((pointer_id, x0, y0, DRAG_DISTANCE)).is_err() {
            return;
        }
        while let Ok(raw) = code.recv::<(String, f64, f64, bool, bool, bool)>().await {
            let Some(state) = PointerState::decode(&raw) else {
                continue;
            };
            let last = state.is_final();
            on_event(state);
            if last {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(phase: &str) -> (String, f64, f64, bool, bool, bool) {
        (phase.to_string(), 1.5, 2.5, true, false, true)
    }

    #[test]
    fn decodes_every_phase() {
        assert_eq!(PointerState::decode(&raw("move")).map(|s| s.phase), Some(Phase::Move));
        assert_eq!(PointerState::decode(&raw("up")).map(|s| s.phase), Some(Phase::Up));
        assert_eq!(PointerState::decode(&raw("cancel")).map(|s| s.phase), Some(Phase::Cancel));
    }

    #[test]
    fn rejects_unknown_phase_and_keeps_fields() {
        assert!(PointerState::decode(&raw("hover")).is_none());
        let state = PointerState::decode(&raw("up")).expect("known phase");
        assert_eq!((state.x, state.y, state.shift, state.command, state.primary_held), (1.5, 2.5, true, false, true));
    }

    #[test]
    fn only_move_is_not_final() {
        assert!(!PointerState::decode(&raw("move")).expect("move").is_final());
        assert!(PointerState::decode(&raw("up")).expect("up").is_final());
        assert!(PointerState::decode(&raw("cancel")).expect("cancel").is_final());
    }
}
