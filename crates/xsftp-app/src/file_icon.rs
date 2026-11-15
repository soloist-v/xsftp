use xsftp_core::text::{detect_syntax, SyntaxKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileIconKind {
    Folder,
    Disk,
    File,
    Text,
    Code,
    Config,
    Script,
    Log,
    Image,
    Audio,
    Video,
    Archive,
    Pdf,
    Document,
    Spreadsheet,
    Presentation,
    Executable,
    Font,
    Database,
}

pub(crate) fn kind_for(name: &str, is_dir: bool) -> FileIconKind {
    use FileIconKind::*;

    if is_dir {
        return match name.as_bytes() {
            [letter, b':', b'\\' | b'/'] | [letter, b':'] if letter.is_ascii_alphabetic() => Disk,
            _ => Folder,
        };
    }

    let name = name.trim().to_ascii_lowercase();
    let extension = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    match extension {
        "png" | "jpg" | "jpeg" | "jpe" | "jfif" | "gif" | "webp" | "bmp" | "dib" | "ico"
        | "tif" | "tiff" | "heic" | "heif" | "avif" | "raw" | "cr2" | "nef" | "dng" | "psd"
        | "ai" | "eps" | "svg" => Image,
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "oga" | "m4a" | "wma" | "aiff" | "aif"
        | "opus" | "mid" | "midi" => Audio,
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "m4v" | "flv" | "mpeg" | "mpg" | "mpe"
        | "m2ts" | "3gp" => Video,
        "zip" | "tar" | "gz" | "tgz" | "tbz" | "tbz2" | "txz" | "bz2" | "xz" | "7z" | "rar"
        | "iso" | "dmg" | "cab" | "zst" | "lz" | "lz4" | "lzma" | "cpio" | "arj" | "z" => Archive,
        "pdf" => Pdf,
        "doc" | "docx" | "odt" | "rtf" | "pages" | "wps" => Document,
        "xls" | "xlsx" | "ods" | "csv" | "tsv" | "numbers" => Spreadsheet,
        "ppt" | "pptx" | "odp" | "key" => Presentation,
        "exe" | "msi" | "com" | "scr" | "app" | "appimage" | "deb" | "rpm" | "apk" | "pkg"
        | "dll" | "so" | "dylib" => Executable,
        "ttf" | "otf" | "woff" | "woff2" | "eot" | "fon" => Font,
        "db" | "db3" | "sqlite" | "sqlite3" | "mdb" | "accdb" => Database,
        "log" => Log,
        "service" | "socket" | "timer" | "mount" | "path" | "target" | "psd1" => Config,
        _ if name.starts_with(".env.") => Config,
        _ => match detect_syntax(&name) {
            Some(SyntaxKind::Plain | SyntaxKind::Markdown) => Text,
            Some(SyntaxKind::Json | SyntaxKind::Yaml | SyntaxKind::Toml | SyntaxKind::Ini) => {
                Config
            }
            Some(SyntaxKind::Shell) => Script,
            Some(_) => Code,
            None => File,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{kind_for, FileIconKind::*};

    #[test]
    fn classifies_basic_types() {
        assert_eq!(kind_for("docs", true), Folder);
        assert_eq!(kind_for("C:\\", true), Disk);
        assert_eq!(kind_for("notes.txt", false), Text);
        assert_eq!(kind_for("main.rs", false), Code);
        assert_eq!(kind_for("photo.png", false), Image);
        assert_eq!(kind_for("song.mp3", false), Audio);
        assert_eq!(kind_for("clip.mp4", false), Video);
        assert_eq!(kind_for("pack.zip", false), Archive);
        assert_eq!(kind_for("data.tar.gz", false), Archive);
        assert_eq!(kind_for("spec.pdf", false), Pdf);
        assert_eq!(kind_for("letter.docx", false), Document);
        assert_eq!(kind_for("book.xlsx", false), Spreadsheet);
        assert_eq!(kind_for("talk.pptx", false), Presentation);
        assert_eq!(kind_for("app.exe", false), Executable);
        assert_eq!(kind_for("Inter.ttf", false), Font);
        assert_eq!(kind_for("app.sqlite", false), Database);
        assert_eq!(kind_for("blob.bin", false), File);
    }

    #[test]
    fn distinguishes_source_code_and_common_server_files() {
        for (name, kind) in [
            ("app.ts", Code),
            ("app.mts", Code),
            ("server.YAML", Config),
            (".env.production", Config),
            ("sshd_config", Config),
            ("backup.service", Config),
            ("backup.sh", Script),
            (".bashrc", Script),
            ("nginx.log", Log),
            ("logo.SVG", Image),
            ("release.TAR.XZ", Archive),
        ] {
            assert_eq!(kind_for(name, false), kind, "{name}");
        }
        assert_eq!(kind_for("images.svg", true), Folder);
    }
}
