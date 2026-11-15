//! Keyboard input to the bytes a terminal program expects.

/// A key press in the terminal's platform-independent vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "dioxus-widget", derive(serde::Deserialize))]
pub struct KeyPress {
    pub key: String,
    #[cfg_attr(feature = "dioxus-widget", serde(default))]
    pub ctrl: bool,
    #[cfg_attr(feature = "dioxus-widget", serde(default))]
    pub alt: bool,
    #[cfg_attr(feature = "dioxus-widget", serde(default))]
    pub shift: bool,
}

impl KeyPress {
    #[must_use]
    pub fn new(key: &str) -> Self {
        Self { key: key.to_string(), ctrl: false, alt: false, shift: false }
    }

    /// The xterm modifier parameter: 1 plus shift (1), alt (2), ctrl (4).
    fn modifier_param(&self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }

    fn has_modifier(&self) -> bool {
        self.shift || self.alt || self.ctrl
    }
}

/// The bytes to send for `press`, or `None` for keys that produce no input
/// (a bare modifier, an unknown named key).
///
/// `app_cursor` is the program's "application cursor keys" mode (`ESC [ ? 1 h`):
/// the arrows, Home and End then start with `ESC O` instead of `ESC [`.
#[must_use]
pub fn encode_key(press: &KeyPress, app_cursor: bool) -> Option<Vec<u8>> {
    let simple = |text: &str| Some(text.as_bytes().to_vec());
    match press.key.as_str() {
        "Enter" => simple("\r"),
        "Backspace" => Some(vec![if press.ctrl { 0x08 } else { 0x7f }]),
        "Tab" => simple(if press.shift { "\x1b[Z" } else { "\t" }),
        "Escape" => simple("\x1b"),
        "ArrowUp" => Some(cursor_key('A', press, app_cursor)),
        "ArrowDown" => Some(cursor_key('B', press, app_cursor)),
        "ArrowRight" => Some(cursor_key('C', press, app_cursor)),
        "ArrowLeft" => Some(cursor_key('D', press, app_cursor)),
        "Home" => Some(cursor_key('H', press, app_cursor)),
        "End" => Some(cursor_key('F', press, app_cursor)),
        "Insert" => Some(tilde_key(2, press)),
        "Delete" => Some(tilde_key(3, press)),
        "PageUp" => Some(tilde_key(5, press)),
        "PageDown" => Some(tilde_key(6, press)),
        "F1" => Some(function_key('P', press)),
        "F2" => Some(function_key('Q', press)),
        "F3" => Some(function_key('R', press)),
        "F4" => Some(function_key('S', press)),
        "F5" => Some(tilde_key(15, press)),
        "F6" => Some(tilde_key(17, press)),
        "F7" => Some(tilde_key(18, press)),
        "F8" => Some(tilde_key(19, press)),
        "F9" => Some(tilde_key(20, press)),
        "F10" => Some(tilde_key(21, press)),
        "F11" => Some(tilde_key(23, press)),
        "F12" => Some(tilde_key(24, press)),
        key => {
            let mut chars = key.chars();
            let (Some(ch), None) = (chars.next(), chars.next()) else {
                return None;
            };
            Some(character(ch, press))
        }
    }
}

fn cursor_key(final_byte: char, press: &KeyPress, app_cursor: bool) -> Vec<u8> {
    if press.has_modifier() {
        format!("\x1b[1;{}{final_byte}", press.modifier_param()).into_bytes()
    } else if app_cursor {
        format!("\x1bO{final_byte}").into_bytes()
    } else {
        format!("\x1b[{final_byte}").into_bytes()
    }
}

