use crate::i18n::{live, live_title, localized, tf, tr};
use xsftp_core::{
    task_is_finished, TaskView, TASK_AWAITING, TASK_CANCELLED, TASK_COMPLETED, TASK_FAILED,
    TASK_PAUSED, TASK_QUEUED, TASK_RUNNING,
};
use zgui::geom::{CssPx, Point};
use zgui::prelude::*;
use zgui::vocab::HasPopup;
use zgui_ui::prelude::*;
use zgui_ui_icons::{
    prelude::*,
    set::{
        chevron::{CHEVRON_DOWN, CHEVRON_RIGHT},
        mark::CROSS,
    },
};

use super::state::Workbench;
use crate::{
    format::{format_progress, format_remaining, format_speed},
    i18n::{op_label, status_label, t},
};

const PAUSE_ICON: IconData =
    IconData::new("task-pause", 24.0, "M6 5 H10 V19 H6 Z M14 5 H18 V19 H14 Z");
const PLAY_ICON: IconData = IconData::new("task-play", 24.0, "M7 5 L19 12 L7 19 Z");

#[component]
pub fn Transfers() -> impl IntoView {
    let workspace = Workbench::current();
    let clearing = RwSignal::new_local(false);
    let clear = move || {
        if clearing.get_untracked() {
            return;
        }
        clearing.set(true);
        let core = workspace.core();
        workspace.scope(async move {
            let result = background(async move { core.clear_finished_tasks().await }).await;
            clearing.set(false);
            workspace.refresh_tasks();
            match result {
                Ok(0)
                    if workspace.tasks.with_untracked(|tasks| {
                        tasks.iter().any(|task| task_is_finished(&task.status))
                    }) =>
                {
                    workspace.notice(t("tasks.clear_retained"));
                }
                Ok(_) => {}
                Err(error) => workspace.error(error.to_string()),
            }
        });
    };
    let count = Signal::derive_local(move || workspace.tasks.with(|tasks| tasks.len()));
    let summary = move || {
        workspace.tasks.with(|tasks| {
            let mut running = 0usize;
            let mut failed = 0usize;
            let mut paused = 0usize;
            let mut speed = 0u64;
            for task in tasks.iter() {
                match task.status.as_str() {
                    TASK_RUNNING => {
                        running += 1;
                        speed = speed.saturating_add(task.speed_bps);
                    }
                    TASK_FAILED => failed += 1,
                    TASK_PAUSED => paused += 1,
                    _ => {}
                }
            }
            if running > 0 {
                if speed > 0 {
                    (
                        tf(
                            "Running: {count} · {speed}",
                            &[
                                ("count", running.to_string()),
                                ("speed", format_speed(speed)),
                            ],
                        ),
                        false,
                    )
                } else {
                    (
                        tf("Running: {count}", &[("count", running.to_string())]),
                        false,
                    )
                }
            } else if failed > 0 {
                (
                    tf("Failed: {count}", &[("count", failed.to_string())]),
                    true,
                )
            } else if paused > 0 {
                (
                    tf("Paused: {count}", &[("count", paused.to_string())]),
                    false,
                )
            } else {
                (String::new(), false)
            }
        })
    };
    let expanded = move || workspace.transfers_expanded.get();
    let disclosure = Signal::derive_local(move || {
        if expanded() {
            CHEVRON_DOWN
        } else {
            CHEVRON_RIGHT
        }
    });

    view! {
        column(class = "transfers") {
            row(class = "transfers-bar") {
                Button(size = ButtonSize::Sm, variant = ButtonVariant::Ghost,
                    a11y:expanded = expanded,
                    on:click = move |_| workspace.transfers_expanded.update(|expanded| *expanded = !*expanded)
                ) {
                    Icon(icon = disclosure, size = IconSize::Sm)
                    text { {live("Transfers")} }
                }
                Badge(variant = BadgeVariant::Secondary) {{move || count.get().to_string()}}
                text(class = "transfers-summary", class:error-text = move || summary().1) {{localized(move || summary().0)}}
                spacer()
                Button(size = ButtonSize::Sm, variant = ButtonVariant::Outline,
                    disabled = Signal::derive_local(move || clearing.get() || !workspace.tasks.with(|tasks| tasks.iter().any(|task| task_is_finished(&task.status)))),
                    on:click = move |_| clear()
                ) {{localized(move || if clearing.get() { t("tasks.clearing") } else { t("tasks.clear") })}}
            }
            if move || expanded() {
                if move || count.get() == 0 {
                    text(class = "empty-note") { {live("No transfer tasks")} }
                } else {
                    row(class = "transfer-header") {
                        text(class = "transfer-main") { {live("Files and status")} }
                        text(class = "transfer-route") { {live("Source → Destination")} }
                        text(class = "transfer-bytes") { {live("Size / time left")} }
                        text(class = "transfer-rate") { {live("Speed")} }
                        text(class = "transfer-meter") { {live("Progress")} }
                        box(class = "transfer-actions") {}
                    }
                    VirtualList(count = count, row_size = 46.0, class = "transfer-list", label = {tr("Transfer tasks")},
                        row = move |index: usize| view! { TransferRow(index = index) }
                    )
                }
            }
        }
    }
}

