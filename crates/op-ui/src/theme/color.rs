//! Colour values in theme files.
//!
//! Grammar (whitespace is not allowed):
//!
//! ```text
//! colour  = base [ "/" percent ]          opacity, 0-100
//! base    = "#" hex6 | "#" hex8           sRGB, optional alpha byte
//!         | "accent" [ ("+" | "-") pct ]  the resolved accent, lightened or darkened
//!         | "on-accent"                   black or white, whichever reads on the accent
//!         | "transparent"
//! ```
//!
//! Examples: `#f3f3f3`, `#ffffffb3`, `accent`, `accent+10`, `accent/20`,
//! `accent-8/60`, `#000000/40`.

use gpui::{Hsla, Rgba};

/// A parsed colour value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorSpec {
    base: Base,
    /// Opacity multiplier, 0.0-1.0.
    opacity: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Base {
    Rgba(u32),
    Accent { lighten: f32 },
    OnAccent,
}

impl ColorSpec {
    /// Parses a colour value.
    pub fn parse(s: &str) -> Result<ColorSpec, String> {
        let (base, opacity) = match s.split_once('/') {
            Some((b, pct)) => {
                let pct: f32 = pct.parse().map_err(|_| format!("bad opacity in {s:?}"))?;
                if !(0.0..=100.0).contains(&pct) {
                    return Err(format!("opacity out of range in {s:?}"));
                }
                (b, pct / 100.0)
            }
            None => (s, 1.0),
        };
        let base = if base == "transparent" {
            Base::Rgba(0)
        } else if base == "on-accent" {
            Base::OnAccent
        } else if let Some(rest) = base.strip_prefix("accent") {
            let lighten = if rest.is_empty() {
                0.0
            } else {
                let (sign, num) = rest.split_at(1);
                let n: f32 = num
                    .parse()
                    .map_err(|_| format!("bad accent shift in {s:?}"))?;
                if !(0.0..=100.0).contains(&n) {
                    return Err(format!("accent shift out of range in {s:?}"));
                }
                match sign {
                    "+" => n / 100.0,
                    "-" => -n / 100.0,
                    _ => return Err(format!("expected + or - after accent in {s:?}")),
                }
            };
            Base::Accent { lighten }
        } else if let Some(hex) = base.strip_prefix('#') {
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("bad hex colour {s:?}"));
            }
            let v = u32::from_str_radix(hex, 16).map_err(|_| format!("bad hex colour {s:?}"))?;
            match hex.len() {
                6 => Base::Rgba((v << 8) | 0xff),
                8 => Base::Rgba(v),
                _ => return Err(format!("hex colour must have 6 or 8 digits: {s:?}")),
            }
        } else {
            return Err(format!("unknown colour {s:?}"));
        };
        Ok(ColorSpec { base, opacity })
    }

    /// Resolves against the current accent.
    pub fn resolve(self, accent: Hsla) -> Hsla {
        let c = match self.base {
            Base::Rgba(v) => Hsla::from(gpui::rgba(v)),
            Base::Accent { lighten } => {
                let mut c = accent;
                c.l = (c.l + lighten).clamp(0.0, 1.0);
                c
            }
            Base::OnAccent => on_color(accent),
        };
        let mut c = c;
        c.a *= self.opacity;
        c
    }
}

