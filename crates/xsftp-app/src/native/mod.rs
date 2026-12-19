use crate::i18n::tr;
mod browser;
mod dialogs;
mod editor;
mod file_icon;
mod monitor;
mod sessions;
mod settings;
mod state;
mod tasks;
mod terminal;
mod workspace;

#[path = "../ui/history.rs"]
mod history;
#[path = "../ui/layout.rs"]
#[allow(dead_code)]
mod layout;

use std::sync::Arc;

use xsftp_core::{Core, WindowModel};
use zgui::prelude::*;
use zgui_ui::prelude::{ToastCorner, ToasterProps};
use zgui_ui_tokens::prelude::{ColorScheme, Theme, ThemeProviderProps};

use state::AppState;
use workspace::WorkspaceProps;

const STYLE: &str = include_str!("workspace.css");
const WORKSPACE_TITLE_BUTTONS: TitleButtons = TitleButtons::new(12.0, 42.0);

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = crate::runtime::runtime();
    let _backend = zgui::tokio::install_handle(runtime.handle().clone())?;
    let (core, first, sessions, settings, themes) = runtime.block_on(async {
        let core = Core::start(crate::data_dir()).await?;
        let (models, sessions, settings, themes) = tokio::try_join!(
            core.windows(),
            core.sessions(),
            core.settings(),
            core.themes()
        )?;
        let mut models = models.into_iter();
        let first = models
            .next()
            .ok_or_else(|| xsftp_core::Error::message(tr("No workspace available")))?;
        for extra in models {
            if let Err(error) = core.delete_window(&extra.id).await {
                tracing::warn!(%error, window_id = %extra.id, "could not prune extra window");
            }
        }
        Ok::<_, xsftp_core::Error>((core, first, sessions, settings, themes))
    })?;
    crate::i18n::apply_language(&settings.language);
    let (width, height) = window_size(&first);
    let app = app()
        .with_application_id("dev.xsftp")
        .with_title("xsftp")
        .with_size(width, height)
        .with_min_size(768.0, 460.0)
        .with_decorations(Decorations::NoTitleBar)
        .with_title_buttons(WORKSPACE_TITLE_BUTTONS)
        .with_icon(icon())
        .with_stylesheet(STYLE)
        .with_context(move || {
            let state = AppState::new(core, sessions, settings, themes);
            let exit = zgui::desktop::on_exit(move || state.mark_exiting());
            on_cleanup_local(move || drop(exit));
            provide_local_context(state);
        });
    let app = if let (Some(x), Some(y)) = (first.pos_x, first.pos_y) {
        app.with_position(x as f32, y as f32)
    } else {
        app
    };
    app.run(move || view! { Desktop(model = first.clone()) })?;
    Ok(())
}

fn icon() -> WindowIcon {
    WindowIcon::from_rgba(
        include_bytes!("../../assets/icon-256.rgba").to_vec(),
        256,
        256,
    )
    .expect("embedded RGBA icon")
}

fn window_size(model: &WindowModel) -> (f32, f32) {
    (
        model.width.unwrap_or(1320).max(768) as f32,
        model.height.unwrap_or(840).max(460) as f32,
    )
}

fn open_window(windows: &Windows, model: WindowModel) {
    let (width, height) = window_size(&model);
    let options = WindowOptions::new("xsftp")
        .with_size(width, height)
        .with_min_size(768.0, 460.0)
        .with_decorations(Decorations::NoTitleBar)
        .with_title_buttons(WORKSPACE_TITLE_BUTTONS)
        .with_icon(icon())
        .with_stylesheet(STYLE);
    let options = if let (Some(x), Some(y)) = (model.pos_x, model.pos_y) {
        options.with_position(x as f32, y as f32)
    } else {
        options
    };
    windows.open(options, move || view! { Desktop(model = model.clone()) });
}

