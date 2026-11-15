use std::path::Path;

use crate::model::{PROTOCOL_LOCAL, PROTOCOL_FTP, PROTOCOL_SFTP};

pub fn is_remote(protocol: &str) -> bool {
    protocol == PROTOCOL_FTP || protocol == PROTOCOL_SFTP
}

pub fn join(protocol: &str, base: &str, name: &str) -> String {
    if protocol == PROTOCOL_LOCAL {
        Path::new(base).join(name).to_string_lossy().into_owned()
    } else if base.is_empty() || base == "/" {
        format!("/{name}")
    } else if base.ends_with('/') {
        format!("{base}{name}")
    } else {
        format!("{base}/{name}")
    }
}

pub fn parent(protocol: &str, path: &str) -> Option<String> {
    if protocol == PROTOCOL_LOCAL {
        if path.is_empty() {
            return None;
        }
        if cfg!(windows) && is_windows_drive_root(path) {
            return Some(String::new());
        }
        match Path::new(path).parent() {
            None => {
                if cfg!(windows) {
                    Some(String::new())
                } else {
                    None
                }
            }
            Some(parent) if parent.as_os_str().is_empty() => {
                if cfg!(windows) {
                    Some(String::new())
                } else {
                    None
                }
            }
            Some(parent) => Some(parent.to_string_lossy().into_owned()),
        }
    } else if path.is_empty() || path == "/" {
        None
    } else {
        let trimmed = path.trim_end_matches('/');
        match trimmed.rfind('/') {
            Some(0) => Some("/".into()),
            Some(idx) => Some(trimmed[..idx].to_string()),
            None => Some("/".into()),
        }
    }
}

/// Top of the tree: "此电脑" (empty path) for local Windows, `/` everywhere else.
pub fn root(protocol: &str) -> String {
    if protocol == PROTOCOL_LOCAL && cfg!(windows) {
        String::new()
    } else {
        "/".into()
    }
}

pub fn is_root(protocol: &str, path: &str) -> bool {
    if is_remote(protocol) {
        path == "/"
    } else {
        path == root(protocol)
    }
}

/// Deletion protects drive/share roots as well as the navigation root.
pub fn is_delete_root(protocol: &str, path: &str) -> bool {
    if path.trim().is_empty() {
        return true;
    }
    if is_remote(protocol) {
        return normalize_remote(path) == "/";
    }
    (Path::new(path).is_absolute() && Path::new(path).parent().is_none())
        || (cfg!(windows) && is_windows_delete_root(path))
}

pub async fn check_delete_path(protocol: &str, path: &str) -> crate::error::Result<()> {
    let mut protected = is_delete_root(protocol, path);
    if !protected && protocol == PROTOCOL_LOCAL {
        if let Ok(real) = tokio::fs::canonicalize(path).await {
            protected = is_delete_root(protocol, &real.to_string_lossy());
        }
    }
    if protected {
        return Err(crate::error::Error::message("不能删除根目录"));
    }
    Ok(())
}

fn is_windows_delete_root(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    let tail = if path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic() {
        &path[2..]
    } else if let Some(unc) = path.strip_prefix("//").or_else(|| path.strip_prefix("UNC/")) {
        let mut parts = unc.split('/').filter(|part| !part.is_empty());
        // A share root contains a server and a share, with no directory below it.
        if parts.next().is_none() || parts.next().is_none() {
            return true;
        }
        return normalize_remote(&format!("/{}", parts.collect::<Vec<_>>().join("/"))) == "/";
    } else {
        path
    };
    tail.is_empty() || (tail.starts_with('/') && normalize_remote(tail) == "/")
}

/// Resolve POSIX components for backends without a realpath operation.
pub fn normalize_remote(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|part| *part != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            _ => parts.push(part),
        }
    }
    format!("{}{}", if absolute { "/" } else { "" }, parts.join("/"))
}

/// Ignore redundant separators and dots, but keep `..`: a preceding component
/// might be a symlink, whose parent must be resolved by the filesystem.
pub fn same_path(protocol: &str, left: &str, right: &str) -> bool {
    if protocol == PROTOCOL_LOCAL {
        return Path::new(left) == Path::new(right);
    }
    fn components(path: &str) -> impl Iterator<Item = &str> {
        path.split('/').filter(|part| !part.is_empty() && *part != ".")
    }
    left.starts_with('/') == right.starts_with('/') && components(left).eq(components(right))
}

pub fn file_name(protocol: &str, path: &str) -> String {
    if protocol == PROTOCOL_LOCAL {
        Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| path.to_string())
    } else {
        let trimmed = path.trim_end_matches('/');
        trimmed
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or(trimmed)
            .to_string()
    }
}

pub fn duplicate_name(name: &str) -> String {
    numbered_name(name, 1)
}

