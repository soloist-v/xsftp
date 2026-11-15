//! # dioxus-terminal
//!
//! A terminal emulator widget for Dioxus desktop applications.
//!
//! The widget does not own a process or a connection. It renders a [`TerminalLink`]:
//! a screen kept by a `vt100` emulator, plus a channel carrying what the user types.
//! Whoever owns the transport (an SSH channel, a PTY, a serial port) holds the matching
//! [`TerminalBackend`], feeds the bytes it receives into the screen and reads the user's
//! input back from it:
//!
//! ```ignore
//! let (link, mut backend) = TerminalLink::pair(24, 80);
//! tokio::spawn(async move {
//!     while let Some(input) = backend.next_input().await {
//!         match input {
//!             Input::Data(bytes) => { /* write to the transport */ }
//!             Input::Resize { rows, cols } => { /* tell the transport */ }
//!         }
//!     }
//! });
//! // elsewhere: backend.feed(b"hello\r\n");
//! rsx! { Terminal { link } }
//! ```
//!
//! Because the screen lives in the link rather than in the component, the widget can be
//! unmounted and mounted again (a tab moved to another pane, say) without losing anything.

#[cfg(feature = "dioxus-widget")]
mod clipboard;
mod find;
mod keys;
mod render;
mod session;
mod term;
mod theme;
#[cfg(feature = "dioxus-widget")]
mod widget;

pub use keys::{KeyPress, encode_key};
pub use render::{Attrs, Found, Run, Snapshot, TermColor};
pub use session::{FindSummary, Input, ScrollState, TerminalBackend, TerminalLink};
pub use term::{Color, indexed_color};
pub use theme::Theme;
#[cfg(feature = "dioxus-widget")]
pub use widget::{DEFAULT_FONT_FAMILY, Labels, Terminal, TerminalProps};
