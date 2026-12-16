use std::ops::Range;

use zgui::geom::{CssPx, DevicePx, Point};
use zgui::prelude::*;
use zgui::vocab::PointerButton;

use super::{EDITOR_LINE_HEIGHT, EDITOR_PADDING};

#[component]
pub(super) fn LineNumbers(
    field: NodeRef,
    lines: Signal<usize, LocalStorage>,
    current: Signal<usize, LocalStorage>,
    position: Signal<ScrollPosition, LocalStorage>,
) -> impl IntoView {
    let visible = Memo::new(move |_| {
        let scroll = position.get();
        let scale = field.scale().max(0.01);
        visible_lines(
            lines.get(),
            scroll.offset.y.0 / scale,
            scroll.scrollport.height.0 / scale,
        )
    });
    view! {
        box(class = "editor-gutter", a11y:hidden = true,
            style:line-height = format!("{EDITOR_LINE_HEIGHT}px"),
            style:width = move || Some(format!("calc({}ch + 20px)", digits(lines.get()))),
            on:pointer_down = move |event| {
                if event.button == Some(PointerButton::Primary) {
                    field.focus();
                    event.prevent_default();
                }
            },
            on:wheel = move |event| {
                let delta = event.delta.to_pixels(CssPx(EDITOR_LINE_HEIGHT));
                let scale = field.scale();
                field.scroll_to(ScrollTarget::By(Point::new(
                    DevicePx(delta.width.0 * scale), DevicePx(delta.height.0 * scale)
                )), ScrollBehavior::Instant);
                event.prevent_default();
            }
        ) {
            box(class = "editor-gutter-viewport",
                // Leave the horizontal scrollbar's corner empty, like the editor itself.
                style:height = move || Some(format!("{}px", position.get().scrollport.height.0 / field.scale().max(0.01) + 2.0 * EDITOR_PADDING))
            ) {
                for index in move || visible.get().collect::<Vec<_>>(), key = |index: &usize| *index {
                    text(class = "editor-line-number", class:current = move || current.get() == index + 1,
                        attr:data-line-number = (index + 1).to_string(),
                        style:height = format!("{EDITOR_LINE_HEIGHT}px"),
                        style:top = move || Some(format!("{}px", EDITOR_PADDING + index as f32 * EDITOR_LINE_HEIGHT - position.get().offset.y.0 / field.scale().max(0.01)))
                    ) { {(index + 1).to_string()} }
                }
            }
        }
    }
}

pub(super) fn line_count(source: &str) -> usize {
    source.bytes().filter(|byte| *byte == b'\n').count() + 1
}

fn digits(lines: usize) -> u32 {
    (lines.max(1).ilog10() + 1).max(2)
}

// Work in document coordinates without compressing large files' scroll extents.
// One extra row at either end also covers padding and partially visible lines.
fn visible_lines(total: usize, offset: f32, height: f32) -> Range<usize> {
    let first = ((offset - EDITOR_PADDING).max(0.0) / EDITOR_LINE_HEIGHT).floor() as usize;
    let last = ((offset + height + EDITOR_PADDING) / EDITOR_LINE_HEIGHT).ceil() as usize;
    let start = first.saturating_sub(1).min(total);
    let end = last.saturating_add(1).min(total).max(start);
    start..end
}

#[cfg(test)]
mod tests {
    use super::{digits, line_count, visible_lines};

    #[test]
    fn logical_lines_include_empty_files_and_trailing_newlines() {
        for (text, count) in [
            ("", 1),
            ("hello", 1),
            ("hello\n", 2),
            ("a\r\nb\r\n", 3),
            ("你好\n한국어\nfrançais", 3),
            ("\n\n", 3),
        ] {
            assert_eq!(line_count(text), count);
        }
        assert_eq!(digits(1), 2);
        assert_eq!(digits(999), 3);
        assert_eq!(digits(1000), 4);
    }

    #[test]
    fn gutter_only_builds_rows_near_the_viewport_even_in_a_million_line_file() {
        let initial = visible_lines(1_000_000, 0.0, 600.0);
        assert!(initial.contains(&0));
        assert!(initial.len() <= 34);
        let distant = visible_lines(1_000_000, 10_000_007.0, 600.0);
        assert!(distant.contains(&500_000));
        assert!(distant.len() <= 34);
        let end = visible_lines(1000, 19_400.0, 600.0);
        assert_eq!(end.end, 1000);
        assert!(end.contains(&999));
        assert_eq!(visible_lines(1, 0.0, 600.0), 0..1);
    }
}
