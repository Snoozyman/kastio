// SPDX-License-Identifier: GPL-3.0-or-later

//! The status badge as a small RGBA image: a traffic-light dot and a few
//! lines of 8x8 bitmap text on a translucent dark panel.

use font8x8::{BASIC_FONTS, UnicodeFonts};

use crate::health::{Health, Level};

/// Pixels per font pixel.
const SCALE: usize = 2;
const GLYPH: usize = 8 * SCALE;
const LINE: usize = GLYPH + 6;
const PAD: usize = 10;
const DOT: usize = 14;

/// A straight-alpha RGBA image, rows `width * 4` bytes apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

const PANEL: [u8; 4] = [16, 20, 24, 200];
const TEXT: [u8; 4] = [232, 234, 237, 255];

#[must_use]
pub fn colour(level: Level) -> [u8; 4] {
    match level {
        Level::Good => [52, 199, 89, 255],
        Level::Fair => [255, 204, 0, 255],
        Level::Poor => [255, 59, 48, 255],
    }
}

/// Draws the badge for `health`.
#[must_use]
pub fn draw(health: &Health) -> Image {
    let lines = health.lines();
    let columns = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let text_x = PAD + DOT + 8;
    let width = text_x + columns * GLYPH + PAD;
    let height = PAD * 2 + lines.len() * LINE - 6;
    let mut image = Canvas {
        width,
        rgba: [PANEL].repeat(width * height).concat(),
    };
    image.disc(
        PAD + DOT / 2,
        PAD + GLYPH / 2,
        DOT / 2,
        colour(health.level()),
    );
    for (row, line) in lines.iter().enumerate() {
        for (col, ch) in line.chars().enumerate() {
            image.glyph(text_x + col * GLYPH, PAD + row * LINE, ch);
        }
    }
    Image {
        width: u32::try_from(width).unwrap_or(0),
        height: u32::try_from(height).unwrap_or(0),
        rgba: image.rgba,
    }
}

struct Canvas {
    width: usize,
    rgba: Vec<u8>,
}

impl Canvas {
    fn set(&mut self, x: usize, y: usize, colour: [u8; 4]) {
        let i = (y * self.width + x) * 4;
        if let Some(px) = self.rgba.get_mut(i..i + 4) {
            px.copy_from_slice(&colour);
        }
    }

    fn disc(&mut self, cx: usize, cy: usize, r: usize, colour: [u8; 4]) {
        for y in cy.saturating_sub(r)..=cy + r {
            for x in cx.saturating_sub(r)..=cx + r {
                let (dx, dy) = (x.abs_diff(cx), y.abs_diff(cy));
                if dx * dx + dy * dy <= r * r {
                    self.set(x, y, colour);
                }
            }
        }
    }

    fn glyph(&mut self, x0: usize, y0: usize, ch: char) {
        let Some(rows) = BASIC_FONTS.get(ch) else {
            return;
        };
        for (gy, bits) in rows.iter().enumerate() {
            for gx in 0..8 {
                // Bit 0 is the leftmost pixel.
                if bits >> gx & 1 == 1 {
                    for sy in 0..SCALE {
                        for sx in 0..SCALE {
                            self.set(x0 + gx * SCALE + sx, y0 + gy * SCALE + sy, TEXT);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(image: &Image, x: usize, y: usize) -> [u8; 4] {
        let i = (y * image.width as usize + x) * 4;
        [
            image.rgba[i],
            image.rgba[i + 1],
            image.rgba[i + 2],
            image.rgba[i + 3],
        ]
    }

    #[test]
    fn draw_should_size_buffer_to_image() {
        let image = draw(&Health::default());
        assert_eq!(
            image.rgba.len(),
            image.width as usize * image.height as usize * 4
        );
    }

    #[test]
    fn draw_should_colour_dot_by_level() {
        let image = draw(&Health::default());
        assert_eq!(
            pixel(&image, PAD + DOT / 2, PAD + GLYPH / 2),
            colour(Health::default().level())
        );
    }

    #[test]
    fn draw_should_leave_panel_behind_text() {
        assert_eq!(pixel(&draw(&Health::default()), 1, 1), PANEL);
    }
}