/// Relative luminance of an sRGB colour (WCAG).
pub fn luminance(c: Hsla) -> f32 {
    let Rgba { r, g, b, .. } = c.to_rgb();
    let lin = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG contrast ratio between two opaque colours.
pub fn contrast(a: Hsla, b: Hsla) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Black or white, whichever has more contrast on `bg`.
pub fn on_color(bg: Hsla) -> Hsla {
    let white = gpui::white();
    let black = gpui::black();
    if contrast(bg, white) >= contrast(bg, black) {
        white
    } else {
        black
    }
}

/// Converts `0xRRGGBB` to a colour.
pub fn hex(rgb: u32) -> Hsla {
    Hsla::from(gpui::rgb(rgb))
}

/// `fg` painted over `bg` (source-over, in sRGB like the renderer). With an
/// opaque `bg` the result is opaque: this is the colour a translucent token
/// ends up as on screen, which is what contrast must be measured against.
pub fn composite(fg: Hsla, bg: Hsla) -> Hsla {
    let (f, b) = (fg.to_rgb(), bg.to_rgb());
    let a = f.a + b.a * (1.0 - f.a);
    if a <= 0.0 {
        return gpui::transparent_black();
    }
    let mix = |fc: f32, bc: f32| (fc * f.a + bc * b.a * (1.0 - f.a)) / a;
    Hsla::from(Rgba {
        r: mix(f.r, b.r),
        g: mix(f.g, b.g),
        b: mix(f.b, b.b),
        a,
    })
}

/// Layers painted in order, the first at the bottom.
pub fn over(layers: &[Hsla]) -> Hsla {
    layers
        .iter()
        .copied()
        .reduce(|below, above| composite(above, below))
        .unwrap_or_else(gpui::transparent_black)
}

/// A Win32 `COLORREF` (`0x00BBGGRR`) for a colour. Alpha is dropped:
/// composite a translucent colour over its background first.
pub fn colorref(c: Hsla) -> u32 {
    let Rgba { r, g, b, .. } = c.to_rgb();
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (q(b) << 16) | (q(g) << 8) | q(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba_u32(c: Hsla) -> u32 {
        let Rgba { r, g, b, a } = c.to_rgb();
        let q = |v: f32| (v * 255.0).round() as u32;
        (q(r) << 24) | (q(g) << 16) | (q(b) << 8) | q(a)
    }

    #[test]
    fn hex_forms() {
        let accent = hex(0x0078d4);
        assert_eq!(
            rgba_u32(ColorSpec::parse("#102030").unwrap().resolve(accent)),
            0x102030ff
        );
        assert_eq!(
            rgba_u32(ColorSpec::parse("#10203080").unwrap().resolve(accent)),
            0x10203080
        );
        assert_eq!(
            rgba_u32(ColorSpec::parse("#000000/50").unwrap().resolve(accent)),
            0x00000080
        );
        assert_eq!(
            rgba_u32(ColorSpec::parse("transparent").unwrap().resolve(accent)),
            0
        );
    }

    #[test]
    fn accent_forms() {
        let accent = hex(0x0078d4);
        let a = ColorSpec::parse("accent").unwrap().resolve(accent);
        assert_eq!(rgba_u32(a), 0x0078d4ff);
        let lighter = ColorSpec::parse("accent+10").unwrap().resolve(accent);
        assert!(lighter.l > a.l);
        let darker = ColorSpec::parse("accent-10/50").unwrap().resolve(accent);
        assert!(darker.l < a.l);
        assert!((darker.a - 0.5).abs() < 1e-6);
    }

    #[test]
    fn on_accent_picks_readable() {
        let on_blue = ColorSpec::parse("on-accent")
            .unwrap()
            .resolve(hex(0x005fb8));
        assert_eq!(rgba_u32(on_blue), 0xffffffff);
        let on_yellow = ColorSpec::parse("on-accent")
            .unwrap()
            .resolve(hex(0xffd700));
        assert_eq!(rgba_u32(on_yellow), 0x000000ff);
    }

    #[test]
    fn rejects_garbage() {
        for bad in [
            "",
            "#12345",
            "#gggggg",
            "red",
            "accent*2",
            "accent+200",
            "#000000/101",
            "accent/x",
        ] {
            assert!(ColorSpec::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn colorref_is_blue_green_red() {
        assert_eq!(colorref(hex(0x102030)), 0x0030_2010);
        assert_eq!(colorref(hex(0xff0000)), 0x0000_00ff);
        assert_eq!(colorref(hex(0x0000ff)), 0x00ff_0000);
        assert_eq!(colorref(gpui::white()), 0x00ff_ffff);
        assert_eq!(colorref(gpui::black()), 0);
        // Alpha never reaches the top byte.
        let half = ColorSpec::parse("#ffffff/50").unwrap().resolve(hex(0));
        assert_eq!(colorref(half), 0x00ff_ffff);
    }

    #[test]
    fn compositing() {
        let white = gpui::white();
        let half_black = ColorSpec::parse("#000000/50").unwrap().resolve(white);
        assert_eq!(rgba_u32(composite(half_black, white)), 0x808080ff);
        // An opaque layer hides what is under it.
        assert_eq!(rgba_u32(over(&[white, hex(0x102030)])), 0x102030ff);
        // A transparent one changes nothing.
        assert_eq!(
            rgba_u32(over(&[hex(0x102030), gpui::transparent_black()])),
            0x102030ff
        );
        assert_eq!(rgba_u32(over(&[white, half_black, half_black])), 0x404040ff);
    }

    #[test]
    fn contrast_ratio() {
        let r = contrast(gpui::white(), gpui::black());
        assert!((r - 21.0).abs() < 0.01);
    }
}
