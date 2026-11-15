use crate::error::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    TarGz,
    TarBz2,
    TarXz,
    Tar,
}

pub fn is_archive(name: &str) -> bool {
    kind_of(name).is_some()
}

pub fn stem(name: &str) -> Option<String> {
    let (base, _) = split_archive(name)?;
    let stem = if base.is_empty() { "archive" } else { base };
    Some(stem.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
    TarBz2,
    TarXz,
    Tar,
}

impl ArchiveFormat {
    pub const ALL: [ArchiveFormat; 5] = [
        ArchiveFormat::Zip,
        ArchiveFormat::TarGz,
        ArchiveFormat::TarBz2,
        ArchiveFormat::TarXz,
        ArchiveFormat::Tar,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::Tar => "tar",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::Tar => "tar",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::TarGz => ".tar.gz",
            Self::TarBz2 => ".tar.bz2",
            Self::TarXz => ".tar.xz",
            Self::Tar => ".tar",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|format| format.id() == value)
    }
}

pub fn ensure_archive_name(name: &str, format: ArchiveFormat) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err(Error::message("压缩包名称无效"));
    }
    let lower = name.to_ascii_lowercase();
    for known in ArchiveFormat::ALL {
        let extension = known.extension();
        if lower.ends_with(extension) {
            let stem = &name[..name.len() - extension.len()];
            if stem.is_empty() || stem.ends_with('.') {
                return Err(Error::message("压缩包名称无效"));
            }
            return Ok(format!("{stem}{}", format.extension()));
        }
    }
    Ok(format!("{name}{}", format.extension()))
}

pub fn compress_command(directory: &str, names: &[String], archive_path: &str, format: ArchiveFormat) -> Result<String> {
    let members = member_names(names)?;
    let directory = shell_quote(directory)?;
    let archive = shell_quote(archive_path)?;
    let listed = members.iter().map(|name| shell_quote(name)).collect::<Result<Vec<_>>>()?.join(" ");
    let command = match format {
        ArchiveFormat::Zip => format!("cd -- {directory} && zip -r -q -- {archive} {listed}"),
        ArchiveFormat::TarGz => format!("tar -czf {archive} -C {directory} -- {listed}"),
        ArchiveFormat::TarBz2 => format!("tar -cjf {archive} -C {directory} -- {listed}"),
        ArchiveFormat::TarXz => format!("tar -cJf {archive} -C {directory} -- {listed}"),
        ArchiveFormat::Tar => format!("tar -cf {archive} -C {directory} -- {listed}"),
    };
    Ok(command)
}

pub struct LocalCompress {
    pub program: &'static str,
    pub args: Vec<String>,
    pub current_dir: Option<String>,
}

pub fn local_compress(directory: &str, names: &[String], archive_path: &str, format: ArchiveFormat) -> Result<LocalCompress> {
    let members = member_names(names)?;
    let (program, mut args, current_dir) = match format {
        ArchiveFormat::Zip => (
            "zip",
            vec!["-r".into(), "-q".into(), "--".into(), archive_path.to_string()],
            Some(directory.to_string()),
        ),
        ArchiveFormat::TarGz => (
            "tar",
            vec!["-czf".into(), archive_path.to_string(), "-C".into(), directory.to_string(), "--".into()],
            None,
        ),
        ArchiveFormat::TarBz2 => (
            "tar",
            vec!["-cjf".into(), archive_path.to_string(), "-C".into(), directory.to_string(), "--".into()],
            None,
        ),
        ArchiveFormat::TarXz => (
            "tar",
            vec!["-cJf".into(), archive_path.to_string(), "-C".into(), directory.to_string(), "--".into()],
            None,
        ),
        ArchiveFormat::Tar => (
            "tar",
            vec!["-cf".into(), archive_path.to_string(), "-C".into(), directory.to_string(), "--".into()],
            None,
        ),
    };
    args.extend(members);
    Ok(LocalCompress { program, args, current_dir })
}

fn member_names(names: &[String]) -> Result<Vec<String>> {
    if names.is_empty() {
        return Err(Error::message("没有要压缩的文件"));
    }
    names
        .iter()
        .map(|name| {
            if name.is_empty()
                || name == "."
                || name == ".."
                || name.contains('/')
                || name.contains('\\')
                || name.contains('\0')
            {
                return Err(Error::message(format!("不能压缩 {name}")));
            }
            Ok(name.clone())
        })
        .collect()
}

pub fn extract_command(archive_path: &str, dest_dir: &str, overwrite: bool) -> Result<String> {
    let name = archive_path.rsplit('/').next().unwrap_or(archive_path);
    let kind = kind_of(name).ok_or_else(|| Error::message("unsupported archive"))?;
    let archive = shell_quote(archive_path)?;
    let dest = shell_quote(dest_dir)?;
    let extract = match kind {
        ArchiveKind::Zip if overwrite => format!("unzip -o -q {archive} -d {dest}"),
        ArchiveKind::Zip => format!("unzip -n -q {archive} -d {dest}"),
        ArchiveKind::TarGz => tar_extract("z", &archive, &dest, overwrite),
        ArchiveKind::TarBz2 => tar_extract("j", &archive, &dest, overwrite),
        ArchiveKind::TarXz => tar_extract("J", &archive, &dest, overwrite),
        ArchiveKind::Tar => tar_extract("", &archive, &dest, overwrite),
    };
    Ok(format!("mkdir -p -- {dest} && {extract}"))
}