fn tilde_key(code: u8, press: &KeyPress) -> Vec<u8> {
    if press.has_modifier() {
        format!("\x1b[{code};{}~", press.modifier_param()).into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

fn function_key(final_byte: char, press: &KeyPress) -> Vec<u8> {
    if press.has_modifier() {
        format!("\x1b[1;{}{final_byte}", press.modifier_param()).into_bytes()
    } else {
        format!("\x1bO{final_byte}").into_bytes()
    }
}

/// A printable character, with Ctrl turning it into a control code and Alt prefixing ESC.
fn character(ch: char, press: &KeyPress) -> Vec<u8> {
    let mut bytes = Vec::new();
    if press.alt {
        bytes.push(0x1b);
    }
    match (press.ctrl, control_code(ch)) {
        (true, Some(code)) => bytes.push(code),
        _ => {
            let mut buf = [0u8; 4];
            bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
    }
    bytes
}

/// The control code Ctrl+`ch` stands for: `A`..`Z` are 1..26, then `@ [ \ ] ^ _ ?`.
fn control_code(ch: char) -> Option<u8> {
    match ch {
        'a'..='z' => Some(ch as u8 - b'a' + 1),
        'A'..='Z' => Some(ch as u8 - b'A' + 1),
        '@' | ' ' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '7' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: &str, ctrl: bool, alt: bool, shift: bool) -> KeyPress {
        KeyPress { key: key.to_string(), ctrl, alt, shift }
    }

    fn bytes(key: &str) -> Vec<u8> {
        encode_key(&KeyPress::new(key), false).expect("key encodes")
    }

    #[test]
    fn plain_text_and_enter() {
        assert_eq!(bytes("a"), b"a");
        assert_eq!(bytes("Enter"), b"\r");
        assert_eq!(bytes("中"), "中".as_bytes());
        assert_eq!(bytes(" "), b" ");
    }

    #[test]
    fn ctrl_letters_become_control_codes() {
        assert_eq!(encode_key(&press("c", true, false, false), false), Some(vec![3]));
        assert_eq!(encode_key(&press("C", true, false, true), false), Some(vec![3]));
        assert_eq!(encode_key(&press("d", true, false, false), false), Some(vec![4]));
        assert_eq!(encode_key(&press("[", true, false, false), false), Some(vec![0x1b]));
        assert_eq!(encode_key(&press(" ", true, false, false), false), Some(vec![0]));
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(encode_key(&press("b", false, true, false), false), Some(b"\x1bb".to_vec()));
        assert_eq!(encode_key(&press("b", true, true, false), false), Some(vec![0x1b, 2]));
    }

    #[test]
    fn arrows_follow_the_cursor_key_mode() {
        assert_eq!(bytes("ArrowUp"), b"\x1b[A");
        assert_eq!(encode_key(&KeyPress::new("ArrowUp"), true), Some(b"\x1bOA".to_vec()));
        assert_eq!(encode_key(&KeyPress::new("Home"), true), Some(b"\x1bOH".to_vec()));
    }

    #[test]
    fn modified_navigation_keys_carry_the_modifier() {
        assert_eq!(encode_key(&press("ArrowLeft", true, false, false), false), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(encode_key(&press("ArrowRight", false, true, true), true), Some(b"\x1b[1;4C".to_vec()));
        assert_eq!(encode_key(&press("Delete", true, false, false), false), Some(b"\x1b[3;5~".to_vec()));
    }

    #[test]
    fn editing_and_function_keys() {
        assert_eq!(bytes("Delete"), b"\x1b[3~");
        assert_eq!(bytes("PageUp"), b"\x1b[5~");
        assert_eq!(bytes("F1"), b"\x1bOP");
        assert_eq!(bytes("F5"), b"\x1b[15~");
        assert_eq!(bytes("F12"), b"\x1b[24~");
        assert_eq!(bytes("Backspace"), vec![0x7f]);
        assert_eq!(encode_key(&press("Tab", false, false, true), false), Some(b"\x1b[Z".to_vec()));
    }

    #[test]
    fn keys_without_input_are_ignored() {
        assert_eq!(encode_key(&KeyPress::new("Shift"), false), None);
        assert_eq!(encode_key(&KeyPress::new("CapsLock"), false), None);
        assert_eq!(encode_key(&KeyPress::new("Unidentified"), false), None);
    }
}