pub fn numbered_name(name: &str, n: u32) -> String {
    if let Some((stem, ext)) = split_ext(name) {
        if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        }
    } else {
        format!("{name} ({n})")
    }
}

fn split_ext(name: &str) -> Option<(&str, &str)> {
    let dot = name.rfind('.')?;
    if dot == 0 {
        return None;
    }
    // "backup.tar.gz" counts as one extension: "backup (1).tar.gz".
    let lower = name.to_ascii_lowercase();
    for compressed in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"] {
        if lower.ends_with(compressed) && name.len() > compressed.len() {
            let cut = name.len() - compressed.len();
            return Some((&name[..cut], &name[cut + 1..]));
        }
    }
    Some((&name[..dot], &name[dot + 1..]))
}

pub fn local_root_label(path: &str) -> bool {
    path.is_empty() || Path::new(path).components().next().is_none() || path == "/"
}

pub fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '\0' => '_',
            _ => ch,
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "file".into()
    } else {
        trimmed.to_string()
    }
}

/// A single path component the user typed: no separators, not `.` or `..`.
pub fn checked_file_name(name: &str) -> crate::error::Result<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(crate::error::Error::message("file name is empty"));
    }
    if trimmed.contains(['/', '\\', '\0']) {
        return Err(crate::error::Error::message("file name cannot contain path separators"));
    }
    Ok(trimmed)
}

/// Where a remote session should open. `~` is the directory the server
/// puts the user in after login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HomeSpec {
    Login,
    UnderLogin(String),
    Path(String),
}

pub fn normalize_home(home: &str) -> String {
    let home = home.trim().replace('\u{FF5E}', "~").replace('\u{223C}', "~");
    if home.is_empty() { "~".into() } else { home }
}

pub fn is_concrete_path(path: &str) -> bool {
    match home_spec(path) {
        HomeSpec::Path(value) => !value.is_empty() && value != "." && value != "..",
        HomeSpec::Login | HomeSpec::UnderLogin(_) => false,
    }
}

pub fn home_spec(home: &str) -> HomeSpec {
    let home = normalize_home(home);
    let home = home.as_str();
    if home == "~" || home == "~/" {
        HomeSpec::Login
    } else if let Some(rest) = home.strip_prefix("~/") {
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() {
            HomeSpec::Login
        } else {
            HomeSpec::UnderLogin(rest.to_string())
        }
    } else {
        HomeSpec::Path(home.to_string())
    }
}

pub fn local_home() -> String {
    dirs::home_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "C:\\".into()
            } else {
                "/".into()
            }
        })
}

pub fn is_windows_drive_list(path: &str) -> bool {
    cfg!(windows) && path.is_empty()
}

