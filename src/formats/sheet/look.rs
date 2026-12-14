//! TULA FORK: how a SpreadsheetML cell looks - its solid fill and its font's
//! weight, slant, lines and colour - from `xl/styles.xml` (`fonts`, `fills`,
//! `cellXfs`) and the workbook theme. A report coloured in Excel (yellow
//! bands, a navy header, a red total) keeps those colours in the document.
//!
//! Colours come in three spellings: ARGB (`rgb="FFFFFF00"`), a theme slot
//! with an optional tint (`theme="4" tint="0.8"`), and the legacy 64-entry
//! palette (`indexed="13"`), which a file can override with its own
//! `colors/indexedColors`. `auto` and the system colours mean "the default"
//! and resolve to nothing.

use crate::package::xml::{Element, ns};

/// One cell format's look. Default is Excel's plain cell: no fill, regular
/// black text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CellLook {
    pub(super) fill: Option<[u8; 3]>,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) underline: bool,
    pub(super) strike: bool,
    pub(super) color: Option<[u8; 3]>,
}

impl CellLook {
    pub(super) fn is_plain(&self) -> bool {
        *self == CellLook::default()
    }

    /// Whether the text itself is styled (anything but the fill).
    pub(super) fn styles_text(&self) -> bool {
        CellLook { fill: None, ..*self } != CellLook::default()
    }
}

/// Theme colour slots in SpreadsheetML's index order: `theme="0"` is lt1 and
/// `theme="1"` dk1 (the reverse of the clrScheme's own order).
const THEME_SLOTS: [&str; 12] = [
    "lt1", "dk1", "lt2", "dk2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6",
    "hlink", "folHlink",
];

/// The Office theme, for a workbook that ships no theme part.
const OFFICE_THEME: [[u8; 3]; 12] = [
    [0xFF, 0xFF, 0xFF],
    [0x00, 0x00, 0x00],
    [0xE7, 0xE6, 0xE6],
    [0x44, 0x54, 0x6A],
    [0x44, 0x72, 0xC4],
    [0xED, 0x7D, 0x31],
    [0xA5, 0xA5, 0xA5],
    [0xFF, 0xC0, 0x00],
    [0x5B, 0x9B, 0xD5],
    [0x70, 0xAD, 0x47],
    [0x05, 0x63, 0xC1],
    [0x95, 0x4F, 0x72],
];

/// Excel's default indexed palette, entries 0-63 (0-7 repeat 8-15).
const PALETTE: [u32; 64] = [
    0x000000, 0xFFFFFF, 0xFF0000, 0x00FF00, 0x0000FF, 0xFFFF00, 0xFF00FF, 0x00FFFF, //
    0x000000, 0xFFFFFF, 0xFF0000, 0x00FF00, 0x0000FF, 0xFFFF00, 0xFF00FF, 0x00FFFF, //
    0x800000, 0x008000, 0x000080, 0x808000, 0x800080, 0x008080, 0xC0C0C0, 0x808080, //
    0x9999FF, 0x993366, 0xFFFFCC, 0xCCFFFF, 0x660066, 0xFF8080, 0x0066CC, 0xCCCCFF, //
    0x000080, 0xFF00FF, 0xFFFF00, 0x00FFFF, 0x800080, 0x800000, 0x008080, 0x0000FF, //
    0x00CCFF, 0xCCFFFF, 0xCCFFCC, 0xFFFF99, 0x99CCFF, 0xFF99CC, 0xCC99FF, 0xFFCC99, //
    0x3366FF, 0x33CCCC, 0x99CC00, 0xFFCC00, 0xFF9900, 0xFF6600, 0x666699, 0x969696, //
    0x003366, 0x339966, 0x003300, 0x333300, 0x993300, 0x993366, 0x333399, 0x333333,
];

/// Resolves `CT_Color` elements against a workbook's theme and palette.
pub(super) struct Colors {
    theme: [[u8; 3]; 12],
    palette: Vec<[u8; 3]>,
}

