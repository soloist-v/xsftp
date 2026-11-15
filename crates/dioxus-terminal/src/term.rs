//! Colors and the 256-color palette.

/// RGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    /// Create a color from RGB values.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Convert to a CSS `rgb()` string.
    #[must_use]
    pub fn to_css(self) -> String {
        format!("rgb({}, {}, {})", self.r, self.g, self.b)
    }

    /// Convert to a `#rrggbb` string.
    #[must_use]
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// The sixteen ANSI colors (the xterm / VS Code defaults).
const ANSI: [Color; 16] = [
    Color::new(0, 0, 0),
    Color::new(205, 49, 49),
    Color::new(13, 188, 121),
    Color::new(229, 229, 16),
    Color::new(36, 114, 200),
    Color::new(188, 63, 188),
    Color::new(17, 168, 205),
    Color::new(229, 229, 229),
    Color::new(102, 102, 102),
    Color::new(241, 76, 76),
    Color::new(35, 209, 139),
    Color::new(245, 245, 67),
    Color::new(59, 142, 234),
    Color::new(214, 112, 214),
    Color::new(41, 184, 219),
    Color::new(255, 255, 255),
];

/// The color for index `n` of the 256-color palette.
#[must_use]
pub fn indexed_color(n: u8) -> Color {
    match n {
        0..=15 => ANSI[usize::from(n)],
        16..=231 => {
            let n = n - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color::new(level(n / 36), level((n / 6) % 6), level(n % 6))
        }
        232..=255 => {
            let gray = 8 + (n - 232) * 10;
            Color::new(gray, gray, gray)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_and_hex_forms() {
        let color = Color::new(1, 2, 255);
        assert_eq!(color.to_css(), "rgb(1, 2, 255)");
        assert_eq!(color.to_hex(), "#0102ff");
    }

    #[test]
    fn the_palette_has_the_standard_corners() {
        assert_eq!(indexed_color(1), Color::new(205, 49, 49));
        assert_eq!(indexed_color(16), Color::new(0, 0, 0));
        assert_eq!(indexed_color(231), Color::new(255, 255, 255));
        assert_eq!(indexed_color(196), Color::new(255, 0, 0));
        assert_eq!(indexed_color(232), Color::new(8, 8, 8));
        assert_eq!(indexed_color(255), Color::new(238, 238, 238));
    }
}
