use zgui::geom::{DevicePx, Point};
use zgui::prelude::*;
use zgui::vocab::{PointerButton, PointerEvent, PointerId};

#[derive(Clone, Copy)]
pub(in crate::native::browser) struct ListScrollbars {
    viewport: NodeRef,
    held: StoredValue<Option<Held>, LocalStorage>,
}

struct Held {
    pointer: PointerId,
    // None for a track press: it pages once and never becomes a thumb drag.
    drag: Option<Drag>,
}

struct Drag {
    vertical: bool,
    start: f32,
    offset: f32,
    travel: f32,
    limit: f32,
}

impl ListScrollbars {
    pub(in crate::native::browser) fn new(viewport: NodeRef) -> Self {
        Self {
            viewport,
            held: StoredValue::new_local(None),
        }
    }

    // Overflowing virtual rows can be hit through zgui's native scrollbars.
    // Claim both gutters before row selection or file dragging.
    pub(in crate::native::browser) fn press(self, event: &PointerEvent) -> bool {
        if event.button != Some(PointerButton::Primary) || !event.primary {
            return false;
        }
        let Some(bounds) = self.viewport.window_bounds() else {
            return false;
        };
        let scale = self.viewport.scale();
        let scroll = self.viewport.scroll_position();
        let x = event.position.x.0 * scale - bounds.left().0;
        let y = event.position.y.0 * scale - bounds.top().0;
        if x < 0.0 || y < 0.0 || x >= bounds.width().0 || y >= bounds.height().0 {
            return false;
        }
        let (vertical, at, length, reach, offset, start) = if x >= scroll.scrollport.width.0 {
            (
                true,
                y,
                scroll.scrollport.height.0,
                scroll.content_size.height.0,
                scroll.offset.y.0,
                event.position.y.0,
            )
        } else if y >= scroll.scrollport.height.0 {
            (
                false,
                x,
                scroll.scrollport.width.0,
                scroll.content_size.width.0,
                scroll.offset.x.0,
                event.position.x.0,
            )
        } else {
            return false;
        };
        let limit = (reach - length).max(0.0);
        if limit <= 0.0 || length <= 0.0 {
            return false;
        }
        // Same geometry as zgui's native, unpadded scrollbar.
        let thumb = (length * length / (length + limit)).clamp(20.0_f32.min(length), length);
        let travel = length - thumb;
        let near = travel * (offset / limit).clamp(0.0, 1.0);
        let drag = if at >= near && at < near + thumb && travel > 0.0 {
            Some(Drag {
                vertical,
                start,
                offset,
                travel,
                limit,
            })
        } else {
            self.move_to(offset + if at < near { -length } else { length }, vertical);
            None
        };
        self.held.set_value(Some(Held {
            pointer: event.id,
            drag,
        }));
        true
    }

    pub(in crate::native::browser) fn advance(self, event: &PointerEvent) -> bool {
        self.held.with_value(|held| {
            let Some(held) = held.as_ref().filter(|held| held.pointer == event.id) else {
                return false;
            };
            if let Some(drag) = &held.drag {
                let at = if drag.vertical {
                    event.position.y.0
                } else {
                    event.position.x.0
                };
                let next = drag.offset
                    + (at - drag.start) * self.viewport.scale() * drag.limit / drag.travel;
                self.move_to(next.clamp(0.0, drag.limit), drag.vertical);
            }
            true
        })
    }

    pub(in crate::native::browser) fn finish(self, pointer: PointerId) -> bool {
        self.held
            .try_update_value(|held| held.take_if(|held| held.pointer == pointer))
            .flatten()
            .is_some()
    }

    fn move_to(self, to: f32, vertical: bool) {
        let offset = self.viewport.scroll_position().offset;
        self.viewport.scroll_to(
            ScrollTarget::Offset(if vertical {
                Point::new(offset.x, DevicePx(to))
            } else {
                Point::new(DevicePx(to), offset.y)
            }),
            ScrollBehavior::Instant,
        );
    }
}