fn tar_extract(compression: &str, archive: &str, dest: &str, overwrite: bool) -> String {
    let keep = if overwrite { "" } else { " --keep-old-files" };
    format!("tar -x{compression}f {archive} -C {dest}{keep}")
}

fn kind_of(name: &str) -> Option<ArchiveKind> {
    split_archive(name).map(|(_, kind)| kind)
}

fn split_archive(name: &str) -> Option<(&str, ArchiveKind)> {
    let lower = name.to_ascii_lowercase();
    const COMPOUND: &[(&str, ArchiveKind)] = &[
        (".tar.gz", ArchiveKind::TarGz),
        (".tar.bz2", ArchiveKind::TarBz2),
        (".tar.xz", ArchiveKind::TarXz),
        (".tgz", ArchiveKind::TarGz),
        (".tbz2", ArchiveKind::TarBz2),
        (".txz", ArchiveKind::TarXz),
    ];
    for (ext, kind) in COMPOUND {
        if lower.ends_with(ext) {
            return Some((&name[..name.len() - ext.len()], *kind));
        }
    }
    const SIMPLE: &[(&str, ArchiveKind)] = &[(".zip", ArchiveKind::Zip), (".tar", ArchiveKind::Tar)];
    for (ext, kind) in SIMPLE {
        if lower.ends_with(ext) {
            return Some((&name[..name.len() - ext.len()], *kind));
        }
    }
    None
}

/// `rm -rf` for a remote directory. Refuses anything that is not a
/// normalized absolute path at least two levels deep, so a bad path can never
/// turn into a wipe of `/` or a top-level system directory. Callers fall back
/// to the slow client-side delete when this returns an error.
pub fn remote_remove_dir_command(path: &str) -> Result<String> {
    let trimmed = path.trim_end_matches('/');
    if !trimmed.starts_with('/') {
        return Err(Error::message("remote delete needs an absolute path"));
    }
    let parts: Vec<&str> = trimmed.split('/').skip(1).collect();
    if parts.len() < 2 {
        return Err(Error::message("remote delete refuses top-level directories"));
    }
    if parts.iter().any(|part| part.is_empty() || *part == "." || *part == "..") {
        return Err(Error::message("remote delete needs a normalized path"));
    }
    Ok(format!("rm -rf -- {}", shell_quote(trimmed)?))
}

fn shell_quote(value: &str) -> Result<String> {
    if value.contains('\0') || value.contains('\n') || value.contains('\r') {
        return Err(Error::message("archive path cannot be passed to the remote shell"));
    }
    Ok(format!("'{}'", value.replace('\'', "'\\''")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_compound_suffix() {
        assert_eq!(stem("backup.tar.gz").as_deref(), Some("backup"));
        assert_eq!(stem("Photos.ZIP").as_deref(), Some("Photos"));
        assert!(is_archive("data.tgz"));
        assert!(!is_archive("notes.txt"));
    }

    #[test]
    fn quotes_remote_paths() {
        let command = extract_command("/var/it's.zip", "/var/it's", true).expect("command");
        assert!(command.contains("unzip -o -q"));
        assert!(command.contains("'/var/it'\\''s.zip'"));
        assert!(command.starts_with("mkdir -p -- "));
        let kept = extract_command("/tmp/a.tar.gz", "/tmp/out", false).expect("command");
        assert!(kept.contains("--keep-old-files"));
    }

    #[test]
    fn remote_remove_is_guarded() {
        assert_eq!(
            remote_remove_dir_command("/home/u/it's/").unwrap(),
            "rm -rf -- '/home/u/it'\\''s'"
        );
        assert!(remote_remove_dir_command("/").is_err());
        assert!(remote_remove_dir_command("//").is_err());
        assert!(remote_remove_dir_command("/etc").is_err());
        assert!(remote_remove_dir_command("/home/").is_err());
        assert!(remote_remove_dir_command("relative/dir").is_err());
        assert!(remote_remove_dir_command("~/x/y").is_err());
        assert!(remote_remove_dir_command("/home/u/../etc").is_err());
        assert!(remote_remove_dir_command("/home/./u").is_err());
        assert!(remote_remove_dir_command("/home//u").is_err());
        assert!(remote_remove_dir_command("/home/u\n/x").is_err());
    }

    #[test]
    fn names_an_archive_for_the_chosen_format() {
        assert_eq!(ensure_archive_name("backup", ArchiveFormat::TarGz).unwrap(), "backup.tar.gz");
        assert_eq!(ensure_archive_name("backup.zip", ArchiveFormat::TarGz).unwrap(), "backup.tar.gz");
        assert!(ensure_archive_name("../x", ArchiveFormat::Zip).is_err());
    }

    #[test]
    fn quotes_compress_members() {
        let command = compress_command("/var/it's", &["a b".into(), "c".into()], "/var/out.tar.gz", ArchiveFormat::TarGz).unwrap();
        assert!(command.contains("'/var/it'\\''s'"));
        assert!(command.contains("'a b'"));
        assert!(command.starts_with("tar -czf "));
    }
}
