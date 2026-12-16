use zgui::geom::{Css, CssPx, Device, DevicePx, Point, Rect};
use zgui::prelude::*;

use super::EDITOR_PADDING;

pub(super) struct Hit {
    vertical: bool,
    at: f32,
    length: f32,
    page: f32,
    limit: f32,
    offset: f32,
}

impl Hit {
    // Preventing the press also cancels zgui's track-page default. Reproduce it
    // here; subsequent thumb movement and pointer capture stay with zgui.
    pub(super) fn page_delta(self) -> Option<Point<DevicePx, Device>> {
        if self.length <= 0.0 || self.limit <= 0.0 {
            return None;
        }
        // Match zgui-layout::scroll_region::bar::travel, including its 20-device-
        // pixel minimum thumb. Padding belongs to the track, not the page size.
        let thumb = (self.length * self.length / (self.length + self.limit))
            .clamp(20.0_f32.min(self.length), self.length);
        let near = (self.length - thumb) * (self.offset / self.limit).clamp(0.0, 1.0);
        let by = if self.at < near {
            -self.page
        } else if self.at >= near + thumb {
            self.page
        } else {
            return None;
        };
        Some(if self.vertical {
            Point::new(DevicePx(0.0), DevicePx(by))
        } else {
            Point::new(DevicePx(by), DevicePx(0.0))
        })
    }
}

pub(super) fn hit(field: NodeRef, scroll: ScrollPosition, point: Point<CssPx, Css>) -> Option<Hit> {
    hit_test(field.window_bounds()?, scroll, field.scale(), point)
}

fn hit_test(
    bounds: Rect<DevicePx, Device>,
    scroll: ScrollPosition,
    scale: f32,
    point: Point<CssPx, Css>,
) -> Option<Hit> {
    let point = Point::new(DevicePx(point.x.0 * scale), DevicePx(point.y.0 * scale));
    if !bounds.contains(point)
        || scroll.scrollport.width.0 <= 0.0
        || scroll.scrollport.height.0 <= 0.0
    {
        return None;
    }
    // This editor has zero border and equal padding on every side. Its bars
    // sit outside that padding; the visible content extent excludes both.
    let right = scroll.scrollport.width.0 + 2.0 * EDITOR_PADDING * scale;
    let bottom = scroll.scrollport.height.0 + 2.0 * EDITOR_PADDING * scale;
    let x = point.x.0 - bounds.left().0;
    let y = point.y.0 - bounds.top().0;
    let (vertical, at, length, page, reach, offset) =
        if bounds.size.width.0 - right > 0.5 && x >= right {
            (
                true,
                y,
                bottom,
                scroll.scrollport.height.0,
                scroll.content_size.height.0,
                scroll.offset.y.0,
            )
        } else if bounds.size.height.0 - bottom > 0.5 && y >= bottom {
            (
                false,
                x,
                right,
                scroll.scrollport.width.0,
                scroll.content_size.width.0,
                scroll.offset.x.0,
            )
        } else {
            return None;
        };
    Some(Hit {
        vertical,
        at,
        length,
        page,
        limit: (reach - page).max(0.0),
        offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zgui::geom::Size;

    fn position() -> ScrollPosition {
        ScrollPosition {
            offset: Point::new(DevicePx(0.0), DevicePx(0.0)),
            content_size: Size::new(DevicePx(2400.0), DevicePx(20_020.0)),
            scrollport: Size::new(DevicePx(1195.0), DevicePx(613.0)),
        }
    }

    fn hit_at(scroll: ScrollPosition, x: f32, y: f32) -> Option<Hit> {
        hit_test(
            Rect::new(
                Point::new(DevicePx(51.0), DevicePx(45.0)),
                Size::new(DevicePx(1229.0), DevicePx(647.0)),
            ),
            scroll,
            1.0,
            Point::new(CssPx(x), CssPx(y)),
        )
    }

    #[test]
    fn body_padding_and_line_numbers_do_not_count_as_scrollbars() {
        for (x, y) in [
            (37.0, 70.0),
            (65.0, 70.0),
            (1268.0, 80.0),
            (70.0, 680.0),
            (1281.0, 80.0),
        ] {
            assert!(hit_at(position(), x, y).is_none(), "{x}, {y}");
        }
        assert!(hit_at(position(), 1275.0, 60.0).is_some());
        assert!(hit_at(position(), 60.0, 687.0).is_some());
        let mut short = position();
        short.scrollport = Size::new(DevicePx(1205.0), DevicePx(623.0));
        assert!(hit_at(short, 1277.0, 60.0).is_none());
        assert!(hit_at(short, 60.0, 689.0).is_none());
    }

    #[test]
    fn thumbs_do_not_page_and_tracks_page_in_their_own_axis() {
        assert!(hit_at(position(), 1275.0, 55.0)
            .unwrap()
            .page_delta()
            .is_none());
        assert_eq!(
            hit_at(position(), 1275.0, 300.0).unwrap().page_delta(),
            Some(Point::new(DevicePx(0.0), DevicePx(613.0)))
        );
        assert!(hit_at(position(), 100.0, 687.0)
            .unwrap()
            .page_delta()
            .is_none());
        assert_eq!(
            hit_at(position(), 1200.0, 687.0).unwrap().page_delta(),
            Some(Point::new(DevicePx(1195.0), DevicePx(0.0)))
        );
        let mut scrolled = position();
        scrolled.offset = Point::new(DevicePx(1205.0), DevicePx(19_407.0));
        assert_eq!(
            hit_at(scrolled, 1275.0, 55.0).unwrap().page_delta(),
            Some(Point::new(DevicePx(0.0), DevicePx(-613.0)))
        );
        assert_eq!(
            hit_at(scrolled, 60.0, 687.0).unwrap().page_delta(),
            Some(Point::new(DevicePx(-1195.0), DevicePx(0.0)))
        );
        assert!(hit_at(scrolled, 1275.0, 677.0)
            .unwrap()
            .page_delta()
            .is_none());
    }

    #[test]
    fn hit_testing_uses_window_coordinates_and_display_scale() {
        let scroll = position();
        let scaled = ScrollPosition {
            offset: scroll.offset,
            content_size: Size::new(
                DevicePx(scroll.content_size.width.0 * 2.0),
                DevicePx(scroll.content_size.height.0 * 2.0),
            ),
            scrollport: Size::new(
                DevicePx(scroll.scrollport.width.0 * 2.0),
                DevicePx(scroll.scrollport.height.0 * 2.0),
            ),
        };
        let bounds = Rect::new(
            Point::new(DevicePx(102.0), DevicePx(90.0)),
            Size::new(DevicePx(2458.0), DevicePx(1294.0)),
        );
        let hit = |x, y| hit_test(bounds, scaled, 2.0, Point::new(CssPx(x), CssPx(y)));
        assert!(hit(1268.0, 80.0).is_none());
        assert_eq!(
            hit(1275.0, 300.0).unwrap().page_delta(),
            Some(Point::new(DevicePx(0.0), DevicePx(1226.0)))
        );
    }
}