#[derive(Copy, Clone)]
enum Action {
    Pause,
    Retry,
    Cancel,
    Remove,
}

impl Action {
    fn available(self, status: &str) -> bool {
        match self {
            Self::Pause => status == TASK_RUNNING,
            Self::Retry => matches!(status, TASK_PAUSED | TASK_FAILED | TASK_CANCELLED),
            Self::Cancel => matches!(
                status,
                TASK_QUEUED | TASK_RUNNING | TASK_PAUSED | TASK_AWAITING
            ),
            Self::Remove => true,
        }
    }

    fn apply(self, workspace: Workbench, id: String) {
        let core = workspace.core();
        workspace.run(
            async move {
                match self {
                    Self::Pause => {
                        core.pause_task(&id);
                        Ok(())
                    }
                    Self::Retry => core.retry_task(&id).await,
                    Self::Cancel => core.cancel_task(&id).await,
                    Self::Remove => core.delete_task(&id).await,
                }
            },
            move |()| workspace.refresh_tasks(),
        );
    }
}

#[component]
fn TransferRow(index: usize) -> impl IntoView {
    let workspace = Workbench::current();
    let task =
        Signal::derive_local(move || workspace.tasks.with(|tasks| tasks.get(index).cloned()));
    // VirtualList rows keep their index when the tasks occupying them change.
    let menu_id = RwSignal::new_local(None::<String>);
    let status = Memo::new(move |_| {
        menu_id.with(|id| {
            let id = id.as_ref()?;
            workspace.tasks.with(|tasks| {
                tasks
                    .iter()
                    .find(|task| &task.id == id)
                    .map(|task| task.status.clone())
            })
        })
    });
    let disabled = move |action: Action| {
        Signal::derive_local(move || {
            !status.with(|status| {
                status
                    .as_deref()
                    .is_some_and(|status| action.available(status))
            })
        })
    };
    let select = move |action: Action| {
        UnsyncCallback::new(move |()| {
            if let Some(id) = menu_id.get_untracked() {
                action.apply(workspace, id);
            }
        })
    };
    view! {
        ContextMenu(on_open_change = UnsyncCallback::new(move |open| {
            menu_id.set(if open {
                task.with_untracked(|task| task.as_ref().map(|task| task.id.clone()))
            } else {
                None
            });
        })) {
            ContextMenuTrigger { TransferItem(task = task) }
            ContextMenuContent {
                MenuItem(disabled = disabled(Action::Pause), on_select = select(Action::Pause)) { {tr("Pause")} }
                MenuItem(disabled = disabled(Action::Retry), on_select = select(Action::Retry)) { {tr("Resume / retry")} }
                MenuItem(disabled = disabled(Action::Cancel), on_select = select(Action::Cancel)) { {tr("Cancel")} }
                MenuSeparator()
                MenuItem(disabled = disabled(Action::Remove), on_select = select(Action::Remove)) { {tr("Remove")} }
            }
        }
    }
}

