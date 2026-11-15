use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use xsftp_core::{task_is_finished, OP_DELETE, TASK_COMPLETED, TASK_PAUSED, TASK_QUEUED, TASK_RUNNING};

use super::state::{set_alive, show_error, show_toast, spawn_core, Shell};
use super::columns::{ColumnGrip, ColumnRoot};
use crate::format::{format_bytes_exact, format_progress, format_remaining, format_speed};
use crate::i18n::{op_label, status_label, t};
use crate::runtime::core;

/// The task dock never shrinks below roughly its header and one row.
pub const MIN_DOCK_HEIGHT: f64 = 84.0;
/// The dock may take at most this share of the window, so the file lists stay usable.
pub const MAX_DOCK_SHARE: f64 = 0.7;

/// Height of the task dock after dragging its top edge by `dy` pixels
/// (negative = up = taller), kept inside `[MIN_DOCK_HEIGHT, viewport * MAX_DOCK_SHARE]`.
pub fn dragged_dock_height(start: f64, dy: f64, viewport: f64) -> f64 {
    let max = (viewport * MAX_DOCK_SHARE).max(MIN_DOCK_HEIGHT);
    (start - dy).clamp(MIN_DOCK_HEIGHT, max).round()
}

#[derive(Clone, Copy)]
struct DockDrag {
    y0: f64,
    height0: f64,
    viewport: f64,
}

/// Handle on the top edge of the task dock: drag to resize, double-click to
/// restore the default height.
#[component]
fn DockGrip() -> Element {
    let mut shell = use_context::<Shell>();
    let drag = use_signal(|| None::<DockDrag>);
    rsx! {
        div {
            class: "dock-grip",
            onpointerdown: move |event| {
                event.stop_propagation();
                if event.trigger_button() != Some(MouseButton::Primary) {
                    return;
                }
                begin_dock_drag(drag, event.client_coordinates().y, event.pointer_id());
            },
            onpointermove: move |event| {
                let Some(active) = drag.peek().as_ref().copied() else {
                    return;
                };
                if !event.held_buttons().contains(MouseButton::Primary) {
                    set_alive(drag, None);
                    return;
                }
                let dy = event.client_coordinates().y - active.y0;
                shell.task_height.set(Some(dragged_dock_height(active.height0, dy, active.viewport)));
            },
            onpointerup: move |_| set_alive(drag, None),
            ondoubleclick: move |_| shell.task_height.set(None),
        }
    }
}

/// Measures the dock and the window, captures the pointer on the handle and arms the drag.
fn begin_dock_drag(drag: Signal<Option<DockDrag>>, y0: f64, pointer_id: i32) {
    spawn(async move {
        let mut code = dioxus::document::eval(
            r#"
            const pointerId = await dioxus.recv();
            const dock = document.querySelector('.tasks');
            const grip = dock && dock.querySelector('.dock-grip');
            try { if (grip && grip.setPointerCapture) grip.setPointerCapture(pointerId); } catch (_) {}
            dioxus.send([dock ? dock.getBoundingClientRect().height : 0, window.innerHeight]);
            "#,
        );
        let _ = code.send(pointer_id);
        if let Ok([height0, viewport]) = code.recv::<[f64; 2]>().await {
            if height0 > 0.0 && viewport > 0.0 {
                set_alive(drag, Some(DockDrag { y0, height0, viewport }));
            }
        }
    });
}

