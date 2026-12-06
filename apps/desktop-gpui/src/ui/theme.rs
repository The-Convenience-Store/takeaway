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
mod tests {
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
}
