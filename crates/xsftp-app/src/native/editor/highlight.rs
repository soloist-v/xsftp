use std::{sync::OnceLock, time::Duration};

use tokio::sync::watch;
use two_face::re_exports::syntect::parsing::{
    ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet,
};
use zgui::{prelude::*, vocab::text::TextSpan};
use zgui_ui_tokens::{use_theme, ColorScheme};

use super::super::track;

const MAX_HIGHLIGHT_BYTES: usize = 512 * 1024;
const MAX_LINE_BYTES: usize = 16 * 1024;
const UPDATE_INTERVAL: Duration = Duration::from_millis(90);

pub(super) fn bind(name: String, value: RwSignal<String, LocalStorage>, field: NodeRef) {
    let (notify, mut changes) = watch::channel(());
    track(move || {
        value.with(|_| ());
        notify.send_replace(());
    });

    let highlighted = RwSignal::new_local(None::<(String, Vec<TextSpan<Token>>)>);
    let scheme = use_theme().map(|theme| theme.scheme());
    track(move || {
        let dark = scheme.map_or(true, |scheme| scheme.get() == ColorScheme::Dark);
        highlighted.with(|result| match result {
            Some((source, spans)) if !spans.is_empty() => field.set_text_colors(
                source.clone(),
                spans
                    .iter()
                    .map(|span| TextSpan {
                        range: span.range.clone(),
                        value: span.value.rgb(dark),
                    })
                    .collect(),
            ),
            _ => field.set_text_colors(String::new(), Vec::new()),
        });
    });

    spawn_local(async move {
        while changes.changed().await.is_ok() {
            while let Ok(next) = tokio::time::timeout(UPDATE_INTERVAL, changes.changed()).await {
                if next.is_err() {
                    return;
                }
            }
            let source = value.with_untracked(|source| {
                (!source.is_empty() && source.len() <= MAX_HIGHLIGHT_BYTES).then(|| source.clone())
            });
            let Some(source) = source else {
                highlighted.set(None);
                continue;
            };
            let file = name.clone();
            let result = blocking(move || {
                let spans = tokenize(&file, &source);
                (source, spans)
            })
            .await;
            if matches!(changes.has_changed(), Ok(false)) {
                highlighted.set(Some(result));
            }
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Comment,
    Keyword,
    String,
    Literal,
    Function,
    Type,
    Key,
    Tag,
}

impl Token {
    fn rgb(self, dark: bool) -> [u8; 3] {
        let (light, night) = match self {
            Self::Comment => ([88, 100, 118], [148, 163, 184]),
            Self::Keyword => ([111, 46, 164], [204, 156, 255]),
            Self::String => ([30, 106, 49], [160, 218, 144]),
            Self::Literal => ([138, 69, 9], [248, 189, 122]),
            Self::Function => ([28, 80, 165], [143, 190, 255]),
            Self::Type => ([12, 105, 91], [120, 219, 196]),
            Self::Key => ([18, 99, 129], [129, 207, 239]),
            Self::Tag => ([161, 43, 66], [255, 160, 166]),
        };
        if dark {
            night
        } else {
            light
        }
    }
}

fn syntax_for<'a>(set: &'a SyntaxSet, name: &str, source: &str) -> Option<&'a SyntaxReference> {
    let name = name.to_ascii_lowercase();
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or_default();
    let alias = match name.as_str() {
        "containerfile" => Some("dockerfile"),
        ".shrc" => Some("sh"),
        ".clang-format" | ".clang-tidy" => Some("yaml"),
        ".npmrc" => Some("ini"),
        ".dockerignore" | ".npmignore" | ".eslintignore" | ".prettierignore" => Some("gitignore"),
        ".babelrc" | ".eslintrc" | ".prettierrc" | ".stylelintrc" => Some("json"),
        _ if name.starts_with(".env.") => Some("DotENV"),
        _ if name.starts_with("dockerfile.") || name.starts_with("containerfile.") => {
            Some("dockerfile")
        }
        _ => None,
    };
    alias
        .and_then(|alias| set.find_syntax_by_token(alias))
        .or_else(|| set.find_syntax_by_extension(&name))
        .or_else(|| {
            let extension = match ext {
                "conf" | "cnf" | "config" | "service" | "socket" | "timer" | "mount"
                | "automount" | "path" | "target" | "slice" | "scope" | "swap" | "device" => "ini",
                "jsonc" | "json5" | "jsonl" | "ndjson" => "json",
                _ => ext,
            };
            set.find_syntax_by_extension(extension)
        })
        .or_else(|| {
            let first = source.split('\n').next()?;
            (first.starts_with("#!") && first.len() <= MAX_LINE_BYTES)
                .then(|| set.find_syntax_by_first_line(first))
                .flatten()
        })
        .filter(|syntax| syntax.name != "Plain Text")
}

fn tokenize(name: &str, source: &str) -> Vec<TextSpan<Token>> {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    let set = SYNTAXES.get_or_init(two_face::syntax::extra_newlines);
    let Some(syntax) = syntax_for(set, name, source) else {
        return Vec::new();
    };

    let mut parser = ParseState::new(syntax);
    let mut scopes = ScopeStack::new();
    let mut spans = Vec::<TextSpan<Token>>::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        if line.len() > MAX_LINE_BYTES {
            // The continuation state after an unparsed line is unknown.
            break;
        }
        let Ok(ops) = parser.parse_line(line, set) else {
            break;
        };
        let end = line.trim_end_matches(['\r', '\n']).len();
        let mut cursor = 0;
        for (at, op) in ops {
            let at = at.min(end);
            if at > cursor {
                push_span(&mut spans, offset + cursor..offset + at, token(&scopes));
                cursor = at;
            }
            if scopes.apply(&op).is_err() {
                return spans;
            }
        }
        if cursor < end {
            push_span(&mut spans, offset + cursor..offset + end, token(&scopes));
        }
        offset += line.len();
    }
    spans
}

