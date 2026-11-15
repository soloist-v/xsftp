# dioxus-terminal

Terminal emulator widget for [Dioxus](https://dioxuslabs.com/) desktop applications.

The widget owns no process and no connection. It draws a `TerminalLink` (a `vt100` screen plus a
channel for the user's input); whoever owns the transport (an SSH channel, a PTY, ...) holds the
matching `TerminalBackend`.

```rust
let (link, mut backend) = TerminalLink::pair(24, 80);

// Transport side: show what the remote end sends, forward what the user types.
backend.feed(b"hello\r\n");
while let Some(input) = backend.next_input().await {
    match input {
        Input::Data(bytes) => { /* write to the transport */ }
        Input::Resize { rows, cols } => { /* tell the transport */ }
    }
}

// UI side:
rsx! { Terminal { link, theme: Theme::dark() } }
```

The screen lives in the link, so the widget can be unmounted and mounted again (a tab moved to
another pane) without losing content. Dropping every clone of the link makes `next_input` return
`None`, which is the transport's cue to hang up.

## What it does

- Full `vt100` emulation: colors (16 / 256 / truecolor), attributes, alternate screen, wide characters.
- Fits itself to its box and reports the size (`Input::Resize`).
- Keyboard: arrows (application cursor mode), function keys, Ctrl/Alt combinations, IME text.
- Paste (Ctrl+Shift+V, Shift+Insert), bracketed paste when the program asks for it,
  copy on selection (Ctrl+Shift+C and Ctrl+Insert also copy), wheel scrollback and a native
  draggable scrollbar (5000 history lines). The view stays in place while reading history;
  the live screen follows output. Typing returns to the live screen.
- Text selection follows the selected buffer rows when scrolling. Off-screen selections
  remain copyable and regain their highlight on return; overwritten selections are cleared.
- Copy and paste from the context menu use the system clipboard, independent of WebView
  clipboard permissions. Ctrl+C copies selected text; with no selection it interrupts the shell.
- Hosts can provide `on_export` to add an "Export to file" menu item. It receives a plain-text
  snapshot of the current screen and retained history, ready for a native Save As dialog.
- Answers cursor position and device status queries.

## Tests

Run `cargo test -p dioxus-terminal` for the terminal and input tests. The native clipboard test
needs an isolated desktop clipboard so it does not replace the user's copied text:

```sh
env -u WAYLAND_DISPLAY xvfb-run -a cargo test -p dioxus-terminal copied_text_is_available_to_another_clipboard_client -- --ignored
```

In this workspace, `node crates/dioxus-terminal/tests/interaction.cjs` also checks mouse selection,
the host application's selection guard, menu actions and keyboard shortcuts in Chromium.
It requires Playwright and its Chromium browser; `CHROMIUM_PATH` can select an existing browser.

## Layout

```
src/
├── clipboard.rs # native desktop clipboard, kept alive for Linux clipboard ownership
├── lib.rs      # public API
├── session.rs  # TerminalLink / TerminalBackend, the screen and the channels
├── render.rs   # vt100 screen -> runs of equally styled text
├── keys.rs     # key press -> bytes
├── widget.rs   # the Dioxus component and its page script
├── term.rs     # Color and the 256-color palette
└── theme.rs    # color themes
```
