# dioxus-terminal

Terminal widget for Dioxus desktop. See README.md for the design: `TerminalLink` (widget side) and
`TerminalBackend` (transport side) share one `vt100` screen; the widget only draws it.

- `cargo test -p dioxus-terminal` runs the unit tests (key encoding, rendering runs, link/backend channels).
- No panics on bad input: sizes are clamped, a poisoned lock is recovered, a closed transport drops input.
