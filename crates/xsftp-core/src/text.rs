use crate::error::{Error, Result};

pub const MAX_EDIT_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxKind {
    Plain,
    Rust,
    Clike,
    Python,
    Shell,
    Sql,
    Markup,
    Css,
    Json,
    Yaml,
    Toml,
    Ini,
    Markdown,
    Diff,
}

impl SyntaxKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Plain => "纯文本",
            Self::Rust => "Rust",
            Self::Clike => "C / JS / Go",
            Self::Python => "Python",
            Self::Shell => "Shell",
            Self::Sql => "SQL",
            Self::Markup => "HTML / XML",
            Self::Css => "CSS",
            Self::Json => "JSON",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
            Self::Ini => "配置",
            Self::Markdown => "Markdown",
            Self::Diff => "Diff",
        }
    }
}

pub fn check_editable_size(size: Option<u64>) -> Result<u64> {
    let bytes = size.unwrap_or(0);
    if bytes > MAX_EDIT_BYTES {
        return Err(Error::message("文件超过 10 MB，不能用文本编辑器打开"));
    }
    Ok(bytes)
}

pub fn decode_editable_text(bytes: &[u8]) -> Result<String> {
    if bytes.len() as u64 > MAX_EDIT_BYTES {
        return Err(Error::message("文件超过 10 MB，不能用文本编辑器打开"));
    }
    if bytes.iter().take(8192).any(|byte| *byte == 0) {
        return Err(Error::message("这是二进制文件，不能作为文本编辑"));
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| Error::message("文件不是 UTF-8 文本，不能编辑"))?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(text).to_string())
}

pub fn is_recognized_text(name: &str) -> bool {
    detect_syntax(name).is_some()
}

pub fn syntax_for_name(name: &str) -> SyntaxKind {
    detect_syntax(name).unwrap_or(SyntaxKind::Plain)
}

