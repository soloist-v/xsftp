#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod file_icon;
mod format;
mod i18n;
#[cfg(all(feature = "legacy", not(feature = "native")))]
mod legacy;
#[cfg(feature = "native")]
mod native;
mod platform;
mod runtime;
#[cfg(all(feature = "legacy", not(feature = "native")))]
mod ui;

#[cfg(not(any(feature = "native", feature = "legacy")))]
compile_error!("enable the native or legacy frontend");

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    #[cfg(feature = "native")]
    if let Err(error) = native::run() {
        eprintln!("xsftp: {error}");
        std::process::exit(1);
    }
    #[cfg(all(feature = "legacy", not(feature = "native")))]
    legacy::run();
}

fn data_dir() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("XSFTP_DATA") {
        return path.into();
    }
    let previous = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .map(|home| home.join(".local/share"))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("xsftp");
    if previous.exists() || cfg!(all(feature = "legacy", not(feature = "native"))) {
        return previous;
    }
    dirs::data_local_dir().map_or(previous, |path| path.join("xsftp"))
}