#[component]
fn TransferItem(task: Signal<Option<TaskView>, LocalStorage>) -> impl IntoView {
    let workspace = Workbench::current();
    let item = NodeRef::new();
    let menu = ContextMenuPlace::current();
    let field = move |read: fn(&TaskView) -> String| {
        move || task.with(|task| task.as_ref().map_or_else(String::new, read))
    };
    let phase = field(|task| task.status.clone());
    let run_action = move |action: Action| {
        if let Some(id) = task.with_untracked(|task| task.as_ref().map(|task| task.id.clone())) {
            action.apply(workspace, id);
        }
    };
    view! {
        row(class = "transfer-row", class:failed = move || phase() == TASK_FAILED,
            node_ref = item, tabindex = Focus::Sequential, a11y:has_popup = HasPopup::Menu,
            on:key_down = move |event| {
                let key = event.key.as_str();
                if key == Some("ContextMenu") || key == Some("F10") && event.modifiers.shift() {
                    let (Some(menu), Some(bounds)) = (menu, item.window_bounds()) else { return; };
                    let scale = item.scale();
                    menu.open_at(Point::new(CssPx(bounds.left().0 / scale + 12.0), CssPx(bounds.bottom().0 / scale)));
                    event.prevent_default();
                    event.stop_propagation();
                }
            }
        ) {
            column(class = "transfer-main") {
                text(class = "one-line") {{localized(field(|task| {
                    let path = if task.op == xsftp_core::OP_DELETE { &task.source_path } else { &task.dest_path };
                    format!("{}  {path}", op_label(&task.op))
                }))}}
                row(class = "transfer-status-line") {
                    box(class = "task-status-dot", a11y:hidden = true,
                        class:running = move || phase() == TASK_RUNNING,
                        class:completed = move || phase() == TASK_COMPLETED,
                        class:failed = move || phase() == TASK_FAILED,
                        class:paused = move || phase() == TASK_PAUSED
                    ) {}
                    text(class = "muted one-line") {{localized(field(|task| {
                        task.error.as_ref().map_or_else(|| status_label(&task.status).into(),
                            |error| format!("{} · {error}", status_label(&task.status)))
                    }))}}
                }
            }
            text(class = "transfer-route one-line") {{field(|task| format!("{} → {}", task.source_name, task.dest_name))}}
            column(class = "transfer-bytes") {
                text(class = "one-line") {{field(|task| format_progress(task.written_bytes, task.total_bytes))}}
                text(class = "muted") {{localized(field(|task| format_remaining(task.written_bytes, task.total_bytes, task.speed_bps)))}}
            }
            text(class = "transfer-rate") {{field(|task| format_speed(task.speed_bps))}}
            row(class = "transfer-meter") {
                Progress(value = Signal::derive_local(move || task.with(|task| task.as_ref().and_then(|task| {
                    if task.status == TASK_COMPLETED { Some(100.0) }
                    else if let Some(total) = task.total_bytes.filter(|size| *size > 0) {
                        Some(task.written_bytes as f64 * 100.0 / total as f64)
                    } else if task.status == TASK_RUNNING { None } else { Some(0.0) }
                }))), label = {tr("Transfer progress")})
            }
            row(class = "transfer-actions") {
                if move || Action::Pause.available(&phase()) {
                    Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost,
                        a11y:label = live("Pause"), attr:title = live_title("Pause"),
                        on:click = move |event| { event.stop_propagation(); run_action(Action::Pause); }
                    ) { Icon(icon = PAUSE_ICON, size = IconSize::Sm) }
                }
                if move || Action::Retry.available(&phase()) {
                    Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost,
                        a11y:label = live("Resume or retry"), attr:title = live_title("Resume / retry"),
                        on:click = move |event| { event.stop_propagation(); run_action(Action::Retry); }
                    ) { Icon(icon = PLAY_ICON, size = IconSize::Sm) }
                }
                if move || Action::Cancel.available(&phase()) {
                    Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost,
                        a11y:label = live("Cancel task"), attr:title = live_title("Cancel"),
                        on:click = move |event| { event.stop_propagation(); run_action(Action::Cancel); }
                    ) { Icon(icon = CROSS, size = IconSize::Sm) }
                } else {
                    Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost,
                        a11y:label = live("Remove record"), attr:title = live_title("Remove"),
                        on:click = move |event| { event.stop_propagation(); run_action(Action::Remove); }
                    ) { Icon(icon = CROSS, size = IconSize::Sm) }
                }
            }
        }
    }
}
