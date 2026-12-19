use std::sync::atomic::{AtomicBool, Ordering};

use dioxus::prelude::*;

use crate::{runtime, ui::ShellView};

pub(crate) fn run() {
    let started = runtime::runtime().block_on(xsftp_core::Core::start(crate::data_dir()));
    let services = match started {
        Ok(services) => services,
        Err(err) => {
            eprintln!("xsftp failed to start: {err}");
            std::process::exit(1);
        }
    };
    if let Ok(settings) = runtime::runtime().block_on(services.settings()) {
        crate::i18n::apply_language(&settings.language);
    }
    runtime::install_core(services);
    let windows = runtime::runtime()
        .block_on(runtime::core().windows())
        .unwrap_or_default();
    for window in windows {
        runtime::push_pending(window.id);
    }
    dioxus::LaunchBuilder::desktop()
        .with_cfg(desktop_config())
        .launch(App);
}

#[allow(non_snake_case)]
fn App() -> Element {
    let window_id = use_signal(|| runtime::pop_pending().unwrap_or_else(unique_id));
    use_effect(move || {
        static STARTED: AtomicBool = AtomicBool::new(false);
        if STARTED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            let rest = runtime::drain_pending();
            spawn(async move {
                for id in rest {
                    runtime::push_pending(id);
                    let dom = VirtualDom::new(App);
                    let _ = dioxus::desktop::window()
                        .new_window(dom, desktop_config())
                        .await;
                }
            });
        }
    });
    rsx! { ShellView { window_id: window_id() } }
}

fn desktop_config() -> dioxus::desktop::Config {
    let config = dioxus::desktop::Config::new()
        .with_disable_context_menu(true)
        .with_navigation_handler(|url| !url.starts_with("file:"))
        .with_custom_head(include_str!("platform/file_drop.html").into())
        .with_window(
            dioxus::desktop::WindowBuilder::new()
                .with_title("xsftp")
                .with_inner_size(dioxus::desktop::LogicalSize::new(1280.0, 820.0))
                .with_decorations(false),
        );
    match app_icon() {
        Some(icon) => config.with_icon(icon),
        None => config,
    }
}

fn app_icon() -> Option<dioxus::desktop::tao::window::Icon> {
    const SIZE: u32 = 256;
    let rgba = include_bytes!("../assets/icon-256.rgba");
    dioxus::desktop::tao::window::Icon::from_rgba(rgba.to_vec(), SIZE, SIZE).ok()
}

fn unique_id() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_nanos().to_string())
        .unwrap_or_else(|_| "window".into())
}
