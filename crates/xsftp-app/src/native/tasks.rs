use xsftp_core::{
    task_is_finished, TaskView, TASK_CANCELLED, TASK_COMPLETED, TASK_FAILED, TASK_PAUSED,
    TASK_QUEUED, TASK_RUNNING,
};
use zgui::prelude::*;
use zgui_ui::prelude::*;

use super::state::Workbench;
use crate::{
    format::{format_progress, format_remaining, format_speed},
    i18n::{op_label, status_label, t},
};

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

    view! {
        column(class = "transfers") {
            row(class = "transfers-bar") {
                Button(size = ButtonSize::Sm, variant = ButtonVariant::Ghost,
                    on:click = move |_| workspace.transfers_expanded.update(|expanded| *expanded = !*expanded)
                ) {
                    {move || if workspace.transfers_expanded.get() { "▾  传输" } else { "▸  传输" }}
                }
                Badge(variant = BadgeVariant::Secondary) {{move || count.get().to_string()}}
                spacer()
                Button(size = ButtonSize::Sm, variant = ButtonVariant::Outline,
                    disabled = Signal::derive_local(move || clearing.get() || !workspace.tasks.with(|tasks| tasks.iter().any(|task| task_is_finished(&task.status)))),
                    on:click = move |_| clear()
                ) {{move || if clearing.get() { t("tasks.clearing") } else { t("tasks.clear") }}}
            }
            if move || workspace.transfers_expanded.get() {
                if move || count.get() == 0 {
                    text(class = "empty-note") { "没有传输任务" }
                } else {
                    row(class = "transfer-header") {
                        text(class = "transfer-main") { "文件与状态" }
                        text(class = "transfer-route") { "来源 → 目标" }
                        text(class = "transfer-bytes") { "大小 / 剩余时间" }
                        text(class = "transfer-rate") { "速度" }
                        text(class = "transfer-meter") { "进度" }
                        text(class = "transfer-actions") { "" }
                    }
                    VirtualList(count = count, row_size = 46.0, class = "transfer-list", label = "传输任务",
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
    let field = move |read: fn(&TaskView) -> String| {
        move || task.with(|task| task.as_ref().map_or_else(String::new, read))
    };
    let phase = field(|task| task.status.clone());
    let action = move |action: Action| {
        UnsyncCallback::new(move |()| {
            if let Some(task) = task.get_untracked() {
                action.apply(workspace, task.id);
            }
        })
    };
    view! {
        row(class = "transfer-row", class:failed = move || phase() == TASK_FAILED) {
            column(class = "transfer-main") {
                text(class = "one-line") {{field(|task| {
                    let path = if task.op == xsftp_core::OP_DELETE { &task.source_path } else { &task.dest_path };
                    format!("{}  {path}", op_label(&task.op))
                })}}
                text(class = "muted one-line") {{field(|task| {
                    task.error.as_ref().map_or_else(|| status_label(&task.status).into(),
                        |error| format!("{} · {error}", status_label(&task.status)))
                })}}
            }
            text(class = "transfer-route one-line") {{field(|task| format!("{} → {}", task.source_name, task.dest_name))}}
            column(class = "transfer-bytes") {
                text(class = "one-line") {{field(|task| format_progress(task.written_bytes, task.total_bytes))}}
                text(class = "muted") {{field(|task| format_remaining(task.written_bytes, task.total_bytes, task.speed_bps))}}
            }
            text(class = "transfer-rate") {{field(|task| format_speed(task.speed_bps))}}
            row(class = "transfer-meter") {
                Progress(value = Signal::derive_local(move || task.with(|task| task.as_ref().and_then(|task| {
                    if task.status == TASK_COMPLETED { Some(100.0) }
                    else if let Some(total) = task.total_bytes.filter(|size| *size > 0) {
                        Some(task.written_bytes as f64 * 100.0 / total as f64)
                    } else if task.status == TASK_RUNNING { None } else { Some(0.0) }
                }))), label = "传输进度")
            }
            row(class = "transfer-actions") {
                DropdownMenu {
                    DropdownMenuTrigger(size = ButtonSize::Sm, variant = ButtonVariant::Ghost, a11y:label = "任务操作") { "⋯" }
                    DropdownMenuContent {
                        MenuItem(disabled = Signal::derive_local(move || phase() != TASK_RUNNING), on_select = action(Action::Pause)) { "暂停" }
                        MenuItem(disabled = Signal::derive_local(move || !matches!(phase().as_str(), TASK_PAUSED | TASK_FAILED | TASK_CANCELLED)),
                            on_select = action(Action::Retry)) { "继续 / 重试" }
                        MenuItem(disabled = Signal::derive_local(move || !matches!(phase().as_str(), TASK_QUEUED | TASK_RUNNING | TASK_PAUSED)
                            && phase() != xsftp_core::TASK_AWAITING),
                            on_select = action(Action::Cancel)) { "取消" }
                        MenuSeparator()
                        MenuItem(on_select = action(Action::Remove)) { "移除" }
                    }
                }
            }
        }
    }
}
