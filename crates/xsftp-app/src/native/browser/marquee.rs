use std::{collections::BTreeSet, ops::Range};

use zgui::geom::{Css, CssPx, Point, Rect, Size};
use zgui::prelude::*;
use zgui::vocab::{Modifiers, PointerButton, PointerEvent, PointerId, PointerKind};

use super::{Browser, DRAG_DISTANCE, ROW_HEIGHT};

struct Selection {
    browser: Browser,
    pointer: PointerId,
    start: Point<CssPx, Css>,
    start_y: f32,
    position: Point<CssPx, Css>,
    modifiers: Modifiers,
    initial: Option<(BTreeSet<String>, Option<usize>)>,
    rows: Option<Range<usize>>,
}

#[derive(Clone, Copy)]
pub(in crate::native) struct Marquee(StoredValue<Option<Selection>, LocalStorage>);

impl Marquee {
    pub(in crate::native) fn new() -> Self {
        Self(StoredValue::new_local(None))
    }

    pub(super) fn current() -> Self {
        use_local_context::<Self>().expect("workspace marquee")
    }

    pub(super) fn arm(self, browser: Browser, event: &PointerEvent, modifiers: Modifiers) {
        if !event.primary
            || event.kind != PointerKind::Mouse
            || event.button != Some(PointerButton::Primary)
        {
            return;
        }
        let Some((port, offset)) = scrollport(browser) else {
            return;
        };
        // The scrollport excludes the scrollbar, which owns presses in its gutter.
        if port.contains(event.position) {
            let start_y = event.position.y.0 - port.top().0 + offset;
            let blank = start_y >= browser.sort_rows.with_untracked(Vec::len) as f32 * ROW_HEIGHT;
            let initial =
                if blank && !modifiers.control() && !modifiers.meta() && !modifiers.shift() {
                    let initial = (
                        browser
                            .chosen
                            .try_update(std::mem::take)
                            .unwrap_or_default(),
                        browser.anchor.get_untracked(),
                    );
                    browser.anchor.set(None);
                    Some(initial)
                } else {
                    None
                };
            self.0.set_value(Some(Selection {
                browser,
                pointer: event.id,
                start: event.position,
                start_y,
                position: event.position,
                modifiers,
                initial,
                rows: None,
            }));
        }
    }

    pub(in crate::native) fn advance(self, event: &PointerEvent) -> bool {
        self.0
            .try_update_value(|selection| {
                let Some(selection) = selection.as_mut().filter(|drag| drag.pointer == event.id)
                else {
                    return false;
                };
                let delta = event.position - selection.start;
                if selection.rows.is_none() && delta.x.0.hypot(delta.y.0) < DRAG_DISTANCE {
                    return false;
                }
                selection.position = event.position;
                selection.update(None);
                true
            })
            .unwrap_or(false)
    }

    pub(super) fn scrolled(self, browser: Browser, offset: f32) {
        self.0.try_update_value(|selection| {
            if let Some(selection) = selection
                .as_mut()
                .filter(|drag| drag.browser.viewport == browser.viewport && drag.rows.is_some())
            {
                selection.update(Some(offset));
            }
        });
    }

    pub(in crate::native) fn finish(self, pointer: PointerId) {
        self.end(|drag| drag.pointer == pointer);
    }

    pub(super) fn finish_browser(self, browser: Browser) {
        self.end(|drag| drag.browser.viewport == browser.viewport);
    }

    pub(super) fn in_progress(self, browser: Browser) -> bool {
        self.0.with_value(|selection| {
            selection
                .as_ref()
                .is_some_and(|drag| drag.browser.viewport == browser.viewport)
        })
    }

    pub(in crate::native) fn cancel(self) -> bool {
        let Some(selection) = self.end(|_| true) else {
            return false;
        };
        if let Some((chosen, anchor)) = selection.initial {
            selection.browser.chosen.try_set(chosen);
            selection.browser.anchor.try_set(anchor);
        }
        true
    }

    fn end(self, matches: impl FnOnce(&Selection) -> bool) -> Option<Selection> {
        let selection = self
            .0
            .try_update_value(|slot| slot.take_if(|drag| matches(drag)))
            .flatten()?;
        selection.browser.marquee_box.try_set(None);
        Some(selection)
    }
}

impl Selection {
    fn update(&mut self, new_offset: Option<f32>) {
        let browser = self.browser;
        let Some((port, offset)) = scrollport(browser) else {
            return;
        };
        let offset = new_offset.unwrap_or(offset);
        let local_x = |x: CssPx| CssPx((x.0 - port.left().0).clamp(0.0, port.width().0));
        let local_y = |y: f32| CssPx(y.clamp(0.0, port.height().0));
        let start = Point::new(local_x(self.start.x), local_y(self.start_y - offset));
        let end = Point::new(
            local_x(self.position.x),
            local_y(self.position.y.0 - port.top().0),
        );
        browser
            .marquee_box
            .set(Some(Rect::from_corners(start, end)));

        // Index the sorted listing directly so rows outside the virtual list's window count too.
        let end_y = end.y.0 + offset;
        let first = (self.start_y.min(end_y) / ROW_HEIGHT).floor() as usize;
        let last = (self.start_y.max(end_y) / ROW_HEIGHT).ceil() as usize;
        let count = browser.sort_rows.with_untracked(Vec::len);
        let rows = first.min(count)..last.max(first.saturating_add(1)).min(count);
        if self.rows.as_ref() == Some(&rows) {
            return;
        }
        let (initial, _) = self.initial.get_or_insert_with(|| {
            (
                browser.chosen.get_untracked(),
                browser.anchor.get_untracked(),
            )
        });
        let toggle = self.modifiers.control() || self.modifiers.meta();
        let mut chosen = if toggle || self.modifiers.shift() {
            initial.clone()
        } else {
            BTreeSet::new()
        };
        browser.sort_rows.with_untracked(|indexes| {
            browser.with_entries_untracked(|items| {
                for &index in &indexes[rows.clone()] {
                    let path = &items[index].path;
                    if !toggle || !chosen.remove(path) {
                        chosen.insert(path.clone());
                    }
                }
            });
        });
        let start_row = (self.start_y / ROW_HEIGHT).floor() as usize;
        let anchor = (!rows.is_empty()).then(|| start_row.min(rows.end - 1));
        browser.chosen.set(chosen);
        browser.anchor.set(anchor);
        self.rows = Some(rows);
    }
}

fn scrollport(browser: Browser) -> Option<(Rect<CssPx, Css>, f32)> {
    let bounds = browser.viewport.window_bounds()?;
    let scale = browser.viewport.scale();
    let scroll = browser.viewport.scroll_position();
    let port = Rect::new(
        Point::new(
            CssPx(bounds.left().0 / scale),
            CssPx(bounds.top().0 / scale),
        ),
        Size::new(
            CssPx(scroll.scrollport.width.0 / scale),
            CssPx(scroll.scrollport.height.0 / scale),
        ),
    );
    Some((port, scroll.offset.y.0 / scale))
}
