use std::collections::BTreeSet;

use zgui::prelude::*;
use zgui_ui::data_table::ColumnResizerProps;
use zgui_ui_icons::prelude::*;

use super::{Browser, Sort, ARROW_DOWN, ARROW_UP};
use crate::i18n::{tf, tr};

const MIN_NAME: f32 = 120.0;
const MIN_WIDTH: f32 = 48.0;
const DEFAULT_SIZE: f32 = 78.0;
const DEFAULT_DATE: f32 = 148.0;

mod scroll;
pub(super) use scroll::ListScrollbars;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ColumnWidths([Option<f32>; 3]);

impl ColumnWidths {
    fn index(column: Sort) -> usize {
        match column {
            Sort::Name => 0,
            Sort::Size => 1,
            Sort::Modified => 2,
        }
    }

    fn set(&mut self, column: Sort, width: f32) {
        if width.is_finite() {
            let minimum = if column == Sort::Name {
                MIN_NAME
            } else {
                MIN_WIDTH
            };
            self.0[Self::index(column)] = Some(width.max(minimum).ceil());
        }
    }

    fn width(self, column: Sort) -> f32 {
        self.0[Self::index(column)].unwrap_or(match column {
            Sort::Name => MIN_NAME,
            Sort::Size => DEFAULT_SIZE,
            Sort::Modified => DEFAULT_DATE,
        })
    }

    fn row_min_width(self) -> f32 {
        self.width(Sort::Name) + self.width(Sort::Size) + self.width(Sort::Modified) + 44.0
    }
}

pub(super) fn styles(columns: RwSignal<ColumnWidths>) -> Attrs {
    use zgui::view::CustomPropertyName;
    Attrs::new()
        .custom_property(CustomPropertyName::new("xs-file-name-grow"), move || {
            Some(
                if columns.get().0[0].is_some() {
                    "0"
                } else {
                    "1"
                }
                .into(),
            )
        })
        .custom_property(CustomPropertyName::new("xs-file-name-width"), move || {
            Some(format!("{}px", columns.get().0[0].unwrap_or(0.0)))
        })
        .custom_property(CustomPropertyName::new("xs-file-size-width"), move || {
            Some(format!("{}px", columns.get().width(Sort::Size)))
        })
        .custom_property(CustomPropertyName::new("xs-file-date-width"), move || {
            Some(format!("{}px", columns.get().width(Sort::Modified)))
        })
        .custom_property(
            CustomPropertyName::new("xs-file-row-min-width"),
            move || Some(format!("{}px", columns.get().row_min_width())),
        )
}

#[component]
pub(super) fn ColumnHeader(
    browser: Browser,
    column: Sort,
    label: &'static str,
    class: &'static str,
) -> impl IntoView {
    let header = NodeRef::new();
    let probe = NodeRef::new();
    let sort_attrs = Attrs::new().a11y_from(A11yBinding::new(Role::Button).label(label));
    let pending = RwSignal::new_local(None::<String>);
    let measured = probe.observe_border_size_while(move || pending.with(Option::is_some));
    crate::native::track(move || {
        if pending.with(Option::is_some) && probe.get().is_some() {
            if let Some(size) = measured.get() {
                let width = size.width.0 / probe.scale().max(0.01);
                if width > 0.0 {
                    // Reserve the file icon/gap or the sorting arrow, plus breathing room.
                    let extra = if column == Sort::Name { 32.0 } else { 23.0 };
                    browser
                        .columns
                        .update(|columns| columns.set(column, width + extra));
                    pending.set(None);
                }
            }
        }
    });
    view! {
        box(class = class, class = "file-column", node_ref = header) {
            control(class = "file-sort", tabindex = Focus::Sequential, {..sort_attrs},
                on:click = move |_| {
                    browser.order.update(|(current, asc)| {
                        if *current == column { *asc = !*asc; } else { *current = column; *asc = true; }
                    });
                    browser.anchor.set(None);
                }
            ) {
                text { {label} }
                if move || browser.order.get().0 == column {
                    Icon(icon = Signal::derive_local(move || if browser.order.get().1 { ARROW_UP } else { ARROW_DOWN }), size = IconSize::Sm)
                }
            }
            ColumnResizer(header = header, label = label, class = "file-column-grip",
                a11y:label = tf("Resize {column}", &[("column", label.to_owned())]),
                attr:title = {tr("Drag to resize; double-click to fit contents")},
                on:pointer_down:capture = move |event| {
                    if event.button.is_some_and(|button| button != zgui::vocab::PointerButton::Primary) {
                        event.prevent_default();
                        event.stop_immediate_propagation();
                    }
                },
                on_resize = UnsyncCallback::new(move |width| {
                    browser.columns.update(|columns| columns.set(column, width));
                }),
                on_reset = UnsyncCallback::new(move |()| pending.set(Some(contents(browser, column, label))))
            )
            if move || pending.with(Option::is_some) {
                text(node_ref = probe, class = "file-column-probe", class:numeric = column != Sort::Name, a11y:hidden = true) {
                    {move || pending.get().unwrap_or_default()}
                }
            }
        }
    }
}

// Measure one intrinsic-width text block with the actual UI font. Include rows
// outside the virtual viewport and deduplicate size/date strings before shaping.
fn contents(browser: Browser, column: Sort, label: &str) -> String {
    let mut values = BTreeSet::from([label.to_owned()]);
    browser.sort_rows.with_untracked(|indexes| {
        browser.with_entries_untracked(|entries| {
            for &index in indexes {
                let entry = &entries[index];
                let value = match column {
                    Sort::Name => entry.name.clone(),
                    Sort::Size => entry
                        .size
                        .filter(|_| !entry.is_dir)
                        .map(crate::format::format_bytes)
                        .unwrap_or_default(),
                    Sort::Modified => entry.modified.clone().unwrap_or_default(),
                };
                values.insert(value.replace(['\r', '\n', '\t'], " "));
            }
        })
    });
    values.into_iter().collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_keep_the_name_flexible_until_resized_and_preserve_other_columns() {
        let mut widths = ColumnWidths::default();
        assert_eq!(widths.row_min_width(), 390.0);
        widths.set(Sort::Name, 277.2);
        assert_eq!(widths.0, [Some(278.0), None, None]);
        assert_eq!(widths.width(Sort::Size), DEFAULT_SIZE);
        widths.set(Sort::Size, -10.0);
        widths.set(Sort::Modified, 190.1);
        assert_eq!(widths.0, [Some(278.0), Some(MIN_WIDTH), Some(191.0)]);
        assert_eq!(widths.row_min_width(), 561.0);
        widths.set(Sort::Name, 0.0);
        assert_eq!(widths.width(Sort::Name), MIN_NAME);
        widths.set(Sort::Name, f32::NAN);
        assert_eq!(widths.width(Sort::Name), MIN_NAME);
    }
}