pub fn is_windows_drive_root(path: &str) -> bool {
    let stem = path.trim().trim_end_matches(['\\', '/']);
    let bytes = stem.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// True when `candidate` is `ancestor` itself or lies somewhere below it.
/// Compared by whole path components, so `/a/bc` is not inside `/a/b`.
pub fn is_within(protocol: &str, ancestor: &str, candidate: &str) -> bool {
    if protocol == PROTOCOL_LOCAL {
        return Path::new(candidate).starts_with(Path::new(ancestor));
    }
    let ancestor = ancestor.trim_end_matches('/');
    let candidate = candidate.trim_end_matches('/');
    candidate == ancestor
        || candidate
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_protects_windows_drives_and_network_share_roots() {
        for path in [
            "", "/", "C:", "C:\\", "D:/", "C:\\.", "C:\\folder\\..",
            "\\\\server\\share", "\\\\server\\share\\.", "//server/share/a/..",
            "\\\\?\\C:\\", "\\\\?\\UNC\\server\\share\\",
        ] {
            assert!(is_windows_delete_root(path), "{path:?}");
        }
        for path in ["C:\\folder", "D:/folder/file.txt", "C:relative", "//server/share/folder"] {
            assert!(!is_windows_delete_root(path), "{path:?}");
        }
        for path in ["/", "//", "/.", "/a/..", "/../"] {
            assert!(is_delete_root(PROTOCOL_SFTP, path), "{path:?}");
        }
        assert!(!is_delete_root(PROTOCOL_SFTP, "/a"));
        assert!(!is_delete_root(PROTOCOL_SFTP, "C:"));
    }

    #[test]
    fn same_directory_ignores_dots_without_resolving_symlink_parents() {
        for protocol in [PROTOCOL_LOCAL, PROTOCOL_SFTP, PROTOCOL_FTP] {
            assert!(same_path(protocol, "/data", "/data/./"));
            assert!(!same_path(protocol, "/data", "/data/link/.."));
        }
        assert_eq!(normalize_remote("/data/./dir/../file"), "/data/file");
        assert_eq!(normalize_remote("/../../file"), "/file");
        assert_eq!(normalize_remote("../../file"), "../../file");
    }

    #[test]
    fn within_compares_whole_components() {
        assert!(is_within(PROTOCOL_SFTP, "/a/b", "/a/b"));
        assert!(is_within(PROTOCOL_SFTP, "/a/b", "/a/b/c/d"));
        assert!(is_within(PROTOCOL_SFTP, "/a/b/", "/a/b/c"));
        assert!(!is_within(PROTOCOL_SFTP, "/a/b", "/a/bc"));
        assert!(!is_within(PROTOCOL_SFTP, "/a/b", "/a"));
        assert!(is_within(PROTOCOL_FTP, "/", "/x"));
        assert!(is_within(PROTOCOL_LOCAL, "/a/b", "/a/b/c"));
        assert!(!is_within(PROTOCOL_LOCAL, "/a/b", "/a/bc"));
    }

    #[test]
    fn checked_file_name_accepts_only_single_components() {
        assert_eq!(checked_file_name(" a.txt ").unwrap(), "a.txt");
        for bad in ["", "  ", ".", "..", "a/b", "a\\b", "x\0y"] {
            assert!(checked_file_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn root_is_the_top_of_each_tree() {
        assert_eq!(root(PROTOCOL_SFTP), "/");
        assert_eq!(root(PROTOCOL_FTP), "/");
        assert!(is_root(PROTOCOL_SFTP, "/"));
        assert!(!is_root(PROTOCOL_SFTP, "/var"));
        assert!(!is_root(PROTOCOL_SFTP, "~"));
        assert_eq!(is_root(PROTOCOL_LOCAL, &root(PROTOCOL_LOCAL)), true);
        assert!(!is_root(PROTOCOL_LOCAL, "/home/x"));
        if cfg!(windows) {
            assert_eq!(root(PROTOCOL_LOCAL), "");
        } else {
            assert_eq!(root(PROTOCOL_LOCAL), "/");
        }
    }

    #[test]
    fn remote_join_and_parent() {
        assert_eq!(join(PROTOCOL_SFTP, "/var", "log"), "/var/log");
        assert_eq!(join(PROTOCOL_FTP, "/", "pub"), "/pub");
        assert_eq!(parent(PROTOCOL_SFTP, "/var/log"), Some("/var".into()));
        assert_eq!(parent(PROTOCOL_SFTP, "/var"), Some("/".into()));
        assert_eq!(parent(PROTOCOL_SFTP, "/"), None);
        assert_eq!(file_name(PROTOCOL_SFTP, "/var/log"), "log");
    }

    #[test]
    fn tilde_is_the_login_directory() {
        assert_eq!(home_spec(""), HomeSpec::Login);
        assert_eq!(home_spec("~"), HomeSpec::Login);
        assert_eq!(home_spec("~/"), HomeSpec::Login);
        assert_eq!(home_spec("~/projects"), HomeSpec::UnderLogin("projects".into()));
        assert_eq!(home_spec("/var/www"), HomeSpec::Path("/var/www".into()));
        assert_eq!(home_spec("～"), HomeSpec::Login);
        assert!(!is_concrete_path("~"));
        assert!(is_concrete_path("/home/user"));
    }

    #[test]
    fn numbered_copy_name() {
        assert_eq!(numbered_name("notes.txt", 2), "notes (2).txt");
        assert_eq!(duplicate_name("dir"), "dir (1)");
        assert_eq!(numbered_name("backup.tar.gz", 1), "backup (1).tar.gz");
        assert_eq!(numbered_name("Backup.TAR.XZ", 3), "Backup (3).TAR.XZ");
        assert_eq!(numbered_name(".tar.gz", 1), ".tar (1).gz");
    }

    #[test]
    fn sanitize_rejects_traversal() {
        assert_eq!(sanitize_file_name("../etc/passwd"), ".._etc_passwd");
        assert_eq!(sanitize_file_name(".."), "file");
    }

    #[test]
    fn windows_drive_root_shape() {
        assert!(is_windows_drive_root(r"C:\"));
        assert!(is_windows_drive_root("D:/"));
        assert!(is_windows_drive_root("e:"));
        assert!(!is_windows_drive_root(r"C:\Users"));
        assert!(!is_windows_drive_root(""));
        assert!(!is_windows_drive_root("/home"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_up_from_drive_reaches_computer() {
        assert_eq!(parent(PROTOCOL_LOCAL, r"C:\Users"), Some(r"C:\".into()));
        assert_eq!(parent(PROTOCOL_LOCAL, r"C:\"), Some(String::new()));
        assert_eq!(parent(PROTOCOL_LOCAL, "C:"), Some(String::new()));
        assert_eq!(parent(PROTOCOL_LOCAL, ""), None);
        assert!(is_windows_drive_list(""));
    }
}
