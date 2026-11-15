use xsftp_core::{Settings, Theme, ThemeTokens};
use zgui::prelude::*;
use zgui::vocab::{Live, UiState};
use zgui_ui::prelude::*;
use zgui_ui_primitives::Binding;

use super::{dialogs::CheckRowProps, state::Workbench};

#[component]
pub fn SettingsDialog() -> impl IntoView {
    let workbench = Workbench::current();
    let open = RwSignal::new_local(false);
    let busy = RwSignal::new_local(false);
    let initial = RwSignal::new_local(workbench.app.settings.get_untracked());
    let binding = Binding::controlled(open, move |next| {
        if busy.get_untracked() {
            return;
        }
        if next {
            initial.set(workbench.app.settings.get_untracked());
        }
        open.set(next);
    });
    let dismiss_attrs = Attrs::new().state(UiState::DISABLED, move || busy.get());
    view! {
        Dialog(open = binding) {
            DialogTrigger(size = ButtonSize::Sm, variant = ButtonVariant::Ghost) { "设置" }
            DialogContent(class = "settings-dialog", dismiss_on_outside_press = false, dismiss_control = false,
                dismiss_on_escape = Signal::derive_local(move || !busy.get())
            ) {
                DialogHeader {
                    DialogTitle { "设置" }
                    DialogDescription { "这些设置适用于所有工作区窗口。" }
                }
                {move || {
                    let settings = initial.get();
                    view! { SettingsForm(initial = settings, open = open, busy = busy) }
                }}
                DialogDismiss(a11y:label = "关闭设置", {..dismiss_attrs.clone()})
            }
        }
    }
}

#[component]
fn SettingsForm(
    initial: Settings,
    open: RwSignal<bool, LocalStorage>,
    busy: RwSignal<bool, LocalStorage>,
) -> impl IntoView {
    let workbench = Workbench::current();
    let theme = RwSignal::new_local(initial.theme_id);
    let parallel = RwSignal::new_local(initial.concurrent_transfers.to_string());
    let cleanup = RwSignal::new_local(initial.temp_cleanup_days.to_string());
    let confirm = RwSignal::new_local(initial.confirm_delete);
    let resume = RwSignal::new_local(initial.auto_resume);
    let error = RwSignal::new_local(String::new());
    let save = move || {
        if busy.get_untracked() {
            return;
        }
        let concurrent_transfers = parallel
            .get_untracked()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|value| (1..=32).contains(value));
        let Some(concurrent_transfers) = concurrent_transfers else {
            error.set("最大并行任务数必须是 1–32 之间的整数".into());
            return;
        };
        let Ok(temp_cleanup_days) = cleanup.get_untracked().trim().parse::<u32>() else {
            error.set("清理天数必须是非负整数".into());
            return;
        };
        let settings = Settings {
            theme_id: theme.get_untracked(),
            concurrent_transfers,
            temp_cleanup_days,
            confirm_delete: confirm.get_untracked(),
            auto_resume: resume.get_untracked(),
        };
        let core = workbench.core();
        busy.set(true);
        error.set(String::new());
        workbench.scope(async move {
            let result = background(async move {
                core.update_settings(&settings).await?;
                core.settings().await
            })
            .await;
            busy.set(false);
            match result {
                Ok(settings) => {
                    workbench.app.settings.set(settings);
                    open.set(false);
                }
                Err(message) => error.set(message.to_string()),
            }
        });
    };
    view! {
        scroll(class = "settings-fields") {
            column(class = "form-stack") {
                text(class = "field-label") { "外观主题" }
                Select(value = theme) {
                    SelectTrigger(disabled = busy, class = "form-select", label = "外观主题") { SelectValue() }
                    SelectContent {
                        for style in move || workbench.app.themes.get(), key = |style: &Theme| style.id.clone() {
                            SelectItem(value = style.id.clone(), text = style.name.clone()) { {style.name} }
                        }
                    }
                }
                text(class = "field-label") { "最大并行任务数" }
                Input(value = parallel, label = "最大并行任务数", disabled = busy)
                text(class = "field-label") { "临时文件保留天数（0 为不自动清理）" }
                Input(value = cleanup, label = "临时文件保留天数", disabled = busy)
                CheckRow(value = confirm, label = "删除文件前确认", disabled = busy)
                CheckRow(value = resume, label = "启动时恢复上次未完成的传输", disabled = busy)
                ThemeEditor(selected = theme, busy = busy, error = error)
            }
        }
        text(class = "error-text", a11y:live = Live::Polite) {{move || error.get()}}
        DialogFooter {
            DialogClose(variant = ButtonVariant::Outline, disabled = busy) { "取消" }
            Button(disabled = busy, on:click = move |_| save()) {
                {move || if busy.get() { "正在保存…" } else { "保存设置" }}
            }
        }
    }
}

#[component]
fn ThemeEditor(
    selected: RwSignal<String, LocalStorage>,
    busy: RwSignal<bool, LocalStorage>,
    error: RwSignal<String, LocalStorage>,
) -> impl IntoView {
    let workbench = Workbench::current();
    let app = workbench.app;
    let expanded = RwSignal::new(false);
    let name = RwSignal::new_local(String::new());
    let accent = RwSignal::new_local(String::new());
    let save = move || {
        if busy.get_untracked() {
            return;
        }
        let theme_name = name.get_untracked().trim().to_owned();
        let accent_color = accent.get_untracked().trim().to_owned();
        if theme_name.is_empty()
            || accent_color.len() != 7
            || !accent_color.starts_with('#')
            || !accent_color.as_bytes()[1..]
                .iter()
                .all(u8::is_ascii_hexdigit)
        {
            error.set("填写主题名称和 #RRGGBB 格式的强调色".into());
            return;
        }
        let active = app
            .settings
            .with_untracked(|settings| settings.theme_id.clone());
        let mut tokens = app
            .themes
            .with_untracked(|themes| {
                themes
                    .iter()
                    .find(|theme| theme.id == active)
                    .map(|theme| theme.tokens.clone())
            })
            .unwrap_or_else(ThemeTokens::dark);
        tokens.accent = accent_color;
        let theme = Theme {
            id: uuid::Uuid::new_v4().to_string(),
            name: theme_name,
            builtin: false,
            tokens,
        };
        let core = workbench.core();
        busy.set(true);
        error.set(String::new());
        workbench.scope(async move {
            let result = background(async move {
                let id = theme.id.clone();
                core.save_theme(theme).await?;
                core.set_theme_id(&id).await?;
                Ok::<_, xsftp_core::Error>((core.themes().await?, core.settings().await?))
            })
            .await;
            busy.set(false);
            match result {
                Ok((themes, settings)) => {
                    app.themes.set(themes);
                    selected.set(settings.theme_id.clone());
                    app.settings.set(settings);
                    name.set(String::new());
                    accent.set(String::new());
                    expanded.set(false);
                }
                Err(message) => error.set(message.to_string()),
            }
        });
    };
    view! {
        column(class = "form-stack custom-theme") {
            row {
                Button(variant = ButtonVariant::Outline, size = ButtonSize::Sm, disabled = busy,
                    on:click = move |_| expanded.update(|value| *value = !*value)
                ) { "从当前主题创建副本" }
            }
            if move || expanded.get() {
                text(class = "field-label") { "主题名称" }
                Input(value = name, label = "主题名称", disabled = busy)
                text(class = "field-label") { "强调色" }
                Input(value = accent, label = "强调色", placeholder = "#4499EE", disabled = busy)
                row {
                    Button(size = ButtonSize::Sm, disabled = busy, on:click = move |_| save()) { "创建并启用" }
                }
            }
        }
    }
}
