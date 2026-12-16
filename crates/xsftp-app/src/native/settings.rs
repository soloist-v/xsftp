use crate::i18n::tr;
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
            DialogTrigger(size = ButtonSize::Sm, variant = ButtonVariant::Ghost) { {tr("Settings")} }
            DialogContent(class = "settings-dialog", dismiss_on_outside_press = false, dismiss_control = false,
                dismiss_on_escape = Signal::derive_local(move || !busy.get())
            ) {
                DialogHeader {
                    DialogTitle { {tr("Settings")} }
                    DialogDescription { {tr("These settings apply to all workspace windows.")} }
                }
                {move || {
                    let settings = initial.get();
                    view! { SettingsForm(initial = settings, open = open, busy = busy) }
                }}
                DialogDismiss(a11y:label = {tr("Close settings")}, {..dismiss_attrs.clone()})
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
    let language = RwSignal::new_local(initial.language);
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
            error.set({ tr("Maximum concurrent tasks must be an integer from 1 to 32") }.into());
            return;
        };
        let Ok(temp_cleanup_days) = cleanup.get_untracked().trim().parse::<u32>() else {
            error.set({ tr("Cleanup days must be a non-negative integer") }.into());
            return;
        };
        let settings = Settings {
            language: language.get_untracked(),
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
                Err(message) => error.set(crate::i18n::message(&message.to_string())),
            }
        });
    };
    view! {
        scroll(class = "settings-fields") {
            column(class = "form-stack") {
                text(class = "field-label") { {tr("Language")} }
                Select(value = language) {
                    SelectTrigger(disabled = busy, class = "form-select", label = tr("Language")) { SelectValue() }
                    SelectContent {
                        SelectItem(value = "system", text = tr("Follow system")) { {tr("Follow system")} }
                        for language in move || crate::i18n::Language::ALL, key = |language: &crate::i18n::Language| language.code() {
                            SelectItem(value = language.code(), text = language.native_name()) { {language.native_name()} }
                        }
                    }
                }
                text(class = "muted") { {tr("Restart xsftp to apply the language change.")} }
                text(class = "field-label") { {tr("Appearance theme")} }
                Select(value = theme) {
                    SelectTrigger(disabled = busy, class = "form-select", label = {tr("Appearance theme")}) { SelectValue() }
                    SelectContent {
                        for style in move || workbench.app.themes.get(), key = |style: &Theme| style.id.clone() {
                            SelectItem(value = style.id.clone(), text = crate::i18n::theme_name(&style).to_owned()) { {crate::i18n::theme_name(&style).to_owned()} }
                        }
                    }
                }
                text(class = "field-label") { {tr("Maximum concurrent tasks")} }
                Input(value = parallel, label = {tr("Maximum concurrent tasks")}, disabled = busy)
                text(class = "field-label") { {tr("Temporary file retention (days; 0 disables cleanup)")} }
                Input(value = cleanup, label = {tr("Temporary file retention (days)")}, disabled = busy)
                CheckRow(value = confirm, label = {tr("Confirm before deleting files")}, disabled = busy)
                CheckRow(value = resume, label = {tr("Resume unfinished transfers on startup")}, disabled = busy)
                ThemeEditor(selected = theme, busy = busy, error = error)
            }
        }
        text(class = "error-text", a11y:live = Live::Polite) {{move || error.get()}}
        DialogFooter {
            DialogClose(variant = ButtonVariant::Outline, disabled = busy) { {tr("Cancel")} }
            Button(disabled = busy, on:click = move |_| save()) {
                {move || if busy.get() { tr("Saving changes…") } else { tr("Save settings") }}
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
            error.set({ tr("Enter a theme name and an accent color in #RRGGBB format") }.into());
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
                Err(message) => error.set(crate::i18n::message(&message.to_string())),
            }
        });
    };
    view! {
        column(class = "form-stack custom-theme") {
            row {
                Button(variant = ButtonVariant::Outline, size = ButtonSize::Sm, disabled = busy,
                    on:click = move |_| expanded.update(|value| *value = !*value)
                ) { {tr("Duplicate current theme")} }
            }
            if move || expanded.get() {
                text(class = "field-label") { {tr("Theme name")} }
                Input(value = name, label = {tr("Theme name")}, disabled = busy)
                text(class = "field-label") { {tr("Accent color")} }
                Input(value = accent, label = {tr("Accent color")}, placeholder = "#4499EE", disabled = busy)
                row {
                    Button(size = ButtonSize::Sm, disabled = busy, on:click = move |_| save()) { {tr("Create and activate")} }
                }
            }
        }
    }
}