#[component]
pub fn TaskDock() -> Element {
    let mut shell = use_context::<Shell>();
    let mut clearing = use_signal(|| false);
    let tasks = shell.tasks.read().clone();
    // "Clear list" only removes finished tasks, so it is only offered when there are some.
    let has_finished = tasks.iter().any(|task| task_is_finished(&task.status));
    let columns = *shell.task_columns.read();
    let height = match *shell.task_height.read() {
        Some(height) => format!("height: {height}px; "),
        None => String::new(),
    };
    let labels = [
        t("tasks.title"),
        t("col.name"),
        t("tasks.from"),
        t("tasks.to"),
        t("col.size"),
        "速度",
        "剩余",
        "进度",
    ];
    rsx! {
        section {
            class: "tasks",
            "data-xsftp-cols": "tasks",
            style: "{height}--task-cols: {columns.grid_template()}; --task-row-min: {columns.row_min_width()}px;",
            DockGrip {}
            div { class: "task-list",
                header {
                    for (column, label) in labels.into_iter().enumerate() {
                        div {
                            key: "{column}",
                            class: "head-cell",
                            "data-col": "{column}",
                            span { class: "head-label", "{label}" }
                            ColumnGrip {
                                root: ColumnRoot {
                                    attribute: "data-xsftp-cols",
                                    id: "tasks".to_string(),
                                },
                                column,
                                on_width: move |(column, width)| {
                                    shell.task_columns.with_mut(|current| *current = current.with_width(column, width));
                                },
                            }
                        }
                    }
                    span { class: "row-actions",
                        button {
                            disabled: !has_finished || clearing(),
                            title: t("tasks.clear_tip"),
                            "aria-label": t("tasks.clear"),
                            "aria-busy": clearing(),
                            onclick: move |_| {
                                if *clearing.peek() { return; }
                                clearing.set(true);
                                spawn_core(async move { core().clear_finished_tasks().await }, move |result| {
                                    if clearing.try_read().is_err() { return; }
                                    clearing.set(false);
                                    match result {
                                        Ok(count) => {
                                            super::shell::refresh_tasks(shell);
                                            if count == 0 && shell.tasks.peek().iter().any(|task| task_is_finished(&task.status)) {
                                                show_toast(shell, t("tasks.clear_retained"), 4);
                                            }
                                        }
                                        Err(err) => show_error(shell, err.to_string()),
                                    }
                                });
                            },
                            {if clearing() { t("tasks.clearing") } else { t("tasks.clear") }}
                        }
                    }
                }
                if tasks.is_empty() {
                    div { class: "empty", {t("tasks.empty")} }
                }
                for task in tasks {
                    {
                        // Operations without a byte count (delete, compress, extract, server-side
                        // copy) show a moving bar while they run and a full one when done.
                        let measured = task.total_bytes.filter(|total| *total > 0);
                        let indeterminate = task.status == TASK_RUNNING && measured.is_none();
                        let ratio = match measured {
                            Some(total) => (task.written_bytes as f64 / total as f64 * 100.0).min(100.0),
                            None if task.status == TASK_COMPLETED => 100.0,
                            None => 0.0,
                        };
                        let bar_class = if indeterminate { "bar indeterminate" } else { "bar" };
                        let size_text = if measured.is_none() && task.written_bytes == 0 {
                            "—".to_string()
                        } else {
                            format_progress(task.written_bytes, task.total_bytes)
                        };
                        let op_text = op_label(&task.op);
                        let to_text = if task.op == OP_DELETE { "—".to_string() } else { task.dest_name.clone() };
                        let id = task.id.clone();
                        let running = task.status == TASK_RUNNING;
                        let status_tip = match task.error.as_deref().filter(|error| !error.is_empty()) {
                            Some(error) => format!("{}：{error}", status_label(&task.status)),
                            None => status_label(&task.status).to_string(),
                        };
                        let size_tip = match task.total_bytes {
                            Some(total) => format!("{} / {}", format_bytes_exact(task.written_bytes), format_bytes_exact(total)),
                            None => format_bytes_exact(task.written_bytes),
                        };
                        let speed_tip = if task.speed_bps == 0 { String::new() } else { format!("{}/s", format_bytes_exact(task.speed_bps)) };
                        let remaining = if running {
                            format_remaining(task.written_bytes, task.total_bytes, task.speed_bps)
                        } else {
                            "—".to_string()
                        };
                        let source_tip = format!("{}：{}", task.source_name, task.source_path);
                        let dest_tip = format!("{}：{}", task.dest_name, task.dest_path);
                        rsx! {
                            div { class: "task", key: "{task.id}",
                                span { class: "cell", "data-col": "0", title: "{status_tip}", {status_label(&task.status)} }
                                span { class: "cell", "data-col": "1", title: "{op_text}：{task.dest_path}",
                                    span { class: "op-tag", "{op_text}" }
                                    " {task.dest_path}"
                                }
                                span { class: "cell muted", "data-col": "2", title: "{source_tip}", "{task.source_name}" }
                                span { class: "cell muted", "data-col": "3", title: "{dest_tip}", "{to_text}" }
                                span { class: "cell", "data-col": "4", title: "{size_tip}", "{size_text}" }
                                span { class: "cell", "data-col": "5", title: "{speed_tip}", {format_speed(task.speed_bps)} }
                                span { class: "cell muted", "data-col": "6", title: "{remaining}", "{remaining}" }
                                div { class: "{bar_class}", "data-col": "7", title: "{ratio:.1}%", span { style: "width: {ratio}%" } }
                                span { class: "row-actions",
                                    if running {
                                        button { onclick: {
                                            let id = id.clone();
                                            move |_| core().pause_task(&id)
                                        }, {t("tasks.pause")} }
                                    }
                                    if task.status == TASK_PAUSED || task.status == "failed" || task.status == "cancelled" {
                                        button { onclick: {
                                            let id = id.clone();
                                            move |_| {
                                                let id = id.clone();
                                                spawn_core(async move { core().retry_task(&id).await }, move |result| {
                                                    if let Err(err) = result { show_error(shell, err.to_string()); }
                                                });
                                            }
                                        }, {t("tasks.retry")} }
                                    }
                                    if task.status == TASK_QUEUED || running || task.status == TASK_PAUSED {
                                        button { onclick: {
                                            let id = id.clone();
                                            move |_| {
                                                let id = id.clone();
                                                spawn_core(async move { core().cancel_task(&id).await }, move |result| {
                                                    if let Err(err) = result { show_error(shell, err.to_string()); }
                                                });
                                            }
                                        }, {t("tasks.cancel")} }
                                    }
                                    button { onclick: {
                                        let id = id.clone();
                                        move |_| {
                                            let id = id.clone();
                                            spawn_core(async move { core().delete_task(&id).await }, move |result| {
                                                if let Err(err) = result { show_error(shell, err.to_string()); }
                                            });
                                        }
                                    }, {t("tasks.remove")} }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_up_grows_the_dock_and_dragging_down_shrinks_it() {
        assert_eq!(dragged_dock_height(200.0, -50.0, 1000.0), 250.0);
        assert_eq!(dragged_dock_height(200.0, 50.0, 1000.0), 150.0);
        assert_eq!(dragged_dock_height(200.0, 0.0, 1000.0), 200.0);
    }

    #[test]
    fn the_dock_height_stays_between_the_minimum_and_a_share_of_the_window() {
        assert_eq!(dragged_dock_height(200.0, 500.0, 1000.0), MIN_DOCK_HEIGHT);
        assert_eq!(dragged_dock_height(200.0, -5000.0, 1000.0), 700.0);
        // A tiny window cannot push the maximum below the minimum.
        assert_eq!(dragged_dock_height(200.0, -5000.0, 50.0), MIN_DOCK_HEIGHT);
    }

    #[test]
    fn the_dock_height_is_a_whole_number_of_pixels() {
        assert_eq!(dragged_dock_height(200.0, -10.4, 1000.0), 210.0);
    }
}
