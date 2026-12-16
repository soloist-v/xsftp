use std::collections::BTreeSet;

use xsftp_core::{paths, ClipItem, ClipOp};
use zgui::geom::{Css, CssPx, Point};
use zgui::prelude::*;
use zgui::view::events::PointerUp;
use zgui::vocab::{Modifiers, PointerButton, PointerEvent, PointerId};
use zgui_ui_icons::IconData;

use super::{clip_items, Browser, DRAG_DISTANCE};
use crate::file_icon::kind_for;
use crate::native::file_icon::glyph;

#[derive(Clone)]
pub(in crate::native) struct FileDragPreview {
    pub(in crate::native) label: String,
    pub(in crate::native) icon: IconData,
    pub(in crate::native) count: usize,
}

struct Gesture {
    pointer: PointerId,
    start: Point<CssPx, Css>,
    active: bool,
    browser: Browser,
    source_tab: String,
    directory: String,
    items: Vec<ClipItem>,
    paths: BTreeSet<String>,
    preview: FileDragPreview,
    anchor: Option<usize>,
}

#[derive(Clone, Copy)]
pub(in crate::native) struct FileDrag {
    gesture: RwSignal<Option<Gesture>, LocalStorage>,
    position: RwSignal<Point<CssPx, Css>>,
}

impl FileDrag {
    pub(in crate::native) fn new() -> Self {
        Self {
            gesture: RwSignal::new_local(None),
            position: RwSignal::new(Point::new(CssPx(0.0), CssPx(0.0))),
        }
    }

    pub(super) fn current() -> Self {
        use_local_context::<Self>().expect("workspace file drag")
    }

    pub(super) fn arm(self, browser: Browser, index: usize, event: &PointerEvent) {
        let Some(entry) = browser.item_untracked(index) else {
            return;
        };
        let selected = browser
            .chosen
            .with_untracked(|paths| paths.contains(&entry.path));
        let entries = if selected {
            browser.selected()
        } else {
            vec![entry.clone()]
        };
        let preview_entry = entries.first().unwrap_or(&entry);
        let preview = FileDragPreview {
            label: preview_entry.name.clone(),
            icon: glyph(kind_for(&preview_entry.name, preview_entry.is_dir)),
            count: entries.len(),
        };
        let paths = entries.iter().map(|item| item.path.clone()).collect();
        let source_tab = browser.tab.with_value(|tab| tab.id.clone());
        let items = browser
            .session
            .with_value(|session| clip_items(&session.id, &entries));
        self.position.set(event.position);
        self.gesture.set(Some(Gesture {
            pointer: event.id,
            start: event.position,
            active: false,
            browser,
            source_tab,
            directory: browser.path(),
            items,
            paths,
            preview,
            anchor: (!selected).then_some(index),
        }));
    }

    pub(in crate::native) fn active(self) -> bool {
        self.gesture
            .with(|gesture| gesture.as_ref().is_some_and(|drag| drag.active))
    }

    pub(super) fn in_progress(self) -> bool {
        self.gesture.with_untracked(Option::is_some)
    }

    pub(in crate::native) fn preview(self) -> Option<FileDragPreview> {
        self.gesture.with(|gesture| {
            gesture
                .as_ref()
                .filter(|drag| drag.active)
                .map(|drag| drag.preview.clone())
        })
    }

    pub(in crate::native) fn position(self) -> Point<CssPx, Css> {
        self.position.get()
    }

    pub(super) fn is_dragging_path(self, tab_id: &str, path: &str) -> bool {
        self.gesture.with(|gesture| {
            gesture.as_ref().is_some_and(|drag| {
                drag.active && drag.source_tab == tab_id && drag.paths.contains(path)
            })
        })
    }

    pub(in crate::native) fn advance(self, event: &PointerEvent) -> bool {
        let Some((active, distance)) = self.gesture.with_untracked(|gesture| {
            let drag = gesture.as_ref().filter(|drag| drag.pointer == event.id)?;
            let dx = event.position.x.0 - drag.start.x.0;
            let dy = event.position.y.0 - drag.start.y.0;
            Some((drag.active, dx.hypot(dy)))
        }) else {
            return false;
        };
        if active {
            self.position.set(event.position);
            return true;
        }
        if distance < DRAG_DISTANCE {
            return false;
        }
        self.position.set(event.position);
        self.gesture.update(|gesture| {
            if let Some(drag) = gesture {
                drag.active = true;
                if let Some(anchor) = drag.anchor {
                    drag.browser
                        .chosen
                        .try_set(drag.items.iter().map(|item| item.path.clone()).collect());
                    drag.browser.anchor.try_set(Some(anchor));
                }
            }
        });
        true
    }

    pub(in crate::native) fn cancel(self) -> bool {
        self.gesture
            .try_update(|gesture| gesture.take().is_some())
            .unwrap_or(false)
    }

    pub(in crate::native) fn cancel_pointer(self, pointer: PointerId) {
        if self
            .gesture
            .with_untracked(|gesture| gesture.as_ref().is_some_and(|drag| drag.pointer == pointer))
        {
            self.cancel();
        }
    }

    pub(super) fn drop_on(
        self,
        browser: Browser,
        event: &EventCx<'_, PointerUp>,
        folder: impl FnOnce() -> Option<String>,
    ) {
        if event.button != Some(PointerButton::Primary)
            || !self.gesture.with_untracked(|gesture| {
                gesture
                    .as_ref()
                    .is_some_and(|drag| drag.active && drag.pointer == event.id)
            })
        {
            return;
        }
        let Some(drag) = self.gesture.try_update(Option::take).flatten() else {
            return;
        };
        // The source tab may have been closed or navigated while the button was down.
        let Some(source_tab) = drag.browser.tab.try_get_value() else {
            return;
        };
        if source_tab.path.get_untracked() != drag.directory {
            return;
        }
        let app = browser.app;
        let dest_id = browser.session.with_value(|session| session.id.clone());
        let (Some(source), Some(dest)) = (
            app.app.session(&source_tab.session),
            app.app.session(&dest_id),
        ) else {
            return;
        };
        let directory = folder().unwrap_or_else(|| browser.path());
        let same = source.same_endpoint(&dest);
        if directory.is_empty()
            || same && paths::same_path(&source.protocol, &drag.directory, &directory)
        {
            return;
        }
        let op = operation(same, event.modifiers);
        let items = drag.items;
        app.focused.set(browser.tab.with_value(|tab| tab.pane));
        let core = app.core();
        app.run(
            async move { core.transfer(op, &items, &dest_id, &directory).await },
            move |()| app.refresh_tasks(),
        );
    }
}

fn operation(same_endpoint: bool, modifiers: Modifiers) -> ClipOp {
    if modifiers.control() || modifiers.meta() {
        ClipOp::Copy
    } else if modifiers.shift() || same_endpoint {
        ClipOp::Cut
    } else {
        ClipOp::Copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_move_on_the_same_endpoint_and_honor_release_modifiers() {
        assert_eq!(operation(true, Modifiers::NONE), ClipOp::Cut);
        assert_eq!(operation(false, Modifiers::NONE), ClipOp::Copy);
        assert_eq!(operation(false, Modifiers::SHIFT), ClipOp::Cut);
        assert_eq!(operation(true, Modifiers::CONTROL), ClipOp::Copy);
        assert_eq!(operation(true, Modifiers::META), ClipOp::Copy);
        assert_eq!(
            operation(false, Modifiers::SHIFT | Modifiers::CONTROL),
            ClipOp::Copy
        );
    }
}
