//! Accent colour extraction from album artwork, and CSS that recolours the
//! libadwaita (1.7) accent variables with it.
//!
//! Pure functions over raw pixel buffers (as found in a `GdkPixbuf`/`GdkTexture`
//! download), so this module has no GTK dependency:
//!
//! 1. [`accent_from_rgba`] samples a coarse grid (≤ [`MAX_SAMPLES`] pixels), drops
//!    transparent and near-grey/black/white pixels, buckets the rest into
//!    [`HUE_BINS`] hue bins weighted by saturation and picks the most prominent one.
//! 2. [`for_ui`] nudges that colour (in HSL) so it works as an accent *background*
//!    under white text.
//! 3. [`css`] renders the `:root { --accent-*-color … }` override.

/// An sRGB colour, 8 bits per channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const WHITE: Rgb = Rgb { r: 255, g: 255, b: 255 };

    pub const fn new(r: u8, g: u8, b: u8) -> Rgb {
        Rgb { r, g, b }
    }

    /// `#rrggbb`.
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// Upper bound on the number of pixels inspected per image.
pub const MAX_SAMPLES: usize = 4096;
/// Number of hue buckets.
pub const HUE_BINS: usize = 16;

/// Pixels with HSV saturation below this are treated as grey.
const MIN_SATURATION: f64 = 0.22;
/// Pixels with HSV value below this are treated as black.
const MIN_VALUE: f64 = 0.16;
/// Pixels with HSL lightness above this are treated as white.
const MAX_LIGHTNESS: f64 = 0.93;
/// Alpha below this (0–255) counts as transparent.
const MIN_ALPHA: u8 = 128;

/// Approximate libadwaita window backgrounds, used for text-contrast checks.
const DARK_WINDOW_BG: Rgb = Rgb::new(0x22, 0x22, 0x26);
const LIGHT_WINDOW_BG: Rgb = Rgb::new(0xfa, 0xfa, 0xfb);

/// Most prominent vivid colour of an 8-bit RGB(A) image, or `None` when the
/// image is (nearly) greyscale, empty, or the buffer is too short.
///
/// `stride` is the byte length of one row (≥ `width * channels`); channels are
/// 4 when `has_alpha`, else 3.
pub fn accent_from_rgba(pixels: &[u8], width: usize, height: usize, stride: usize, has_alpha: bool) -> Option<Rgb> {
    let channels = if has_alpha { 4 } else { 3 };
    if width == 0 || height == 0 || stride < width * channels {
        return None;
    }
    // Ignore trailing rows the buffer does not fully contain (the last row may
    // omit stride padding, as in GdkPixbuf).
    let rows = height.min(if pixels.len() >= width * channels {
        (pixels.len() - width * channels) / stride + 1
    } else {
        0
    });
    if rows == 0 {
        return None;
    }

    let step = ((width * rows) as f64 / MAX_SAMPLES as f64).sqrt().ceil().max(1.0) as usize;

    #[derive(Clone, Copy, Default)]
    struct Bin {
        weight: f64,
        r: f64,
        g: f64,
        b: f64,
    }
    let mut bins = [Bin::default(); HUE_BINS];
    let mut sampled = 0usize;
    let mut vivid = 0usize;

    for y in (0..rows).step_by(step) {
        let row = &pixels[y * stride..];
        for x in (0..width).step_by(step) {
            let p = &row[x * channels..x * channels + channels];
            sampled += 1;
            if has_alpha && p[3] < MIN_ALPHA {
                continue;
            }
            let c = Rgb::new(p[0], p[1], p[2]);
            let (h, s, v) = rgb_to_hsv(c);
            let (_, _, l) = rgb_to_hsl(c);
            if s < MIN_SATURATION || v < MIN_VALUE || l > MAX_LIGHTNESS {
                continue;
            }
            vivid += 1;
            // Favour saturated, reasonably bright pixels.
            let w = s * s * (0.35 + 0.65 * v);
            let bin = &mut bins[((h / 360.0 * HUE_BINS as f64) as usize).min(HUE_BINS - 1)];
            bin.weight += w;
            bin.r += w * f64::from(c.r);
            bin.g += w * f64::from(c.g);
            bin.b += w * f64::from(c.b);
        }
    }

    // Need a meaningful share of colourful pixels (≥ 2 % of samples).
    if vivid == 0 || vivid * 50 < sampled {
        return None;
    }
    // Score bins with half their neighbours so hues straddling a boundary
    // (e.g. red around 0°/360°) are not split into two weak bins.
    let score = |i: usize| {
        bins[i].weight + 0.5 * (bins[(i + HUE_BINS - 1) % HUE_BINS].weight + bins[(i + 1) % HUE_BINS].weight)
    };
    let best = (0..HUE_BINS)
        .filter(|&i| bins[i].weight > 0.0)
        .max_by(|&a, &b| score(a).total_cmp(&score(b)))?;
    let b = bins[best];
    Some(Rgb::new(
        (b.r / b.weight).round().clamp(0.0, 255.0) as u8,
        (b.g / b.weight).round().clamp(0.0, 255.0) as u8,
        (b.b / b.weight).round().clamp(0.0, 255.0) as u8,
    ))
}