impl Colors {
    /// `theme` is the theme part's root, `styles` the styles part's (for a
    /// custom `indexedColors` palette).
    pub(super) fn new(theme: Option<&Element>, styles: Option<&Element>) -> Colors {
        let mut slots = OFFICE_THEME;
        if let Some(scheme) = theme.and_then(|t| t.first_descendant(ns::A, "clrScheme")) {
            for (i, name) in THEME_SLOTS.iter().enumerate() {
                let value = scheme.find(ns::A, name).and_then(|slot| {
                    slot.child_elems().find_map(|c| match c.local.as_str() {
                        "srgbClr" => c.attr_unqualified("val").and_then(hex_rgb),
                        "sysClr" => c.attr_unqualified("lastClr").and_then(hex_rgb),
                        _ => None,
                    })
                });
                if let Some(v) = value {
                    slots[i] = v;
                }
            }
        }
        let mut palette: Vec<[u8; 3]> =
            PALETTE.iter().map(|&v| [(v >> 16) as u8, (v >> 8) as u8, v as u8]).collect();
        if let Some(custom) = styles.and_then(|s| s.first_descendant(ns::SML, "indexedColors")) {
            for (i, c) in custom.find_all(ns::SML, "rgbColor").enumerate().take(palette.len()) {
                if let Some(v) = c.attr_unqualified("rgb").and_then(hex_rgb) {
                    palette[i] = v;
                }
            }
        }
        Colors { theme: slots, palette }
    }

    /// A `CT_Color` element's RGB; `None` for auto, the system colours and
    /// anything unreadable.
    pub(super) fn resolve(&self, el: &Element) -> Option<[u8; 3]> {
        if el.attr_unqualified("auto").is_some_and(|v| v == "1" || v == "true") {
            return None;
        }
        let base = if let Some(rgb) = el.attr_unqualified("rgb") {
            hex_rgb(rgb)?
        } else if let Some(t) = el.attr_unqualified("theme") {
            *self.theme.get(t.parse::<usize>().ok()?)?
        } else {
            // 64 and 65 are the system foreground and background.
            let i = el.attr_unqualified("indexed")?;
            *self.palette.get(i.parse::<usize>().ok()?)?
        };
        let tint = el.attr_unqualified("tint").and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        Some(if tint.is_finite() && tint != 0.0 { apply_tint(base, tint) } else { base })
    }
}

/// `xl/styles.xml`'s fonts and fills, and each `cellXfs` entry's look.
pub(super) fn read_looks(styles: Option<&Element>, colors: &Colors) -> Vec<CellLook> {
    let Some(styles) = styles else { return Vec::new() };
    let fonts: Vec<CellLook> = styles
        .first_descendant(ns::SML, "fonts")
        .into_iter()
        .flat_map(|f| f.find_all(ns::SML, "font"))
        .map(|font| font_look(font, colors))
        .collect();
    let fills: Vec<Option<[u8; 3]>> = styles
        .first_descendant(ns::SML, "fills")
        .into_iter()
        .flat_map(|f| f.find_all(ns::SML, "fill"))
        .map(|fill| fill_color(fill, colors))
        .collect();
    let id = |xf: &Element, name: &str| {
        xf.attr_unqualified(name).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0)
    };
    styles
        .first_descendant(ns::SML, "cellXfs")
        .into_iter()
        .flat_map(|x| x.find_all(ns::SML, "xf"))
        .map(|xf| CellLook {
            fill: fills.get(id(xf, "fillId")).copied().flatten(),
            ..fonts.get(id(xf, "fontId")).copied().unwrap_or_default()
        })
        .collect()
}