#[component]
fn Desktop(model: WindowModel) -> impl IntoView {
    let app = AppState::current();
    let window_id = model.id.clone();
    app.track_window(&window_id);
    on_cleanup_local(move || {
        if app.untrack_window(&window_id) {
            let core = shared_core(app);
            crate::runtime::runtime().spawn(async move {
                if let Err(error) = core.delete_window(&window_id).await {
                    tracing::warn!(%error, %window_id, "could not delete closed window");
                }
            });
        }
    });

    view! {
        Appearance {
            Toaster(corner = ToastCorner::BottomRight, label = {tr("Notifications")}, dismiss_label = {tr("Close")}) {
                Workspace(model = model)
            }
        }
    }
}

#[component]
fn Appearance(children: Children) -> impl IntoView {
    let app = AppState::current();
    let tokens = Memo::new(move |_| {
        let id = app.settings.with(|settings| settings.theme_id.clone());
        app.themes
            .with(|themes| {
                themes
                    .iter()
                    .find(|theme| theme.id == id)
                    .map(|theme| theme.tokens.clone())
            })
            .unwrap_or_else(xsftp_core::ThemeTokens::dark)
    });
    let scheme = Signal::derive_local(move || {
        if tokens.with(xsftp_core::ThemeTokens::is_dark) {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        }
    });
    let light = Signal::derive_local(move || tokens.with(|tokens| theme(tokens, false)));
    let dark = Signal::derive_local(move || tokens.with(|tokens| theme(tokens, true)));
    let sheet =
        zgui::view::Stylesheet::install("xsftp-colors", &workspace_colors(&tokens.get_untracked()));
    track(move || {
        let css = tokens.with(workspace_colors);
        if let Some(sheet) = &sheet {
            sheet.replace(&css);
        }
    });
    view! {
        ThemeProvider(light = light, dark = dark, scheme = scheme) {
            {children.into_view_once()}
        }
    }
}

fn theme(tokens: &xsftp_core::ThemeTokens, dark: bool) -> Theme {
    let mut theme = if dark { Theme::dark() } else { Theme::light() };
    for (name, value) in [
        ("background", &tokens.bg),
        ("foreground", &tokens.text),
        ("card", &tokens.surface),
        ("card-foreground", &tokens.text),
        ("popover", &tokens.surface),
        ("popover-foreground", &tokens.text),
        ("muted", &tokens.titlebar),
        ("muted-foreground", &tokens.muted),
        ("accent", &tokens.hover),
        ("accent-foreground", &tokens.text),
        ("primary", &tokens.accent),
        ("primary-foreground", &tokens.bg),
        ("border", &tokens.border),
        ("input", &tokens.border),
        ("ring", &tokens.accent),
        ("destructive", &tokens.danger),
    ] {
        if css_color(value) {
            theme.set(&format!("--zui-color-{name}"), value);
        }
    }
    theme
}

fn workspace_colors(tokens: &xsftp_core::ThemeTokens) -> String {
    let mut declarations = zgui_ui_tokens::Declarations::new();
    for (name, value) in [
        ("--xs-surface", &tokens.surface),
        ("--xs-raised", &tokens.titlebar),
        ("--xs-hover", &tokens.hover),
        ("--xs-selection", &tokens.selection),
        ("--xs-accent", &tokens.accent),
        ("--xs-muted", &tokens.muted),
        ("--xs-border", &tokens.border),
        ("--xs-danger", &tokens.danger),
        ("--xs-taskbar", &tokens.taskbar),
    ] {
        if css_color(value) {
            declarations.push(name, value);
        }
    }
    terminal::declare_ansi_palette(&mut declarations, tokens.is_dark());
    format!(":root {{ {} }}", declarations.as_str())
}

fn css_color(value: &str) -> bool {
    !value.contains([';', '}', '{']) && !value.contains("/*")
}

fn shared_core(app: AppState) -> Arc<Core> {
    app.core.get_value()
}

/// Keeps effects with the component owner, just like its listeners and tasks.
fn track(f: impl Fn() + 'static) {
    let effect = zgui::reactive::RenderEffect::new(move |_| f());
    on_cleanup_local(move || drop(effect));
}
