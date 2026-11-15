//! Desktop clipboard access, independent of WebView permissions and user gestures.

#[derive(Default)]
pub(crate) struct Clipboard {
    // Keep the clipboard owner alive: on Linux, dropping it can discard copied text.
    inner: Option<arboard::Clipboard>,
}

impl Clipboard {
    pub(crate) fn read(&mut self) -> Result<String, arboard::Error> {
        self.with(|clipboard| clipboard.get_text())
    }

    pub(crate) fn write(&mut self, text: &str) -> Result<(), arboard::Error> {
        self.with(|clipboard| clipboard.set_text(text))
    }

    fn with<T>(
        &mut self,
        operation: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
    ) -> Result<T, arboard::Error> {
        match self.inner.as_mut() {
            Some(clipboard) => operation(clipboard),
            None => {
                let mut clipboard = arboard::Clipboard::new()?;
                let result = operation(&mut clipboard);
                self.inner = Some(clipboard);
                result
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated desktop clipboard (run under Xvfb)"]
    fn copied_text_is_available_to_another_clipboard_client() {
        let mut clipboard = Clipboard::default();
        let text = "终端 clipboard\nsecond line\twith spaces  ";
        clipboard.write(text).expect("copy");
        let mut other = arboard::Clipboard::new().expect("another clipboard client");
        assert_eq!(other.get_text().expect("read from another client"), text);
        other.set_text("paste from another app").expect("external copy");
        assert_eq!(clipboard.read().expect("paste"), "paste from another app");
    }
}