/// Detects the syntax based on the file name, including recognized plain text files.
pub fn detect_syntax(name: &str) -> Option<SyntaxKind> {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let exact = match lower.as_str() {
        "makefile" | "gnumakefile" | "justfile" | "dockerfile" | "containerfile"
        | "vagrantfile" | "gemfile" | "rakefile" | "procfile" | "Jenkinsfile" | "jenkinsfile"
        | "cmakelists.txt" | ".bashrc" | ".bash_profile" | ".bash_logout" | ".profile"
        | ".zshrc" | ".zprofile" | ".zshenv" | ".shrc" => Some(SyntaxKind::Shell),
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".dockerignore" | ".cursorignore"
        | ".npmignore" | ".eslintignore" | ".prettierignore" | ".editorconfig" | ".env"
        | ".npmrc" | ".yarnrc" | ".curlrc" | ".wgetrc" | ".gitconfig" | "hosts" | "fstab"
        | "crontab" | "resolv.conf" | "sshd_config" | "ssh_config" | "nginx.conf" => {
            Some(SyntaxKind::Ini)
        }
        "cargo.lock" | "poetry.lock" | "uv.lock" | "pipfile" => Some(SyntaxKind::Toml),
        "readme" | "license" | "copying" | "changelog" | "authors" | "notice" | "todo" => {
            Some(SyntaxKind::Plain)
        }
        _ => None,
    };
    if exact.is_some() {
        return exact;
    }
    if lower.starts_with(".env.") {
        return Some(SyntaxKind::Ini);
    }
    if lower.starts_with("dockerfile.") || lower.starts_with("containerfile.") {
        return Some(SyntaxKind::Shell);
    }
    let (_, ext) = lower.rsplit_once('.')?;
    match ext {
        "rs" => Some(SyntaxKind::Rust),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" | "ino" | "cs" | "java" | "kt"
        | "kts" | "scala" | "go" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx"
        | "swift" | "dart" | "php" | "groovy" | "gradle" | "zig" | "v" | "sv" | "svh" | "proto"
        | "glsl" | "vert" | "frag" | "hlsl" | "wgsl" | "sol" | "odin" | "gleam" => {
            Some(SyntaxKind::Clike)
        }
        "py" | "pyi" | "pyw" | "rb" | "gemspec" | "lua" | "r" | "jl" | "nim" | "cr" | "ex"
        | "exs" | "erl" | "hrl" | "pl" | "pm" | "tcl" | "star" | "bzl" => Some(SyntaxKind::Python),
        "sh" | "bash" | "zsh" | "fish" | "ksh" | "csh" | "tcsh" | "nu" | "ps1" | "psm1"
        | "psd1" | "bat" | "cmd" | "awk" | "sed" | "mk" | "make" | "cmake" | "dockerfile" => {
            Some(SyntaxKind::Shell)
        }
        "sql" | "ddl" | "dml" | "pgsql" | "mysql" | "cql" | "prql" => Some(SyntaxKind::Sql),
        "html" | "htm" | "xhtml" | "xml" | "svg" | "vue" | "svelte" | "astro" | "plist"
        | "xaml" | "axaml" | "csproj" | "vbproj" | "fsproj" | "props" | "targets" | "sln"
        | "urdf" | "xacro" | "launch" | "wsdl" | "xsd" | "xsl" | "xslt" | "rss" | "atom"
        | "jsp" | "jspx" | "erb" | "ejs" | "hbs" | "mustache" | "twig" | "jinja" | "jinja2"
        | "j2" | "liquid" => Some(SyntaxKind::Markup),
        "css" | "scss" | "sass" | "less" | "styl" | "pcss" | "postcss" => Some(SyntaxKind::Css),
        "json" | "jsonc" | "json5" | "jsonl" | "ndjson" | "geojson" | "har" | "avsc"
        | "webmanifest" | "babelrc" | "eslintrc" | "prettierrc" | "stylelintrc" => {
            Some(SyntaxKind::Json)
        }
        "yaml" | "yml" | "clang-format" | "clang-tidy" => Some(SyntaxKind::Yaml),
        "toml" | "cargo" | "pdm" | "pipfile" => Some(SyntaxKind::Toml),
        "ini" | "cfg" | "conf" | "config" | "cnf" | "properties" | "prop" | "env" | "rc"
        | "reg" | "inf" | "desktop" | "Repo" | "repo" | "hosts" | "htaccess" | "npmrc"
        | "service" | "socket" | "timer" | "mount" | "automount" | "path" | "target" | "slice"
        | "scope" | "swap" | "device" | "editorconfig" | " gitconfig" | "flake8" | "pylintrc"
        | "tf" | "tfvars" | "hcl" | "nomad" | "nix" | "dhall" | "cue" | "ron" | "kdl"
        | "graphql" | "gql" | "prisma" => Some(SyntaxKind::Ini),
        "md" | "markdown" | "mdown" | "mkd" | "mdx" | "rst" | "adoc" | "asciidoc" | "org"
        | "tex" | "bib" | "sty" | "cls" | "typ" => Some(SyntaxKind::Markdown),
        "diff" | "patch" => Some(SyntaxKind::Diff),
        "txt" | "text" | "log" | "out" | "err" | "csv" | "tsv" | "psv" | "ssv" | "sub" | "srt"
        | "vtt" | "ass" | "ssa" | "lrc" | "nfo" | "me" | "1" | "2" | "3" | "4" | "5" | "6"
        | "7" | "8" | "man" | "po" | "pot" | "vim" | "vimrc" | "lisp" | "el" | "clj" | "cljs"
        | "cljc" | "edn" | "scm" | "ss" | "rkt" | "hs" | "lhs" | "ml" | "mli" | "fs" | "fsi"
        | "fsx" | "ocaml" | "elm" | "purs" | "pas" | "pp" | "dpr" | "f" | "for" | "f90" | "f95"
        | "f03" | "f08" | "cob" | "cbl" | "ada" | "adb" | "ads" | "asm" | "s" | "nasm" | "masm"
        | "ld" | "lds" | "map" | "csvs" => Some(SyntaxKind::Plain),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_common_code_and_configs() {
        assert_eq!(detect_syntax("main.rs"), Some(SyntaxKind::Rust));
        assert_eq!(detect_syntax("app.tsx"), Some(SyntaxKind::Clike));
        assert_eq!(detect_syntax("Dockerfile"), Some(SyntaxKind::Shell));
        assert_eq!(detect_syntax("Containerfile.dev"), Some(SyntaxKind::Shell));
        assert_eq!(detect_syntax(".bashrc"), Some(SyntaxKind::Shell));
        assert_eq!(detect_syntax("compose.yaml"), Some(SyntaxKind::Yaml));
        assert_eq!(detect_syntax("Cargo.toml"), Some(SyntaxKind::Toml));
        assert_eq!(detect_syntax(".env.local"), Some(SyntaxKind::Ini));
        assert_eq!(detect_syntax("app.service"), Some(SyntaxKind::Ini));
        assert_eq!(detect_syntax("schema.sql"), Some(SyntaxKind::Sql));
        assert_eq!(detect_syntax("data.sqlite"), None);
        assert_eq!(detect_syntax("archive.tar.gz"), None);
        assert_eq!(detect_syntax("photo.png"), None);
    }

    #[test]
    fn rejects_large_or_binary_buffers() {
        assert!(check_editable_size(Some(MAX_EDIT_BYTES)).is_ok());
        assert!(check_editable_size(Some(MAX_EDIT_BYTES + 1)).is_err());
        assert!(decode_editable_text(b"hello\nworld").is_ok());
        assert!(decode_editable_text(b"bin\0ary").is_err());
    }
}
