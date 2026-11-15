use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;

use super::state::set_alive;

pub const MIN_COLUMN_WIDTH: f64 = 48.0;

/// Stylesheet default of one grid column.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColumnSpec {
    pub default: f64,
    /// A flexible column defaults to `minmax(default, 1fr)` instead of a fixed width.
    pub flexible: bool,
}

impl ColumnSpec {
    pub const fn fixed(default: f64) -> Self {
        Self { default, flexible: false }
    }

    pub const fn flexible(minimum: f64) -> Self {
        Self {
            default: minimum,
            flexible: true,
        }
    }
}

pub fn clamp_width(width: f64) -> f64 {
    width.max(MIN_COLUMN_WIDTH).round()
}

/// `grid-template-columns` value; a column the user resized becomes fixed.
pub fn grid_template(specs: &[ColumnSpec], widths: &[Option<f64>]) -> String {
    specs
        .iter()
        .enumerate()
        .map(|(index, spec)| match widths.get(index).copied().flatten() {
            Some(width) => format!("{width}px"),
            None if spec.flexible => format!("minmax({}px, 1fr)", spec.default),
            None => format!("{}px", spec.default),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Smallest row width that keeps fixed columns from overlapping in a narrow pane.
pub fn min_row_width(specs: &[ColumnSpec], widths: &[Option<f64>], gap: f64, padding: f64) -> f64 {
    let columns: f64 = specs
        .iter()
        .enumerate()
        .map(|(index, spec)| widths.get(index).copied().flatten().unwrap_or(spec.default))
        .sum();
    columns + gap * specs.len().saturating_sub(1) as f64 + padding
}

#[derive(Clone, Copy)]
pub struct ColumnResize {
    column: usize,
    x0: f64,
    width0: f64,
}

/// Identifies the element whose `.head-cell`/`.col-grip` children are measured.
#[derive(Clone, PartialEq)]
pub struct ColumnRoot {
    pub attribute: &'static str,
    pub id: String,
}

/// Drag handle on the right edge of a header cell: drag to resize, double-click
/// to fit the column to its widest content.
#[component]
pub fn ColumnGrip(root: ColumnRoot, column: usize, on_width: EventHandler<(usize, f64)>) -> Element {
    let resize = use_signal(|| None::<ColumnResize>);
    let down_root = root.clone();
    let fit_root = root.clone();
    rsx! {
        div {
            class: "col-grip",
            onclick: |event| event.stop_propagation(),
            onpointerdown: move |event| {
                event.stop_propagation();
                if event.trigger_button() != Some(MouseButton::Primary) {
                    return;
                }
                begin_resize(resize, down_root.clone(), column, event.client_coordinates().x, event.pointer_id());
            },
            onpointermove: move |event| {
                let Some(active) = resize.peek().as_ref().copied() else {
                    return;
                };
                if !event.held_buttons().contains(MouseButton::Primary) {
                    set_alive(resize, None);
                    return;
                }
                on_width.call((active.column, active.width0 + (event.client_coordinates().x - active.x0)));
            },
            onpointerup: move |_| set_alive(resize, None),
            ondoubleclick: move |event| {
                event.stop_propagation();
                let root = fit_root.clone();
                spawn(async move {
                    if let Some(width) = fit_column(&root, column).await {
                        on_width.call((column, width));
                    }
                });
            },
        }
    }
}

/// Measures the column, captures the pointer on its grip and arms the drag.
fn begin_resize(resize: Signal<Option<ColumnResize>>, root: ColumnRoot, column: usize, x0: f64, pointer_id: i32) {
    spawn(async move {
        let mut code = dioxus::document::eval(
            r#"
            const attribute = await dioxus.recv();
            const id = await dioxus.recv();
            const column = await dioxus.recv();
            const pointerId = await dioxus.recv();
            const root = document.querySelector('[' + attribute + '="' + CSS.escape(id) + '"]');
            const cell = root && root.querySelector('.head-cell[data-col="' + column + '"]');
            const grip = cell && cell.querySelector('.col-grip');
            try { if (grip && grip.setPointerCapture) grip.setPointerCapture(pointerId); } catch (_) {}
            dioxus.send(cell ? cell.getBoundingClientRect().width : 0);
            "#,
        );
        let _ = code.send(root.attribute);
        let _ = code.send(root.id);
        let _ = code.send(column as f64);
        let _ = code.send(pointer_id);
        if let Ok(width0) = code.recv::<f64>().await {
            if width0 > 0.0 {
                set_alive(resize, Some(ColumnResize { column, x0, width0 }));
            }
        }
    });
}

/// Width that shows every cell of the column unclipped, like double-clicking a
/// column divider in Windows Explorer.
async fn fit_column(root: &ColumnRoot, column: usize) -> Option<f64> {
    let mut code = dioxus::document::eval(
        r#"
        const attribute = await dioxus.recv();
        const id = await dioxus.recv();
        const column = await dioxus.recv();
        const root = document.querySelector('[' + attribute + '="' + CSS.escape(id) + '"]');
        if (!root) { dioxus.send(0); return; }
        const cells = Array.from(root.querySelectorAll('[data-col="' + column + '"]')).slice(0, 5000);
        const probe = document.createElement('div');
        probe.style.cssText = 'position:absolute;left:-99999px;top:0;visibility:hidden;pointer-events:none;display:flex;flex-direction:column;align-items:flex-start;';
        const clones = cells.map((cell) => {
            const copy = cell.cloneNode(true);
            copy.style.cssText = 'width:max-content;max-width:none;overflow:visible;';
            probe.appendChild(copy);
            return copy;
        });
        root.appendChild(probe);
        let widest = 0;
        for (const copy of clones) widest = Math.max(widest, copy.getBoundingClientRect().width);
        root.removeChild(probe);
        dioxus.send(Math.ceil(widest) + 6);
        "#,
    );
    code.send(root.attribute).ok()?;
    code.send(root.id.clone()).ok()?;
    code.send(column as f64).ok()?;
    let width = code.recv::<f64>().await.ok()?;
    (width > 0.0).then_some(width)
}

/// Pixel widths per task column; `None` keeps the stylesheet default.
pub const TASK_COLUMN_COUNT: usize = 9;

pub const TASK_COLUMNS: [ColumnSpec; TASK_COLUMN_COUNT] = [
    ColumnSpec::fixed(72.0),
    ColumnSpec::flexible(140.0),
    ColumnSpec::fixed(150.0),
    ColumnSpec::fixed(150.0),
    ColumnSpec::fixed(150.0),
    ColumnSpec::fixed(88.0),
    ColumnSpec::fixed(96.0),
    ColumnSpec::fixed(140.0),
    ColumnSpec::fixed(190.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct TaskColumns {
    pub widths: [Option<f64>; TASK_COLUMN_COUNT],
}

impl TaskColumns {
    /// The last column holds the action buttons and keeps its width.
    pub fn with_width(mut self, column: usize, width: f64) -> Self {
        if column + 1 < TASK_COLUMN_COUNT {
            self.widths[column] = Some(clamp_width(width));
        }
        self
    }

    pub fn grid_template(&self) -> String {
        grid_template(&TASK_COLUMNS, &self.widths)
    }

    pub fn row_min_width(&self) -> f64 {
        min_row_width(&TASK_COLUMNS, &self.widths, 8.0, 20.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_marks_resized_columns_as_fixed() {
        let specs = [ColumnSpec::flexible(180.0), ColumnSpec::fixed(110.0)];
        assert_eq!(grid_template(&specs, &[None, None]), "minmax(180px, 1fr) 110px");
        assert_eq!(grid_template(&specs, &[Some(300.0), Some(64.0)]), "300px 64px");
        assert_eq!(grid_template(&specs, &[]), "minmax(180px, 1fr) 110px");
    }

    #[test]
    fn row_width_adds_gaps_and_padding() {
        let specs = [ColumnSpec::flexible(180.0), ColumnSpec::fixed(110.0)];
        assert_eq!(min_row_width(&specs, &[None, Some(100.0)], 8.0, 24.0), 180.0 + 100.0 + 8.0 + 24.0);
    }

    #[test]
    fn task_columns_keep_the_action_column_fixed() {
        let columns = TaskColumns::default();
        assert_eq!(
            columns.grid_template(),
            "72px minmax(140px, 1fr) 150px 150px 150px 88px 96px 140px 190px"
        );
        let resized = columns.with_width(2, 10.0).with_width(8, 500.0);
        assert_eq!(resized.widths[2], Some(48.0));
        assert_eq!(resized.widths[8], None);
        assert_eq!(resized.row_min_width(), 72.0 + 140.0 + 48.0 + 150.0 + 150.0 + 88.0 + 96.0 + 140.0 + 190.0 + 64.0 + 20.0);
    }
}