fn token(scopes: &ScopeStack) -> Option<Token> {
    use Token::*;
    static MAPPING_KEY: OnceLock<Scope> = OnceLock::new();
    let mapping_key = *MAPPING_KEY.get_or_init(|| Scope::new("meta.mapping.key").unwrap());
    if scopes
        .as_slice()
        .iter()
        .any(|scope| mapping_key.is_prefix_of(*scope))
    {
        return Some(Key);
    }
    static RULES: OnceLock<Vec<(Scope, Token)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        [
            ("comment", Comment),
            ("string", String),
            ("constant", Literal),
            ("keyword.name.ini", Key),
            ("keyword", Keyword),
            ("storage", Keyword),
            ("entity.name.tag.yaml", Key),
            ("entity.name.tag.toml", Key),
            ("entity.name.tag", Tag),
            ("entity.name.function", Function),
            ("support.function", Function),
            ("entity.name.type", Type),
            ("entity.name.class", Type),
            ("support.type.property-name", Key),
            ("support.type", Type),
            ("entity.other.attribute-name", Key),
            ("entity.name.table", Type),
            ("entity.section", Type),
            ("entity.name.section", Type),
            ("variable.other", Key),
            ("markup.heading", Keyword),
            ("markup.inserted", String),
            ("markup.deleted", Tag),
        ]
        .map(|(name, token)| (Scope::new(name).expect("valid scope prefix"), token))
        .into()
    });
    scopes.as_slice().iter().rev().find_map(|scope| {
        rules
            .iter()
            .find_map(|(prefix, token)| prefix.is_prefix_of(*scope).then_some(*token))
    })
}

fn push_span(
    spans: &mut Vec<TextSpan<Token>>,
    range: std::ops::Range<usize>,
    value: Option<Token>,
) {
    let Some(value) = value else { return };
    if let Some(last) = spans.last_mut() {
        if last.value == value && last.range.end == range.start {
            last.range.end = range.end;
            return;
        }
    }
    spans.push(TextSpan { range, value });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_grammars_for_code_and_configuration_files() {
        let set = two_face::syntax::extra_newlines();
        for (file, expected) in [
            ("main.RS", "Rust"),
            ("main.py", "Python"),
            ("main.go", "Go"),
            ("Program.cs", "C#"),
            ("app.tsx", "TypeScriptReact"),
            ("profile.ps1", "PowerShell"),
            ("server.yaml", "YAML"),
            ("settings.json", "JSON"),
            ("Cargo.lock", "TOML"),
            ("daemon.service", "INI"),
            ("application.properties", "Java Properties"),
            (".env.local", "DotENV"),
            ("Containerfile.dev", "Dockerfile"),
            ("nginx.conf", "nginx"),
            ("sshd_config", "SSHD Config"),
        ] {
            let grammar = syntax_for(&set, file, "");
            assert_eq!(
                grammar.map(|syntax| syntax.name.as_str()),
                Some(expected),
                "{file}"
            );
        }
        assert!(syntax_for(&set, "notes.txt", "fn not_code() {}").is_none());
        assert!(syntax_for(&set, "script", "#!/usr/bin/env python3")
            .is_some_and(|syntax| syntax.name == "Python"));
    }

    #[test]
    fn keeps_multiline_state_and_uses_utf8_byte_offsets() {
        let source = "/* 注释\r\ncontinues */ let s = \"你好\";\r\n42";
        let got = tokenize("main.rs", source)
            .into_iter()
            .map(|span| (&source[span.range], span.value))
            .collect::<Vec<_>>();
        assert_eq!(
            got,
            [
                ("/* 注释", Token::Comment),
                ("continues */", Token::Comment),
                ("let", Token::Keyword),
                ("=", Token::Keyword),
                ("\"你好\"", Token::String),
                ("42", Token::Literal),
            ]
        );
    }

    #[test]
    fn distinguishes_config_keys_from_strings_and_literals() {
        for (filename, source, key, string, literal) in [
            (
                "config.json",
                r#"{"host": "local", "port": 80}"#,
                "\"host\"",
                "\"local\"",
                "80",
            ),
            (
                "config.yaml",
                "host: local\nport: 80",
                "host",
                "local",
                "80",
            ),
            (
                "config.toml",
                "host = \"local\"\nport = 80",
                "host",
                "\"local\"",
                "80",
            ),
            (
                ".env.local",
                "HOST=\"local\"\nPORT=80",
                "HOST",
                "\"local\"",
                "80",
            ),
        ] {
            let got = tokenize(filename, source)
                .into_iter()
                .map(|span| (&source[span.range], span.value))
                .collect::<Vec<_>>();
            for (text, token) in [
                (key, Token::Key),
                (string, Token::String),
                (literal, Token::Literal),
            ] {
                assert!(
                    got.iter()
                        .any(|(piece, value)| piece.contains(text) && *value == token),
                    "{filename}: {got:?}"
                );
            }
        }
    }
}
