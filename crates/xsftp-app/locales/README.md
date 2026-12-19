# Interface translations

The six JSON catalogs are embedded in the binary. Keys are English source
messages; values are their translations. `en.json` defines the complete set.
Legacy Dioxus message IDs in `src/i18n.rs` resolve to the same source messages.

Use `tr("Message")` for text and `tf("Items: {count}", &[("count", value)])`
for named parameters. Keep every parameter name in every translation. Parameter
values are substituted once, preserving literal filenames and paths containing
braces. User content and terminal output are never passed through the catalogs.

Keep catalogs complete when adding a message. The `i18n` tests check key parity,
placeholder parity, frontend references, language resolution, and literal user
data. Add a language to `Language::ALL`, its code/name, and the catalog list in
`src/i18n.rs` when introducing another locale.

Saving the language updates open windows immediately. In native views use
`live("Message")` for persistent text, `live_title("Message")` for titles, and
`localized(move || ...)` for formatted messages. Keep these bindings on labels
so language changes preserve open editors and terminal sessions.