fn font_look(font: &Element, colors: &Colors) -> CellLook {
    // `<b/>` is on; `<b val="0"/>` is explicitly off.
    let on = |name: &str| {
        font.find(ns::SML, name)
            .is_some_and(|e| !matches!(e.attr_unqualified("val"), Some("0" | "false" | "none")))
    };
    let color = font
        .find(ns::SML, "color")
        .and_then(|c| colors.resolve(c))
        // Black is the default text colour: saying so on every cell is noise.
        .filter(|&c| c != [0, 0, 0]);
    CellLook {
        fill: None,
        bold: on("b"),
        italic: on("i"),
        underline: on("u"),
        strike: on("strike"),
        color,
    }
}

/// A fill's colour as a phone can draw it: a solid fill's foreground. A
/// hatched pattern draws as its foreground too, the colour it reads as; a
/// gradient as its first stop. White is the sheet itself and stays `None`.
fn fill_color(fill: &Element, colors: &Colors) -> Option<[u8; 3]> {
    let color = if let Some(pattern) = fill.find(ns::SML, "patternFill") {
        match pattern.attr_unqualified("patternType") {
            None | Some("none" | "gray125" | "gray0625") => None,
            Some(_) => pattern.find(ns::SML, "fgColor").and_then(|c| colors.resolve(c)),
        }
    } else {
        fill.find(ns::SML, "gradientFill")
            .and_then(|g| g.find(ns::SML, "stop"))
            .and_then(|s| s.find(ns::SML, "color"))
            .and_then(|c| colors.resolve(c))
    };
    color.filter(|&c| c != [0xFF, 0xFF, 0xFF])
}

fn hex_rgb(v: &str) -> Option<[u8; 3]> {
    // ARGB in styles (alpha ignored, as Excel does), RGB in the theme.
    let v = v.trim();
    let v = match v.len() {
        8 => &v[2..],
        6 => v,
        _ => return None,
    };
    let n = u32::from_str_radix(v, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

/// Excel's tint: in HLS, a negative tint darkens (L * (1 + tint)), a positive
/// one lightens towards white (L * (1 - tint) + tint).
fn apply_tint(rgb: [u8; 3], tint: f64) -> [u8; 3] {
    let tint = tint.clamp(-1.0, 1.0);
    let [h, s, l] = rgb_to_hsl(rgb.map(|c| c as f64 / 255.0));
    let l = if tint < 0.0 { l * (1.0 + tint) } else { l * (1.0 - tint) + tint };
    hsl_to_rgb([h, s, l.clamp(0.0, 1.0)]).map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn rgb_to_hsl([r, g, b]: [f64; 3]) -> [f64; 3] {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return [0.0, 0.0, l];
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [h / 6.0, s, l]
}

fn hsl_to_rgb([h, s, l]: [f64; 3]) -> [f64; 3] {
    if s == 0.0 {
        return [l, l, l];
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let channel = |t: f64| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [channel(h + 1.0 / 3.0), channel(h), channel(h - 1.0 / 3.0)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tints_lighten_and_darken_like_excel() {
        // Accent 1 at 80% lighter is Excel's pale blue band, DFE6F4-ish.
        let pale = apply_tint([0x44, 0x72, 0xC4], 0.7999816888943144);
        assert!(pale.iter().all(|&c| c > 0xD0), "{pale:02X?}");
        let dark = apply_tint([0x44, 0x72, 0xC4], -0.5);
        assert!(dark.iter().zip([0x44, 0x72, 0xC4]).all(|(&d, o)| d < o), "{dark:02X?}");
        assert_eq!(apply_tint([0xFF, 0xFF, 0x00], 0.0), [0xFF, 0xFF, 0x00]);
    }

    #[test]
    fn hex_accepts_argb_and_rgb() {
        assert_eq!(hex_rgb("FFFFFF00"), Some([0xFF, 0xFF, 0x00]));
        assert_eq!(hex_rgb("002060"), Some([0x00, 0x20, 0x60]));
        assert_eq!(hex_rgb("xyz"), None);
    }
}
