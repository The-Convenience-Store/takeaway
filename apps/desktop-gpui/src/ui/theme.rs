use gpui::{
    App, FontStyle, FontWeight, Global, SharedString, TextSystem, Window, WindowAppearance, font,
};

include!(concat!(env!("OUT_DIR"), "/tokens.rs"));

/// Corner radii. Slight, like a native Mac control: a button is 6, and larger surfaces step up
/// a little. `ROUND` is for things that are round in life: avatars, dots, switches, bars and
/// tag pills.
pub mod radius {
    use gpui::{Background, Bounds, Corners, PaintQuad, Pixels, Size, fill, px};

    /// Tiny accents such as micro-indicators and compact stop glyphs.
    pub const XS: Pixels = px(2.);
    /// Keycap hints, checkboxes, inline code/tags, small thumbnails and square avatars.
    pub const SM: Pixels = px(4.);
    /// Multiline textareas, multi-line list rows, compact cards and inner frames.
    pub const MD: Pixels = px(6.);
    /// Cards, popovers/menus, chat composer, callouts/banners, code blocks and tables.
    pub const LG: Pixels = px(8.);
    /// Toast notification cards, modals/dialogs/overlays, major floating panels.
    pub const XL: Pixels = px(10.);
    /// Single-line interactive controls: buttons, icon buttons, inputs, search, selects,
    /// segmented controls and single-line nav or menu rows.
    pub const CONTROL: Pixels = px(6.);
    /// Fully round: avatars, status dots, switches, progress bars and tag pills.
    pub const ROUND: Pixels = px(9999.);

    /// Clamps a uniform radius to half the quad's shorter side for raw `Window::paint_quad`
    /// calls, which do not clamp `corner_radii` automatically.
    pub fn clamped_quad_radii(radius: Pixels, size: Size<Pixels>) -> Corners<Pixels> {
        let bounded = gpui::size(size.width.max(px(0.)), size.height.max(px(0.)));
        Corners::from(radius.max(px(0.))).clamp_radii_for_quad_size(bounded)
    }

    /// Builds a filled pill or circular quad with corner radii clamped to its bounds.
    pub fn pill_fill(bounds: Bounds<Pixels>, background: impl Into<Background>) -> PaintQuad {
        PaintQuad {
            corner_radii: clamped_quad_radii(ROUND, bounds.size),
            ..fill(bounds, background)
        }
    }
}

/// The medium weight, matching the bundled Inter Tight Medium face.
pub const MEDIUM: FontWeight = FontWeight(500.);

/// The brand kit's headline face and weight. Everything else is Inter Tight.
pub const SERIF: &str = "Newsreader";
pub const SERIF_WEIGHT: FontWeight = FontWeight(340.);

/// The brand kit's faces, cut from the variable fonts as static weights because GPUI loads a
/// variable font at its default instance only. Licences sit beside them (SIL OFL 1.1).
const BRAND_FONTS: [&[u8]; 11] = [
    include_bytes!("../../../../packages/design-system/fonts/InterTight-Light.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/InterTight-Regular.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/InterTight-Medium.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/InterTight-SemiBold.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/InterTight-Bold.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/InterTightItalic-LightItalic.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/InterTightItalic-Italic.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/InterTightItalic-MediumItalic.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/InterTightItalic-SemiBoldItalic.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/InterTightItalic-BoldItalic.ttf"),
    include_bytes!("../../../../packages/design-system/fonts/Newsreader-340.ttf"),
];

pub struct UiFonts {
    sans: SharedString,
    serif: SharedString,
    mono: SharedString,
}

impl Global for UiFonts {}

