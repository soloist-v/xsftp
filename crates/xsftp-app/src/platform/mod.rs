use std::path::{Path, PathBuf};

pub mod clipboard;

#[cfg(any(target_os = "android", target_os = "ios"))]
mod mobile;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod desktop;

/// What the user answered a native dialog with: `Ok(None)` is "cancelled",
/// `Err` is "no dialog could be shown" and carries a message for the user.
pub type Picked = Result<Option<PathBuf>, String>;

/// How a file is to be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opener {
    /// The program the system associates with the file type.
    Default,
    /// The system's own "open with" program list.
    Chooser,
    /// A program the user picked.
    Program(PathBuf),
}

#[cfg(all(feature = "legacy", not(feature = "native")))]
pub fn is_desktop() -> bool {
    cfg!(any(target_os = "windows", target_os = "macos", target_os = "linux"))
}

pub fn open(opener: &Opener, file: &Path) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        // Phones have a single "open with" sheet that serves both cases.
        let _ = opener;
        mobile::open_with_chooser(file)
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        match opener {
            Opener::Default => desktop::open_default(file),
            Opener::Chooser => desktop::open_with_chooser(file),
            Opener::Program(program) => desktop::open_with(program, file),
        }
    }
}

pub async fn pick_program() -> Picked {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        Ok(None)
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        desktop::pick_program().await
    }
}

pub async fn pick_key_file() -> Picked {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        Ok(mobile::pick_file())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        desktop::pick_key_file().await
    }
}

pub async fn pick_folder(title: &str) -> Picked {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = title;
        Ok(mobile::pick_folder())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        desktop::pick_folder(title).await
    }
}

/// Asks for a local destination filename, including the save/overwrite prompt.
pub async fn save_file(title: &str, file_name: &str) -> Picked {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        Ok(rfd::FileDialog::new().set_title(title).set_file_name(file_name).save_file())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        desktop::save_file(title, file_name).await
    }
}

/// True where the system offers its own "open with" list, so the app does not
/// ask for a program file itself.
pub fn uses_system_chooser() -> bool {
    cfg!(any(target_os = "android", target_os = "ios", target_os = "windows"))
}