/// Adjust `c` so it works as an accent **background** with white text:
/// saturation is clamped to a pleasant range and lightness lowered until the
/// contrast against white is ≥ 3:1 (dark mode) or ≥ 4.5:1 (light mode, where
/// the colour also has to stand out on a near-white window).
pub fn for_ui(c: Rgb, dark: bool) -> Rgb {
    let (h, s, l) = rgb_to_hsl(c);
    let s = s.clamp(0.40, 0.85);
    let (max_l, min_ratio) = if dark { (0.60, 3.0) } else { (0.50, 4.5) };
    let mut l = l.clamp(0.22, max_l);
    let mut out = hsl_to_rgb(h, s, l);
    while contrast(out, Rgb::WHITE) < min_ratio && l > 0.0 {
        l = (l - 0.01).max(0.0);
        out = hsl_to_rgb(h, s, l);
    }
    out
}

/// Accent colour for **text/icons** on the window background: lightened in dark
/// mode, darkened in light mode until contrast ≥ 4.5:1.
pub fn for_text(c: Rgb, dark: bool) -> Rgb {
    let (h, s, l) = rgb_to_hsl(c);
    let s = s.clamp(0.40, 0.90);
    let (bg, delta) = if dark { (DARK_WINDOW_BG, 0.01) } else { (LIGHT_WINDOW_BG, -0.01) };
    let mut l = l;
    let mut out = hsl_to_rgb(h, s, l);
    while contrast(out, bg) < 4.5 && (0.0..=1.0).contains(&(l + delta)) {
        l += delta;
        out = hsl_to_rgb(h, s, l);
    }
    out
}

/// CSS overriding libadwaita's accent variables plus the app's `--amlite-tint`.
pub fn css(c: Rgb, dark: bool) -> String {
    let bg = for_ui(c, dark);
    let text = for_text(c, dark);
    format!(
        ":root {{ --accent-bg-color: {}; --accent-fg-color: #ffffff; --accent-color: {}; --amlite-tint: rgb({} {} {} / 18%); }}\n",
        bg.hex(),
        text.hex(),
        bg.r,
        bg.g,
        bg.b
    )
}