impl UiFonts {
    pub fn init(cx: &mut App) {
        let brand = cx
            .text_system()
            .add_fonts(BRAND_FONTS.iter().map(|bytes| (*bytes).into()).collect());
        if let Err(error) = &brand {
            tracing::error!("bundled brand fonts failed to load: {error}");
        }
        // Inter Tight and Newsreader are bundled; the system faces stay as the fallback.
        let (sans, serif): (SharedString, SharedString) = if brand.is_ok() {
            ("Inter Tight".into(), SERIF.into())
        } else if cfg!(target_os = "macos") {
            (".SystemUIFont".into(), "Georgia".into())
        } else {
            let fallback = resolve_family(
                cx.text_system(),
                &[
                    if cfg!(target_os = "windows") {
                        "Segoe UI"
                    } else {
                        "sans-serif"
                    },
                    "Noto Sans",
                    "DejaVu Sans",
                    "Liberation Sans",
                    "Arial",
                ],
            );
            (fallback.clone(), fallback)
        };
        // `ui-monospace` is SF Mono. Core Text resolves this private name, but it is
        // absent from the listed families.
        let fonts = if cfg!(target_os = "macos") {
            Self {
                sans,
                serif,
                mono: ".AppleSystemUIFontMonospaced".into(),
            }
        } else {
            let text_system = cx.text_system();
            Self {
                sans,
                serif,
                mono: resolve_family(
                    text_system,
                    &[
                        "monospace",
                        "Consolas",
                        "DejaVu Sans Mono",
                        "Liberation Mono",
                    ],
                ),
            }
        };
        cx.set_global(fonts);
    }
}

