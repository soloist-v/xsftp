use std::path::Path;

use super::Picked;

pub fn open_default(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        windows_shell::execute("open", path)
    }
    #[cfg(not(windows))]
    {
        let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        std::process::Command::new(program)
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

/// The system's "open with" program list (Windows only; elsewhere the app asks for a program).
pub fn open_with_chooser(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        windows_shell::execute("openas", path)
    }
    #[cfg(not(windows))]
    {
        open_default(path)
    }
}

pub fn open_with(program: &Path, file: &Path) -> Result<(), String> {
    let mut command = std::process::Command::new(program);
    command.arg(file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: a console program must not flash a console window.
        command.creation_flags(0x0800_0000);
    }
    command.spawn().map(|_| ()).map_err(|err| err.to_string())
}

pub async fn pick_program() -> Picked {
    pick_file(crate::i18n::tr("Choose application")).await
}

pub async fn pick_key_file() -> Picked {
    pick_file(crate::i18n::tr("Choose private key")).await
}

pub async fn pick_folder(title: &str) -> Picked {
    #[cfg(target_os = "linux")]
    {
        linux::pick(linux::Kind::Folder, title).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(rfd::AsyncFileDialog::new()
            .set_title(title)
            .pick_folder()
            .await
            .map(|handle| handle.path().to_path_buf()))
    }
}

async fn pick_file(title: &str) -> Picked {
    #[cfg(target_os = "linux")]
    {
        linux::pick(linux::Kind::File, title).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(rfd::AsyncFileDialog::new()
            .set_title(title)
            .pick_file()
            .await
            .map(|handle| handle.path().to_path_buf()))
    }
}

pub async fn save_file(title: &str, file_name: &str) -> Picked {
    #[cfg(target_os = "linux")]
    {
        linux::save(title, file_name).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(rfd::AsyncFileDialog::new()
            .set_title(title)
            .set_file_name(file_name)
            .save_file()
            .await
            .map(|handle| handle.path().to_path_buf()))
    }
}

/// `ShellExecuteW` instead of `cmd /C start`: no console window ever appears,
/// whatever the file type, and the `openas` verb is the system program list.
#[cfg(windows)]
mod windows_shell {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    /// `ShellExecuteW` reports success with a value above this.
    const LAST_ERROR_CODE: isize = 32;

    fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn execute(verb: &str, path: &Path) -> Result<(), String> {
        let verb = wide(std::ffi::OsStr::new(verb));
        let file = wide(path.as_os_str());
        // SAFETY: both strings are NUL-terminated and outlive the call; the other
        // pointers are allowed to be null by the API contract.
        let code = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        } as isize;
        if code > LAST_ERROR_CODE {
            Ok(())
        } else {
            Err(crate::i18n::tf("Unable to open {path} (system error {code})", &[("path", path.display().to_string()), ("code", code.to_string())]))
        }
    }
}

/// Folder and file dialogs on Linux: an installed `zenity`/`kdialog` when there is one,
/// otherwise the desktop's own dialog through the `xdg-desktop-portal` D-Bus service.
#[cfg(target_os = "linux")]
mod linux {
    use std::path::PathBuf;
    use std::process::Command;

    use super::Picked;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind {
        File,
        Folder,
        Save,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Backend {
        Zenity,
        Kdialog,
        Portal,
    }

    /// Picks the dialog provider. A KDE session prefers `kdialog`, any other `zenity`;
    /// the portal is the fallback because it needs nothing installed.
    pub fn choose_backend(has_zenity: bool, has_kdialog: bool, kde_session: bool) -> Backend {
        match (has_zenity, has_kdialog, kde_session) {
            (_, true, true) => Backend::Kdialog,
            (true, _, _) => Backend::Zenity,
            (false, true, false) => Backend::Kdialog,
            (false, false, _) => Backend::Portal,
        }
    }

    fn on_path(program: &str) -> bool {
        std::env::var_os("PATH")
            .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
            .unwrap_or(false)
    }

    fn kde_session() -> bool {
        std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| desktop.to_ascii_uppercase().contains("KDE"))
    }

    pub async fn pick(kind: Kind, title: &str) -> Picked {
        let title = title.to_string();
        match choose_backend(on_path("zenity"), on_path("kdialog"), kde_session()) {
            Backend::Zenity => run_tool("zenity", zenity_args(kind, &title)).await,
            Backend::Kdialog => run_tool("kdialog", kdialog_args(kind, &title)).await,
            Backend::Portal => portal(kind, &title, None).await,
        }
    }

    pub async fn save(title: &str, file_name: &str) -> Picked {
        match choose_backend(on_path("zenity"), on_path("kdialog"), kde_session()) {
            Backend::Zenity => {
                let mut args = zenity_args(Kind::Save, title);
                args.extend(["--filename".into(), file_name.into()]);
                run_tool("zenity", args).await
            }
            Backend::Kdialog => {
                let mut args = kdialog_args(Kind::Save, title);
                args[1] = file_name.into();
                run_tool("kdialog", args).await
            }
            Backend::Portal => portal(Kind::Save, title, Some(file_name)).await,
        }
    }

