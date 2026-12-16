//! Interactive local and remote shells: the types that carry a terminal's bytes,
//! and the pure helpers that build what is typed into it.

#[cfg(any(unix, windows))]
mod local;

use std::time::{Duration, Instant};

use tokio::sync::mpsc;

/// What the user does in a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermInput {
    /// Bytes typed or pasted.
    Data(Vec<u8>),
    /// The visible area changed size.
    Resize { rows: u16, cols: u16 },
}

/// What the shell does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    /// Bytes to show.
    Data(Vec<u8>),
    /// The shell is gone; the text says why when it was not an ordinary exit.
    Closed(Option<String>),
}

/// An open shell. Dropping `input` closes it.
pub struct TermChannel {
    pub input: mpsc::UnboundedSender<TermInput>,
    pub events: mpsc::UnboundedReceiver<TermEvent>,
}

/// How to start a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermRequest {
    pub rows: u16,
    pub cols: u16,
    /// Directory the shell starts in; the login directory when `None`.
    pub work_dir: Option<String>,
    /// Typed into the shell once it has shown its prompt.
    pub startup: Option<String>,
}

/// Starts a local interactive shell attached to the platform's pseudo terminal.
pub async fn open_local(request: TermRequest) -> crate::Result<TermChannel> {
    #[cfg(any(unix, windows))]
    {
        local::open(request).await
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = request;
        Err(crate::Error::message("此平台暂不支持本地终端"))
    }
}

/// `text` as one word of a POSIX shell command line.
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The command that starts the user's login shell in `dir`. It is run with a
/// terminal attached, so the shell is interactive and shows no echoed `cd`.
pub fn shell_in_dir_command(dir: &str) -> String {
    let dir = match crate::paths::home_spec(dir) {
        crate::paths::HomeSpec::Login => "\"$HOME\"".into(),
        crate::paths::HomeSpec::UnderLogin(rest) => format!("\"$HOME\"/{}", shell_quote(&rest)),
        crate::paths::HomeSpec::Path(path) => shell_quote(&path),
    };
    format!("cd -- {dir}; exec \"$SHELL\" -l")
}

/// What "run" types for `file_name` in its own directory, and "run as administrator"
/// with `sudo` in front. The name is quoted, so it is always one word; the
/// leading `./` makes a bare name run from the current directory.
pub fn run_line(file_name: &str, administrator: bool) -> String {
    let command = format!("./{}", shell_quote(file_name));
    if administrator {
        format!("sudo {command}\n")
    } else {
        format!("{command}\n")
    }
}

/// Runs a file in the local terminal's shell, with its name kept literal.
pub fn local_run_line(file_name: &str) -> String {
    #[cfg(windows)]
    {
        format!("& '.\\{}'\n", file_name.replace('\'', "''"))
    }
    #[cfg(not(windows))]
    {
        run_line(file_name, false)
    }
}

/// The shell is given this long without output (its prompt has settled) before the startup text is typed.
const PROMPT_QUIET: Duration = Duration::from_millis(250);
/// ... and the text is typed after this long at the latest, prompt or not.
const PROMPT_WAIT_MAX: Duration = Duration::from_secs(3);

/// Decides when the startup text is typed: typing it while the shell is still
/// starting would have it echoed twice, so it waits for the first output to go quiet.
#[derive(Debug)]
pub struct StartupGate {
    pending: Option<String>,
    due: Instant,
    limit: Instant,
}

impl StartupGate {
    pub fn new(startup: Option<String>, now: Instant) -> Self {
        let limit = now + PROMPT_WAIT_MAX;
        Self { pending: startup, due: limit, limit }
    }

    /// The shell printed something at `now`.
    pub fn output_seen(&mut self, now: Instant) {
        self.due = (now + PROMPT_QUIET).min(self.limit);
    }

    /// When the text is due, while it has not been taken.
    pub fn due(&self) -> Option<Instant> {
        self.pending.as_ref().map(|_| self.due)
    }

    /// The text to type, once; terminals take a carriage return for Enter.
    pub fn take(&mut self) -> Option<String> {
        self.pending.take().map(|text| text.replace("\r\n", "\r").replace('\n', "\r"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_keeps_one_word_whatever_the_name() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("$(rm -rf ~)"), "'$(rm -rf ~)'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn the_shell_starts_in_the_given_directory() {
        assert_eq!(shell_in_dir_command("/srv/my app"), "cd -- '/srv/my app'; exec \"$SHELL\" -l");
    }

    #[test]
    fn login_paths_are_resolved_by_the_new_shell_without_expanding_path_text() {
        for home in ["", "~", "~/", "～"] {
            assert_eq!(shell_in_dir_command(home), "cd -- \"$HOME\"; exec \"$SHELL\" -l");
        }
        assert_eq!(shell_in_dir_command("~/my app"), "cd -- \"$HOME\"/'my app'; exec \"$SHELL\" -l");
        assert_eq!(shell_in_dir_command("~/$(touch bad)/it's"),
            "cd -- \"$HOME\"/'$(touch bad)/it'\\''s'; exec \"$SHELL\" -l");
    }

    #[test]
    fn run_types_the_file_from_its_own_directory() {
        assert_eq!(run_line("deploy.sh", false), "./'deploy.sh'\n");
        assert_eq!(run_line("deploy.sh", true), "sudo ./'deploy.sh'\n");
        assert_eq!(run_line("a b;c", false), "./'a b;c'\n");
    }

    #[test]
    fn startup_waits_for_the_prompt_to_settle() {
        let start = Instant::now();
        let mut gate = StartupGate::new(Some("ls\n".into()), start);
        assert_eq!(gate.due(), Some(start + PROMPT_WAIT_MAX));
        gate.output_seen(start + Duration::from_millis(100));
        assert_eq!(gate.due(), Some(start + Duration::from_millis(350)));
        gate.output_seen(start + Duration::from_millis(2900));
        assert_eq!(gate.due(), Some(start + PROMPT_WAIT_MAX), "never later than the limit");
        assert_eq!(gate.take().as_deref(), Some("ls\r"));
        assert_eq!(gate.due(), None);
        assert_eq!(gate.take(), None);
    }

    #[test]
    fn nothing_is_typed_without_startup_text() {
        let gate = StartupGate::new(None, Instant::now());
        assert_eq!(gate.due(), None);
    }
}