fn resolve_family(text_system: &TextSystem, families: &[&'static str]) -> SharedString {
    let available = text_system.all_font_names();
    for family in families {
        if !available.iter().any(|name| name == family) {
            continue;
        }
        let normal = text_system.resolve_font(&font(*family));
        let mut variant = text_system
            .get_font_for_id(normal)
            .expect("resolved system font");
        variant.style = FontStyle::Normal;
        variant.weight = FontWeight::NORMAL;
        let family = variant.family.clone();
        variant.style = FontStyle::Italic;
        let italic = text_system.resolve_font(&variant);
        variant.weight = FontWeight::BOLD;
        let bold_italic = text_system.resolve_font(&variant);
        variant.style = FontStyle::Normal;
        let bold = text_system.resolve_font(&variant);
        if normal != italic && bold != bold_italic && normal != bold && italic != bold_italic {
            return family;
        }
    }
    let id = text_system.resolve_font(&font(families[0]));
    text_system
        .get_font_for_id(id)
        .expect("resolved system font")
        .family
}

pub fn system_font(cx: &App) -> SharedString {
    cx.global::<UiFonts>().sans.clone()
}

/// Newsreader, for headlines only, set at the brand kit's weight 340.
pub fn serif_font(cx: &App) -> SharedString {
    cx.global::<UiFonts>().serif.clone()
}

pub fn monospace_font(cx: &App) -> SharedString {
    cx.global::<UiFonts>().mono.clone()
}

/// Same-width digits for times and counters. The brand keeps mono for code, so these stay in Inter Tight.
pub fn tabular_figures() -> gpui::FontFeatures {
    static TNUM: std::sync::LazyLock<gpui::FontFeatures> = std::sync::LazyLock::new(|| {
        gpui::FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
    });
    TNUM.clone()
}

/// Headless captures (`tests/screens.rs`) cannot change a window's appearance, so they force
/// Night through this. The app never sets it.
static FORCE_DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn force_dark_for_captures() {
    FORCE_DARK.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_dark(window: &Window) -> bool {
    FORCE_DARK.load(std::sync::atomic::Ordering::Relaxed)
        || matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        )
}

pub fn theme(window: &Window) -> Theme {
    if is_dark(window) {
        Theme::dark()
    } else {
        Theme::light()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use gpui::{Bounds, point, px, rgb, size};

    use super::radius;

    #[test]
    fn quad_corner_radii_clamp_to_half_the_shortest_side() {
        for (width, height, expected) in [
            (3., 10., 1.5),
            (2., 20., 1.),
            (4., 4., 2.),
            (1.6, 1.6, 0.8),
            (0., 10., 0.),
        ] {
            let quad = radius::pill_fill(
                Bounds::new(point(px(0.), px(0.)), size(px(width), px(height))),
                rgb(0xffffff),
            );
            let max = px(width.min(height) / 2.);
            assert_eq!(quad.corner_radii.top_left, px(expected));
            assert_eq!(quad.corner_radii.top_right, px(expected));
            assert_eq!(quad.corner_radii.bottom_right, px(expected));
            assert_eq!(quad.corner_radii.bottom_left, px(expected));
            assert!(quad.corner_radii.top_left <= max);
        }

        let chip = radius::clamped_quad_radii(px(6.), size(px(120.), px(24.)));
        assert_eq!(chip.top_left, px(6.));

        let thin = radius::clamped_quad_radii(px(6.), size(px(120.), px(8.)));
        assert_eq!(thin.top_left, px(4.));
    }

    /// `fg` alpha blended onto an opaque `bg`.
    pub(crate) fn over(fg: gpui::Hsla, bg: gpui::Hsla) -> gpui::Hsla {
        let (f, b) = (fg.to_rgb(), bg.to_rgb());
        let mix = |x: f32, y: f32| x * f.a + y * (1. - f.a);
        gpui::Rgba {
            r: mix(f.r, b.r),
            g: mix(f.g, b.g),
            b: mix(f.b, b.b),
            a: 1.,
        }
        .into()
    }

    /// WCAG 2.1 contrast of `fg` drawn over `bg` (alpha blended onto `bg`).
    pub(crate) fn contrast(fg: gpui::Hsla, bg: gpui::Hsla) -> f32 {
        fn luminance(c: gpui::Rgba) -> f32 {
            let lin = |v: f32| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
        }
        let (hi, lo) = {
            let (x, y) = (luminance(over(fg, bg).to_rgb()), luminance(bg.to_rgb()));
            (x.max(y), x.min(y))
        };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn key_token_pairs_meet_wcag_aa_in_both_themes() {
        for (name, t) in [
            ("light", super::Theme::light()),
            ("dark", super::Theme::dark()),
        ] {
            // The today badge: Ink text on a 14% Ink tint over the page.
            let today = over(t.primary.opacity(0.14), t.background);
            // The Tab key's soft fill, on the page and on a card, and on an Ink button.
            let fill = crate::ui::a11y::keyboard_fill(&t, false);
            let on_ink = over(crate::ui::a11y::keyboard_fill(&t, true), t.primary);
            let text = [
                ("foreground/fill", t.foreground, over(fill, t.background)),
                // No grey on the page here: it is 4.22 to 1 in light, so grey words on the page
                // take the text colour while the fill is on.
                (
                    "muted-foreground/fill on a card",
                    t.muted_foreground,
                    over(fill, t.card),
                ),
                (
                    "primary-foreground/fill on Ink",
                    t.primary_foreground,
                    on_ink,
                ),
                ("foreground/background", t.foreground, t.background),
                ("card-foreground/card", t.card_foreground, t.card),
                (
                    "popover-foreground/popover",
                    t.popover_foreground,
                    t.popover,
                ),
                (
                    "muted-foreground/background",
                    t.muted_foreground,
                    t.background,
                ),
                ("muted-foreground/card", t.muted_foreground, t.card),
                ("muted-foreground/muted", t.muted_foreground, t.muted),
                ("muted-foreground/popover", t.muted_foreground, t.popover),
                (
                    "secondary-foreground/secondary",
                    t.secondary_foreground,
                    t.secondary,
                ),
                ("accent-foreground/accent", t.accent_foreground, t.accent),
                ("foreground/sidebar-accent", t.foreground, t.sidebar_accent),
                (
                    "primary-foreground/primary",
                    t.primary_foreground,
                    t.primary,
                ),
                (
                    "primary-foreground/primary-hover",
                    t.primary_foreground,
                    t.primary_hover,
                ),
                ("primary/background", t.primary, t.background),
                ("primary/card", t.primary, t.card),
                ("primary/today badge", t.primary, today),
                ("destructive/background", t.destructive, t.background),
                ("destructive/popover", t.destructive, t.popover),
                ("destructive/accent", t.destructive, t.accent),
                (
                    "destructive-foreground/destructive",
                    t.destructive_foreground,
                    t.destructive,
                ),
                ("alert-foreground/alert", t.alert_foreground, t.alert),
            ];
            let ui = [
                ("input/background", t.input, t.background),
                ("input/card", t.input, t.card),
                // The off switch: an input-coloured knob and rim on a muted track.
                ("input/muted (switch off)", t.input, t.muted),
                ("input/popover", t.input, t.popover),
                ("ring/card", t.ring, t.card),
            ];
            for (pairs, need) in [(&text[..], 4.5), (&ui[..], 3.0)] {
                for (pair, fg, bg) in pairs {
                    let ratio = contrast(*fg, *bg);
                    assert!(ratio >= need, "{name} {pair}: {ratio:.2} < {need}");
                }
            }
        }
    }
}