/// WCAG relative luminance.
pub fn luminance(c: Rgb) -> f64 {
    fn lin(v: u8) -> f64 {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    }
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast ratio (1–21).
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn channels_f(c: Rgb) -> (f64, f64, f64) {
    (f64::from(c.r) / 255.0, f64::from(c.g) / 255.0, f64::from(c.b) / 255.0)
}

fn hue(r: f64, g: f64, b: f64, max: f64, d: f64) -> f64 {
    if d == 0.0 {
        return 0.0;
    }
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h * 60.0
}

/// (hue 0–360, saturation 0–1, value 0–1).
fn rgb_to_hsv(c: Rgb) -> (f64, f64, f64) {
    let (r, g, b) = channels_f(c);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let s = if max == 0.0 { 0.0 } else { d / max };
    (hue(r, g, b, max, d), s, max)
}

/// (hue 0–360, saturation 0–1, lightness 0–1).
fn rgb_to_hsl(c: Rgb) -> (f64, f64, f64) {
    let (r, g, b) = channels_f(c);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let l = (max + min) / 2.0;
    let s = if d == 0.0 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()) };
    (hue(r, g, b, max, d), s.clamp(0.0, 1.0), l)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to8 = |v: f64| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgb::new(to8(r), to8(g), to8(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize, stride: usize, alpha: bool, f: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
        let n = if alpha { 4 } else { 3 };
        let mut buf = vec![0xEE; stride * h];
        for y in 0..h {
            for x in 0..w {
                let p = f(x, y);
                buf[y * stride + x * n..y * stride + x * n + n].copy_from_slice(&p[..n]);
            }
        }
        buf
    }

    fn hue_of(c: Rgb) -> f64 {
        rgb_to_hsv(c).0
    }

    #[test]
    fn solid_red() {
        let buf = image(64, 64, 64 * 3, false, |_, _| [220, 20, 30, 255]);
        let c = accent_from_rgba(&buf, 64, 64, 64 * 3, false).unwrap();
        assert!(c.r > 180 && c.g < 60 && c.b < 60, "{c:?}");
    }

    #[test]
    fn grey_with_blue_patch() {
        let buf = image(100, 100, 400, true, |x, y| {
            if (40..60).contains(&x) && (40..60).contains(&y) { [30, 60, 200, 255] } else { [128, 128, 130, 255] }
        });
        let c = accent_from_rgba(&buf, 100, 100, 400, true).unwrap();
        let h = hue_of(c);
        assert!((200.0..250.0).contains(&h), "{c:?} hue {h}");
    }

    #[test]
    fn dominant_wins_over_minor() {
        // 70 % green, 30 % orange.
        let buf = image(50, 50, 150, false, |x, _| if x < 35 { [40, 180, 60, 0] } else { [240, 140, 20, 0] });
        let c = accent_from_rgba(&buf, 50, 50, 150, false).unwrap();
        assert!(c.g > c.r && c.g > c.b, "{c:?}");
    }

    #[test]
    fn red_across_hue_wrap() {
        // Reds on both sides of 0°/360° should still form the winning group.
        let buf = image(60, 60, 180, false, |x, y| match (x + y) % 5 {
            0 | 1 => [220, 20, 40, 0],
            2 | 3 => [220, 40, 20, 0],
            _ => [30, 160, 60, 0],
        });
        let c = accent_from_rgba(&buf, 60, 60, 180, false).unwrap();
        assert!(c.r > 150 && c.g < 80, "{c:?}");
    }

    #[test]
    fn greyscale_and_extremes_are_none() {
        let grey = image(32, 32, 96, false, |x, _| {
            let v = (x * 8) as u8;
            [v, v, v, 0]
        });
        assert_eq!(accent_from_rgba(&grey, 32, 32, 96, false), None);
        let black = image(16, 16, 48, false, |_, _| [5, 0, 10, 0]);
        assert_eq!(accent_from_rgba(&black, 16, 16, 48, false), None);
        let white = image(16, 16, 48, false, |_, _| [250, 252, 255, 0]);
        assert_eq!(accent_from_rgba(&white, 16, 16, 48, false), None);
    }

    #[test]
    fn transparent_pixels_skipped() {
        let buf = image(20, 20, 80, true, |x, _| if x < 15 { [255, 0, 0, 0] } else { [20, 200, 40, 255] });
        let c = accent_from_rgba(&buf, 20, 20, 80, true).unwrap();
        assert!(c.g > 150 && c.r < 60, "{c:?}");
        let all_clear = image(20, 20, 80, true, |_, _| [255, 0, 0, 10]);
        assert_eq!(accent_from_rgba(&all_clear, 20, 20, 80, true), None);
    }

    #[test]
    fn stride_padding_is_ignored() {
        // Padding bytes are 0xEE-ish filler; make them vivid red to prove they're skipped.
        let (w, h, stride) = (10, 10, 10 * 3 + 7);
        let mut buf = image(w, h, stride, false, |_, _| [20, 40, 210, 0]);
        for y in 0..h {
            for b in w * 3..stride {
                buf[y * stride + b] = if b % 3 == 0 { 255 } else { 0 };
            }
        }
        let c = accent_from_rgba(&buf, w, h, stride, false).unwrap();
        assert!(c.b > 180 && c.r < 60, "{c:?}");
        // Last row without padding (GdkPixbuf style) is still accepted.
        let short = &buf[..buf.len() - 7];
        assert_eq!(accent_from_rgba(short, w, h, stride, false), Some(c));
    }

    #[test]
    fn large_image_is_subsampled_and_bad_input_is_none() {
        let (w, h) = (1200, 1200);
        let buf = image(w, h, w * 3, false, |_, _| [200, 100, 30, 0]);
        assert_eq!(accent_from_rgba(&buf, w, h, w * 3, false), Some(Rgb::new(200, 100, 30)));
        assert_eq!(accent_from_rgba(&buf, 0, h, w * 3, false), None);
        assert_eq!(accent_from_rgba(&buf, w, h, w * 2, false), None);
        assert_eq!(accent_from_rgba(&[], 4, 4, 12, false), None);
    }

    #[test]
    fn hsl_roundtrip() {
        for c in [Rgb::new(255, 0, 0), Rgb::new(12, 200, 99), Rgb::new(80, 80, 200), Rgb::new(250, 240, 10)] {
            let (h, s, l) = rgb_to_hsl(c);
            let back = hsl_to_rgb(h, s, l);
            assert!(
                (i16::from(back.r) - i16::from(c.r)).abs() <= 1
                    && (i16::from(back.g) - i16::from(c.g)).abs() <= 1
                    && (i16::from(back.b) - i16::from(c.b)).abs() <= 1,
                "{c:?} -> {back:?}"
            );
        }
    }

    const SAMPLES: [Rgb; 7] = [
        Rgb::new(255, 255, 0),
        Rgb::new(0, 255, 255),
        Rgb::new(255, 0, 0),
        Rgb::new(10, 10, 120),
        Rgb::new(255, 200, 220),
        Rgb::new(30, 220, 90),
        Rgb::new(128, 120, 110),
    ];

    #[test]
    fn for_ui_contrast_with_white() {
        for c in SAMPLES {
            let d = for_ui(c, true);
            assert!(contrast(d, Rgb::WHITE) >= 3.0, "dark {c:?} -> {d:?}");
            let l = for_ui(c, false);
            assert!(contrast(l, Rgb::WHITE) >= 4.5, "light {c:?} -> {l:?}");
            // Hue is preserved (roughly) for chromatic inputs.
            if rgb_to_hsl(c).1 > 0.3 {
                let diff = (hue_of(d) - hue_of(c)).abs();
                assert!(diff.min(360.0 - diff) < 8.0, "{c:?} -> {d:?}");
            }
        }
    }

    #[test]
    fn for_text_contrast_with_window() {
        for c in SAMPLES {
            let d = for_text(c, true);
            assert!(contrast(d, DARK_WINDOW_BG) >= 4.5, "dark {c:?} -> {d:?}");
            let l = for_text(c, false);
            assert!(contrast(l, LIGHT_WINDOW_BG) >= 4.5, "light {c:?} -> {l:?}");
        }
        // Lighter in dark mode, darker in light mode.
        let c = Rgb::new(40, 90, 200);
        assert!(luminance(for_text(c, true)) > luminance(for_text(c, false)));
    }

    #[test]
    fn css_output() {
        let s = css(Rgb::new(30, 60, 200), true);
        assert!(s.starts_with(":root {"), "{s}");
        for var in ["--accent-bg-color: #", "--accent-fg-color: #ffffff", "--accent-color: #", "--amlite-tint: rgb("] {
            assert!(s.contains(var), "{var} missing in {s}");
        }
        assert!(s.contains(" / 18%);"), "{s}");
        assert_ne!(s, css(Rgb::new(30, 60, 200), false));
    }

    #[test]
    fn contrast_basics() {
        assert!((contrast(Rgb::WHITE, Rgb::new(0, 0, 0)) - 21.0).abs() < 1e-9);
        assert!((contrast(Rgb::WHITE, Rgb::WHITE) - 1.0).abs() < 1e-9);
        assert_eq!(Rgb::new(1, 171, 255).hex(), "#01abff");
    }
}
