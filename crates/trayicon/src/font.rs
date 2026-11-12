//! Embedded bitmap fonts.
//!
//! The tray icon cannot rely on a font stack, so the fonts are plain `const`
//! tables of row bitmasks. Bit 4 (or bit 2 for the small fonts) is the leftmost
//! pixel; the remaining bits are ignored.

/// Width of one number glyph in pixels.
pub const NUMBER_WIDTH: u32 = 5;
/// Height of one number glyph in pixels.
pub const NUMBER_HEIGHT: u32 = 7;
/// Width of one narrow number glyph in pixels.
pub const SMALL_NUMBER_WIDTH: u32 = 3;
/// Height of one narrow number glyph in pixels.
pub const SMALL_NUMBER_HEIGHT: u32 = 5;
/// Width of one label glyph in pixels.
pub const LABEL_WIDTH: u32 = 3;
/// Height of one label glyph in pixels.
pub const LABEL_HEIGHT: u32 = 5;

/// 5x7 glyphs for the number: digits, percent and minus.
pub const NUMBER_GLYPHS: &[(char, [u8; 7])] = &[
    (
        '0',
        [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
    ),
    (
        '1',
        [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
    ),
    (
        '2',
        [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
    ),
    (
        '3',
        [
            0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
        ],
    ),
    (
        '4',
        [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
    ),
    (
        '5',
        [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
    ),
    (
        '6',
        [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
    ),
    (
        '7',
        [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
    ),
    (
        '8',
        [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
    ),
    (
        '9',
        [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
    ),
    (
        '%',
        [
            0b11001, 0b11010, 0b00100, 0b00100, 0b01000, 0b01011, 0b10011,
        ],
    ),
    (
        '-',
        [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
    ),
];

/// 3x5 glyphs for the narrow number font used when three digits must fit:
/// digits and minus.
pub const SMALL_NUMBER_GLYPHS: &[(char, [u8; 5])] = &[
    ('0', [0b111, 0b101, 0b101, 0b101, 0b111]),
    ('1', [0b010, 0b110, 0b010, 0b010, 0b111]),
    ('2', [0b111, 0b001, 0b111, 0b100, 0b111]),
    ('3', [0b111, 0b001, 0b011, 0b001, 0b111]),
    ('4', [0b101, 0b101, 0b111, 0b001, 0b001]),
    ('5', [0b111, 0b100, 0b111, 0b001, 0b111]),
    ('6', [0b111, 0b100, 0b111, 0b101, 0b111]),
    ('7', [0b111, 0b001, 0b001, 0b001, 0b001]),
    ('8', [0b111, 0b101, 0b111, 0b101, 0b111]),
    ('9', [0b111, 0b101, 0b111, 0b001, 0b111]),
    ('-', [0b000, 0b000, 0b111, 0b000, 0b000]),
];

/// 3x5 glyphs for the label: `A-Z`, `0-9`, `.`, `-`, `_`, space and `?`.
pub const LABEL_GLYPHS: &[(char, [u8; 5])] = &[
    ('A', [0b010, 0b101, 0b111, 0b101, 0b101]),
    ('B', [0b110, 0b101, 0b110, 0b101, 0b110]),
    ('C', [0b011, 0b100, 0b100, 0b100, 0b011]),
    ('D', [0b110, 0b101, 0b101, 0b101, 0b110]),
    ('E', [0b111, 0b100, 0b110, 0b100, 0b111]),
    ('F', [0b111, 0b100, 0b110, 0b100, 0b100]),
    ('G', [0b011, 0b100, 0b101, 0b101, 0b011]),
    ('H', [0b101, 0b101, 0b111, 0b101, 0b101]),
    ('I', [0b111, 0b010, 0b010, 0b010, 0b111]),
    ('J', [0b001, 0b001, 0b001, 0b101, 0b010]),
    ('K', [0b101, 0b101, 0b110, 0b101, 0b101]),
    ('L', [0b100, 0b100, 0b100, 0b100, 0b111]),
    ('M', [0b101, 0b111, 0b111, 0b101, 0b101]),
    ('N', [0b101, 0b111, 0b101, 0b101, 0b101]),
    ('O', [0b010, 0b101, 0b101, 0b101, 0b010]),
    ('P', [0b110, 0b101, 0b110, 0b100, 0b100]),
    ('Q', [0b010, 0b101, 0b101, 0b110, 0b011]),
    ('R', [0b110, 0b101, 0b110, 0b101, 0b101]),
    ('S', [0b011, 0b100, 0b010, 0b001, 0b110]),
    ('T', [0b111, 0b010, 0b010, 0b010, 0b010]),
    ('U', [0b101, 0b101, 0b101, 0b101, 0b111]),
    ('V', [0b101, 0b101, 0b101, 0b101, 0b010]),
    ('W', [0b101, 0b101, 0b111, 0b111, 0b101]),
    ('X', [0b101, 0b101, 0b010, 0b101, 0b101]),
    ('Y', [0b101, 0b101, 0b010, 0b010, 0b010]),
    ('Z', [0b111, 0b001, 0b010, 0b100, 0b111]),
    ('0', [0b111, 0b101, 0b101, 0b101, 0b111]),
    ('1', [0b010, 0b110, 0b010, 0b010, 0b111]),
    ('2', [0b111, 0b001, 0b111, 0b100, 0b111]),
    ('3', [0b111, 0b001, 0b011, 0b001, 0b111]),
    ('4', [0b101, 0b101, 0b111, 0b001, 0b001]),
    ('5', [0b111, 0b100, 0b111, 0b001, 0b111]),
    ('6', [0b111, 0b100, 0b111, 0b101, 0b111]),
    ('7', [0b111, 0b001, 0b001, 0b001, 0b001]),
    ('8', [0b111, 0b101, 0b111, 0b101, 0b111]),
    ('9', [0b111, 0b101, 0b111, 0b001, 0b111]),
    ('.', [0b000, 0b000, 0b000, 0b000, 0b010]),
    ('-', [0b000, 0b000, 0b111, 0b000, 0b000]),
    ('_', [0b000, 0b000, 0b000, 0b000, 0b111]),
    (' ', [0b000, 0b000, 0b000, 0b000, 0b000]),
    ('?', [0b111, 0b001, 0b011, 0b000, 0b010]),
];

/// Looks up a glyph in the 5x7 number font.
pub fn number_glyph(c: char) -> Option<&'static [u8; 7]> {
    NUMBER_GLYPHS
        .iter()
        .find(|(glyph_char, _)| *glyph_char == c)
        .map(|(_, glyph)| glyph)
}

/// Looks up a glyph in the 3x5 label font.
pub fn label_glyph(c: char) -> Option<&'static [u8; 5]> {
    LABEL_GLYPHS
        .iter()
        .find(|(glyph_char, _)| *glyph_char == c)
        .map(|(_, glyph)| glyph)
}

/// Looks up a glyph in the narrow 3x5 number font.
pub fn small_number_glyph(c: char) -> Option<&'static [u8; 5]> {
    SMALL_NUMBER_GLYPHS
        .iter()
        .find(|(glyph_char, _)| *glyph_char == c)
        .map(|(_, glyph)| glyph)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_font_covers_digits_percent_and_minus() {
        for c in "0123456789%-".chars() {
            assert!(number_glyph(c).is_some(), "missing number glyph for {c:?}");
        }
    }

    #[test]
    fn small_number_font_covers_digits_and_minus() {
        for c in "0123456789-".chars() {
            assert!(
                small_number_glyph(c).is_some(),
                "missing small number glyph for {c:?}"
            );
        }
    }

    #[test]
    fn label_font_covers_required_characters() {
        for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-_ ?".chars() {
            assert!(label_glyph(c).is_some(), "missing label glyph for {c:?}");
        }
    }
}
