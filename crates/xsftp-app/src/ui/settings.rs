use dioxus::prelude::*;
use xsftp_core::{Settings, Theme, ThemeTokens};

use super::select::{Choice, Select};
use super::state::{show_error, spawn_core, Shell};
use crate::i18n::t;
use crate::runtime::core;

#[component]
pub fn SettingsTab() -> Element {
    let mut shell = use_context::<Shell>();
    let initial = shell.settings.read().clone();
    let mut language = use_signal(|| initial.language.clone());
    let mut concurrent = use_signal(|| initial.concurrent_transfers.to_string());
    let mut confirm_delete = use_signal(|| initial.confirm_delete);
    let mut auto_resume = use_signal(|| initial.auto_resume);
    let mut cleanup = use_signal(|| initial.temp_cleanup_days.to_string());
    let mut theme_name = use_signal(|| crate::i18n::tr("Custom").to_string());
    let mut tokens = use_signal(|| shell.theme.read().clone());
    let themes = shell.themes.read().clone();
    // The theme in use lives in `shell.settings` only: the menu and this page both
    // show and change that one value, so they cannot disagree.
    let current_theme = shell.settings.read().theme_id.clone();
    // The colour fields edit a copy of the theme in use; start over when it changes
    // (for example when it is changed from the menu while this page is open).
    let shown_theme = use_signal(|| current_theme.clone());
    use_effect(move || {
        let id = shell.settings.read().theme_id.clone();
        let (mut shown_theme, mut tokens) = (shown_theme, tokens);
        if *shown_theme.peek() != id {
            shown_theme.set(id);
            tokens.set(shell.theme.peek().clone());
        }
    });

    rsx! {
        div { class: "panel",
            div { class: "form",
                h2 { {t("tab.settings")} }
                label { {crate::i18n::tr("Language")}
                    Select {
                        value: language(),
                        choices: std::iter::once(Choice { value: "system".into(), label: crate::i18n::tr("Follow system").into() })
                            .chain(crate::i18n::Language::ALL.into_iter().map(|language| Choice { value: language.code().into(), label: language.native_name().into() })).collect::<Vec<_>>(),
                        on_change: move |value| language.set(value),
                    }
                }
                label { {t("settings.theme")}
                    Select {
                        value: current_theme.clone(),
                        choices: themes.iter().map(|theme| Choice { value: theme.id.clone(), label: crate::i18n::theme_name(theme).to_owned() }).collect::<Vec<_>>(),
                        on_change: move |id: String| {
                            let themes = shell.themes.read().clone();
                            if let Some(theme) = themes.into_iter().find(|theme| theme.id == id) {
                                tokens.set(theme.tokens.clone());
                                shell.theme.set(theme.tokens);
                                shell.settings.with_mut(|settings| settings.theme_id = id.clone());
                                spawn_core(async move { core().set_theme_id(&id).await }, move |result| {
                                    if let Err(err) = result { show_error(shell, err.to_string()); }
                                });
                            }
                        },
                    }
                }
                label { {crate::i18n::tr("Background")} input { r#type: "color", value: "{tokens.read().bg}", oninput: move |event| patch_token(shell, &mut tokens, |token| token.bg = event.value()) } }
                label { {crate::i18n::tr("Accent color")} input { r#type: "color", value: "{tokens.read().accent}", oninput: move |event| patch_token(shell, &mut tokens, |token| token.accent = event.value()) } }
                label { {t("settings.theme_name")} input { value: "{theme_name}", oninput: move |event| theme_name.set(event.value()) } }
                button {
                    onclick: move |_| {
                        let theme = Theme { id: unique_id(), name: theme_name(), builtin: false, tokens: tokens.read().clone() };
                        let id = theme.id.clone();
                        let saved_tokens = theme.tokens.clone();
                        spawn_core(async move {
                            core().save_theme(theme).await?;
                            core().set_theme_id(&id).await?;
                            Ok::<String, xsftp_core::Error>(id)
                        }, move |result| {
                            match result {
                                Ok(id) => {
                                    shell.settings.with_mut(|settings| settings.theme_id = id);
                                    shell.theme.set(saved_tokens.clone());
                                    reload_themes(shell);
                                }
                                Err(err) => show_error(shell, err.to_string()),
                            }
                        });
                    },
                    {t("settings.new_theme")}
                }
                label { {t("settings.concurrent")} input { value: "{concurrent}", oninput: move |event| concurrent.set(event.value()) } }
                div { class: "checks",
                    label { input { r#type: "checkbox", checked: confirm_delete(), onchange: move |event| confirm_delete.set(event.checked()) } " {t(\"settings.confirm_delete\")}" }
                    label { input { r#type: "checkbox", checked: auto_resume(), onchange: move |event| auto_resume.set(event.checked()) } " {t(\"settings.auto_resume\")}" }
                }
                label { {t("settings.cleanup")} input { value: "{cleanup}", oninput: move |event| cleanup.set(event.value()) } }
                p { class: "muted", {t("settings.ios_note")} }
                button {
                    class: "primary",
                    onclick: move |_| {
                        let settings = Settings {
                            language: language(),
                            theme_id: shell.settings.peek().theme_id.clone(),
                            concurrent_transfers: concurrent().parse().unwrap_or(3).max(1),
                            confirm_delete: confirm_delete(),
                            auto_resume: auto_resume(),
                            temp_cleanup_days: cleanup().parse().unwrap_or(7),
                        };
                        spawn_core(async move { core().update_settings(&settings).await.map(|_| settings) }, move |result| {
                            match result {
                                Ok(settings) => {
                                    crate::i18n::apply_language(&settings.language);
                                    shell.settings.set(settings);
                                }
                                Err(err) => show_error(shell, err.to_string()),
                            }
                        });
                    },
                    {t("settings.save")}
                }
            }
        }
    }
}

fn patch_token(mut shell: Shell, tokens: &mut Signal<ThemeTokens>, edit: impl FnOnce(&mut ThemeTokens)) {
    tokens.with_mut(edit);
    shell.theme.set(tokens.read().clone());
}

fn reload_themes(mut shell: Shell) {
    spawn_core(async move { core().themes().await }, move |result| {
        if let Ok(list) = result {
            shell.themes.set(list);
        }
    });
}

fn unique_id() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| format!("theme-{}", time.as_nanos()))
        .unwrap_or_else(|_| "theme".into())
}