    fn zenity_args(kind: Kind, title: &str) -> Vec<String> {
        let mut args = vec!["--file-selection".to_string()];
        if kind == Kind::Folder {
            args.push("--directory".into());
        }
        if kind == Kind::Save {
            args.extend(["--save".into(), "--confirm-overwrite".into()]);
        }
        args.extend(["--title".to_string(), title.to_string()]);
        args
    }

    fn kdialog_args(kind: Kind, title: &str) -> Vec<String> {
        let mode = match kind {
            Kind::Folder => "--getexistingdirectory",
            Kind::File => "--getopenfilename",
            Kind::Save => "--getsavefilename",
        };
        vec![mode.to_string(), ".".into(), "--title".into(), title.to_string()]
    }

    /// Native dialogs block until the user answers, so they never run on the UI thread.
    async fn run_tool(program: &'static str, args: Vec<String>) -> Picked {
        tokio::task::spawn_blocking(move || {
            let output = Command::new(program)
                .args(&args)
                .output()
                .map_err(|err| crate::i18n::tf("Unable to launch {program}: {error}", &[("program", program.to_string()), ("error", err.to_string())]))?;
            Ok(parse_tool_output(output.status.success(), &output.stdout))
        })
        .await
        .map_err(|err| err.to_string())?
    }

    /// A cancelled dialog exits non-zero or prints nothing.
    pub fn parse_tool_output(success: bool, stdout: &[u8]) -> Option<PathBuf> {
        if !success {
            return None;
        }
        let text = String::from_utf8_lossy(stdout);
        let path = text.trim();
        (!path.is_empty()).then(|| PathBuf::from(path))
    }

    /// A dialog that "closes" this fast was never shown: no person answers in that time.
    const PORTAL_UNAVAILABLE_BELOW: std::time::Duration = std::time::Duration::from_millis(250);

    async fn portal(kind: Kind, title: &str, file_name: Option<&str>) -> Picked {
        let started = std::time::Instant::now();
        let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
        if let Some(name) = file_name { dialog = dialog.set_file_name(name); }
        let handle = match kind {
            Kind::Folder => dialog.pick_folder().await,
            Kind::File => dialog.pick_file().await,
            Kind::Save => dialog.save_file().await,
        };
        match handle {
            Some(handle) => Ok(Some(handle.path().to_path_buf())),
            None if started.elapsed() < PORTAL_UNAVAILABLE_BELOW => Err(crate::i18n::t(
                if kind == Kind::Save { "terminal.export_no_dialog" } else { "browser.download_no_dialog" }
            ).to_string()),
            None => Ok(None),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn installed_tools_win_over_the_portal() {
            assert_eq!(choose_backend(true, false, false), Backend::Zenity);
            assert_eq!(choose_backend(false, true, false), Backend::Kdialog);
            assert_eq!(choose_backend(false, false, true), Backend::Portal);
            assert_eq!(choose_backend(false, false, false), Backend::Portal);
        }

        #[test]
        fn a_kde_session_prefers_kdialog() {
            assert_eq!(choose_backend(true, true, true), Backend::Kdialog);
            assert_eq!(choose_backend(true, true, false), Backend::Zenity);
            assert_eq!(choose_backend(true, false, true), Backend::Zenity);
        }

        #[test]
        fn a_cancelled_dialog_yields_no_path() {
            assert_eq!(parse_tool_output(false, b"/tmp/x\n"), None);
            assert_eq!(parse_tool_output(true, b"  \n"), None);
            assert_eq!(parse_tool_output(true, b"/tmp/x\n"), Some(PathBuf::from("/tmp/x")));
        }

        #[test]
        fn folder_mode_is_requested_only_for_folders() {
            assert!(zenity_args(Kind::Folder, "t").contains(&"--directory".to_string()));
            assert!(!zenity_args(Kind::File, "t").contains(&"--directory".to_string()));
            assert_eq!(kdialog_args(Kind::Folder, "t")[0], "--getexistingdirectory");
            assert_eq!(kdialog_args(Kind::File, "t")[0], "--getopenfilename");
        }

        #[test]
        fn saving_requests_a_save_dialog_and_overwrite_confirmation() {
            let args = zenity_args(Kind::Save, crate::i18n::tr("Export terminal contents"));
            assert!(args.iter().any(|arg| arg == "--save"));
            assert!(args.iter().any(|arg| arg == "--confirm-overwrite"));
            assert!(!args.iter().any(|arg| arg == "--directory"));
            assert!(!zenity_args(Kind::File, "t").iter().any(|arg| arg == "--save"));
            assert_eq!(kdialog_args(Kind::Save, "t")[0], "--getsavefilename");
        }
    }
}
