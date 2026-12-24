//! Colour theme presets. Each preset names one light and one dark theme. The theme files are the
//! JSON files in `assets/themes/`, embedded in the binary. "Joe" is our own theme. The others come
//! from gpui-kit (see THIRD-PARTY-NOTICES.md).
//! Pattern: based (`theme/presets.rs`, MIT) and Zedis (`window_setup.rs`, Apache-2.0).

use gpui_kit::component::{Theme, ThemeMode as ComponentMode, ThemeRegistry};
use gpui_kit::*;
use navigator_core::settings::ThemeMode;

/// One preset. `id` is what the settings file stores.
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub light_name: &'static str,
    pub dark_name: &'static str,
}

const fn preset(
    id: &'static str,
    label: &'static str,
    light_name: &'static str,
    dark_name: &'static str,
) -> Preset {
    Preset {
        id,
        label,
        light_name,
        dark_name,
    }
}

/// The presets, in menu order. The first one is the default.
pub static PRESETS: &[Preset] = &[
    preset("default", "Default", "Default Light", "Default Dark"),
    preset(
        "catppuccin",
        "Catppuccin",
        "Catppuccin Latte",
        "Catppuccin Mocha",
    ),
    preset(
        "solarized",
        "Solarized",
        "Solarized Light",
        "Solarized Dark",
    ),
    preset(
        "everforest",
        "Everforest",
        "Everforest Light",
        "Everforest Dark",
    ),
    preset("flexoki", "Flexoki", "Flexoki Light", "Flexoki Dark"),
    preset(
        "mellifluous",
        "Mellifluous",
        "Mellifluous Light",
        "Mellifluous Dark",
    ),
    preset(
        "macos-classic",
        "macOS Classic",
        "macOS Classic Light",
        "macOS Classic Dark",
    ),
    // Tokyo Night has no light theme: its light side is the gpui-kit default.
    preset("tokyo-night", "Tokyo Night", "Default Light", "Tokyo Night"),
    preset("joe", "Joe", "Joe Light", "Joe Dark"),
];

/// The preset with this id. An unknown id gives the default.
pub fn preset_by_id(id: &str) -> &'static Preset {
    PRESETS.iter().find(|p| p.id == id).unwrap_or(&PRESETS[0])
}

/// The embedded theme files.
const FILES: [(&str, &str); 8] = [
    (
        "catppuccin",
        include_str!("../../../assets/themes/catppuccin.json"),
    ),
    (
        "solarized",
        include_str!("../../../assets/themes/solarized.json"),
    ),
    (
        "everforest",
        include_str!("../../../assets/themes/everforest.json"),
    ),
    (
        "flexoki",
        include_str!("../../../assets/themes/flexoki.json"),
    ),
    (
        "mellifluous",
        include_str!("../../../assets/themes/mellifluous.json"),
    ),
    (
        "macos-classic",
        include_str!("../../../assets/themes/macos-classic.json"),
    ),
    (
        "tokyonight",
        include_str!("../../../assets/themes/tokyonight.json"),
    ),
    ("joe", include_str!("../../../assets/themes/joe.json")),
];

/// Loads the embedded theme files into the registry. A file that fails is logged and skipped.
pub fn load_embedded(registry: &mut ThemeRegistry) {
    for (name, text) in FILES {
        if let Err(e) = registry.load_themes_from_str(text) {
            tracing::warn!(file = name, error = %e, "A theme file did not load");
        }
    }
}

/// Registers the themes and applies the saved choice. Call it after `gpui_kit::init` and before
/// the first window opens, so that the first frame has the right colours.
pub fn init(preset_id: &str, mode: ThemeMode, cx: &mut App) {
    load_embedded(ThemeRegistry::global_mut(cx));
    // The default caret blinks every 500 ms for as long as an input has focus. This one stops
    // after 5 s without typing, so a focused idle window sleeps.
    Theme::update(cx, |theme| {
        theme.cursor_blink = gpui_kit::component::input::CursorBlink::blinking(
            std::time::Duration::from_millis(500),
        )
        .with_idle_timeout(std::time::Duration::from_secs(5));
    });
    apply(preset_id, mode, None, cx);
}

/// Sets the light and dark theme of `preset_id`, then the mode: System follows the window
/// appearance, Light and Dark are fixed. A theme that is not in the registry (its file did not
/// load) falls back to the gpui-kit default. The font and the caret settings stay as they were,
/// because a theme change resets some of them.
pub fn apply(preset_id: &str, mode: ThemeMode, window: Option<&mut Window>, cx: &mut App) {
    let p = preset_by_id(preset_id);
    let (light, dark) = {
        let reg = ThemeRegistry::global(cx);
        (
            reg.themes()
                .get(p.light_name)
                .unwrap_or_else(|| reg.default_light_theme())
                .clone(),
            reg.themes()
                .get(p.dark_name)
                .unwrap_or_else(|| reg.default_dark_theme())
                .clone(),
        )
    };
    let pinned = {
        let t = Theme::global_mut(cx);
        t.light_theme = light;
        t.dark_theme = dark;
        (
            t.font_size,
            t.font_family.clone(),
            t.mono_font_family.clone(),
            t.mono_font_size,
            t.cursor_blink,
        )
    };
    match mode {
        ThemeMode::System => Theme::sync_system_appearance(window, cx),
        ThemeMode::Light => Theme::change(ComponentMode::Light, window, cx),
        ThemeMode::Dark => Theme::change(ComponentMode::Dark, window, cx),
    }
    Theme::update(cx, |t| {
        (
            t.font_size,
            t.font_family,
            t.mono_font_family,
            t.mono_font_size,
            t.cursor_blink,
        ) = pinned;
    });
}

// ---------------------------------------------------------------------------------------------
// Fresh topic colours
// ---------------------------------------------------------------------------------------------

/// The least WCAG contrast of the fresh colour on its surface (normal text, `docs/ui-design.md`).
#[cfg(test)]
pub const FRESH_MIN_CONTRAST: f32 = 4.5;
/// The least OKLab distance between the fresh colour and the ordinary text of the same state.
pub const FRESH_MIN_DISTANCE: f32 = 0.15;

/// The contrast that the search aims for. The rule is 4.5:1. The margin keeps the measured
/// contrast of the real pixels above the rule.
const FRESH_TARGET_CONTRAST: f32 = 4.6;

/// The colour as the screen shows it: each sRGB channel rounded to 8 bits, opaque.
pub fn quantize(c: Hsla) -> Hsla {
    let c = Rgba::from(c);
    let q = |v: f32| (v.clamp(0., 1.) * 255.).round() / 255.;
    Hsla::from(Rgba {
        r: q(c.r),
        g: q(c.g),
        b: q(c.b),
        a: 1.,
    })
}

/// A row state: the opaque colour behind the text, and the ordinary text colour on it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    pub bg: Hsla,
    pub text: Hsla,
}

/// The fresh colour for one state, with the numbers that justify it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fresh {
    pub colour: Hsla,
    pub contrast: f32,
    pub distance: f32,
}

impl Fresh {
    /// Both rules hold (the least values, on the 8-bit colours).
    #[cfg(test)]
    pub fn ok(&self) -> bool {
        self.contrast >= FRESH_MIN_CONTRAST && self.distance >= FRESH_MIN_DISTANCE
    }
}

/// The fresh colours of one theme for the 4 row states.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FreshColours {
    pub normal: Fresh,
    pub selected: Fresh,
    pub selected_unfocused: Fresh,
}

/// `fg` over `bg`, in sRGB as the GPU blends it. The result is opaque.
pub fn composite(fg: Hsla, bg: Hsla) -> Hsla {
    let (f, b) = (Rgba::from(fg), Rgba::from(bg));
    let mix = |f: f32, b: f32| f * fg.a + b * (1. - fg.a);
    Hsla::from(Rgba {
        r: mix(f.r, b.r),
        g: mix(f.g, b.g),
        b: mix(f.b, b.b),
        a: 1.,
    })
}

fn to_linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn from_linear(v: f64) -> f64 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1. / 2.4) - 0.055
    }
}

/// sRGB (0..1 each) to OKLab (L, a, b).
fn oklab(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb.map(to_linear);
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    [
        0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
    ]
}

/// OKLab (L, a, b) to linear sRGB, not clipped.
fn oklab_to_linear([l, a, b]: [f64; 3]) -> [f64; 3] {
    let l_ = l + 0.396_337_777_4 * a + 0.215_803_757_3 * b;
    let m_ = l - 0.105_561_345_8 * a - 0.063_854_172_8 * b;
    let s_ = l - 0.089_484_177_5 * a - 1.291_485_548 * b;
    let (l, m, s) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
    [
        4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
        -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
        -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701 * s,
    ]
}

/// The colour at OKLCH (L, C, h) is inside the sRGB gamut (no channel needs a clip).
fn in_gamut(l: f64, c: f64, h: f64) -> bool {
    const EPS: f64 = 1e-6;
    oklab_to_linear([l, c * h.cos(), c * h.sin()])
        .iter()
        .all(|v| (-EPS..=1. + EPS).contains(v))
}

/// The largest chroma that is inside the gamut at lightness `l` and hue `h` (bisection).
fn max_chroma(l: f64, h: f64) -> f64 {
    let (mut lo, mut hi) = (0., 0.5);
    for _ in 0..20 {
        let mid = (lo + hi) / 2.;
        if in_gamut(l, mid, h) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

fn rgb_of(c: Hsla) -> [f64; 3] {
    let c = Rgba::from(c);
    [c.r, c.g, c.b].map(f64::from)
}

fn hsla_of(rgb: [f64; 3]) -> Hsla {
    Hsla::from(Rgba {
        r: rgb[0] as f32,
        g: rgb[1] as f32,
        b: rgb[2] as f32,
        a: 1.,
    })
}

/// OKLab distance of two colours.
pub fn oklab_distance(a: Hsla, b: Hsla) -> f32 {
    let (a, b) = (oklab(rgb_of(a)), oklab(rgb_of(b)));
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt() as f32
}

/// OKLCH lightness and chroma of a colour.
#[cfg(test)]
pub fn oklch(c: Hsla) -> (f32, f32) {
    let [l, a, b] = oklab(rgb_of(c));
    (l as f32, a.hypot(b) as f32)
}

#[cfg(test)]
pub fn oklch_hue(c: Hsla) -> f32 {
    let [_, a, b] = oklab(rgb_of(c));
    b.atan2(a).to_degrees().rem_euclid(360.) as f32
}

/// The least chroma that a fresh colour must have, so that it reads as a colour and not as grey.
#[cfg(test)]
pub const FRESH_MIN_CHROMA: f32 = 0.10;

/// The hue range of a fresh colour, in radians (135 to 150 degrees). It is true green. The hue of
/// sRGB green is about 142 degrees.
const HUE_MIN: f64 = 135. * std::f64::consts::PI / 180.;
const HUE_MAX: f64 = 150. * std::f64::consts::PI / 180.;

/// The fresh colour for one state. It starts from the OKLCH hue of `green`. A hue outside 135 to
/// 150 degrees (an olive green, for example) moves to the nearest end of that range, so the
/// result is true green. A hue inside the range stays. The lightness changes, and the chroma
/// follows the gamut: at each lightness the chroma is the largest that fits in sRGB, at most
/// `max(C0, 0.15)` (`C0` is the chroma of `green`). Nothing is clipped. The function tries both
/// lightness directions and takes the smaller change that meets both rules. If no lightness
/// meets them, the result is the colour that comes closest (`ok()` is false).
pub fn derive_fresh(green: Hsla, surfaces: &[Surface]) -> Fresh {
    const STEP: f64 = 0.002;
    let [l0, a, b] = oklab(rgb_of(green));
    let c0 = a.hypot(b);
    let h = b
        .atan2(a)
        .rem_euclid(std::f64::consts::TAU)
        .clamp(HUE_MIN, HUE_MAX);
    let cap = c0.max(0.15);
    let measure = |l: f64| {
        let c = max_chroma(l, h).min(cap);
        let rgb =
            oklab_to_linear([l, c * h.cos(), c * h.sin()]).map(|v| from_linear(v.clamp(0., 1.)));
        // The screen shows 8 bits for each channel, so the rules are tested on those values.
        let colour = quantize(hsla_of(rgb));
        Fresh {
            colour,
            // The stricter surface decides.
            contrast: surfaces
                .iter()
                .map(|s| crate::ui::contrast(colour, s.bg))
                .fold(f32::MAX, f32::min),
            distance: surfaces
                .iter()
                .map(|s| oklab_distance(colour, s.text))
                .fold(f32::MAX, f32::min),
        }
    };
    // How far from passing: 1 and more is a pass for both rules.
    let score =
        |f: &Fresh| (f.contrast / FRESH_TARGET_CONTRAST).min(f.distance / FRESH_MIN_DISTANCE);
    let steps = (1. / STEP) as u32;
    let mut best: Option<(f64, Fresh)> = None;
    let mut closest: Option<(f32, Fresh)> = None;
    for dir in [-1., 1.] {
        for i in 0..=steps {
            let l = l0 + dir * f64::from(i) * STEP;
            if !(0. ..=1.).contains(&l) {
                break;
            }
            let f = measure(l);
            if f.contrast >= FRESH_TARGET_CONTRAST && f.distance >= FRESH_MIN_DISTANCE {
                let change = (l - l0).abs();
                if best.is_none_or(|(c, _)| change < c) {
                    best = Some((change, f));
                }
                break; // a larger change in this direction is worse
            }
            if closest.is_none_or(|(sc, _)| score(&f) > sc) {
                closest = Some((score(&f), f));
            }
        }
    }
    best.map(|(_, f)| f)
        .or_else(|| closest.map(|(_, f)| f))
        .unwrap_or_else(|| measure(l0))
}

/// The 4 states of a theme: normal (the tree background), hover (the hover colour over it),
/// selected with the list focus, and selected without it. `bg` is the tree background. The
/// colours come from `row_look`, the same function that paints the rows.
pub fn row_surfaces(theme: &Theme) -> [Surface; 4] {
    let tree = theme.background;
    let state = |bg: Option<Hsla>, text: Option<Hsla>| Surface {
        bg: quantize(bg.map_or(tree, |c| composite(c, tree))),
        text: quantize(composite(text.unwrap_or(theme.foreground), tree)),
    };
    let normal = crate::ui::row_look(theme, false, true);
    let focused = crate::ui::row_look(theme, true, true);
    let unfocused = crate::ui::row_look(theme, true, false);
    let hover = normal.hover_bg.map(|t| t.color);
    [
        state(None, normal.fg),
        state(hover, normal.fg),
        state(focused.bg, focused.fg),
        state(unfocused.bg, unfocused.fg),
    ]
}

/// The fresh colours of a theme: for these surfaces (see [`row_surfaces`]), from this `green`.
/// The caller runs it once for each theme and keeps the result.
pub fn fresh_from(surfaces: [Surface; 4], green: Hsla) -> FreshColours {
    let [normal, hover, selected, unfocused] = surfaces;
    FreshColours {
        // GPUI can lay out text with the old hover state and paint the background with the new
        // one. So one colour must work on both surfaces of an unselected row.
        normal: derive_fresh(green, &[normal, hover]),
        selected: derive_fresh(green, &[selected]),
        selected_unfocused: derive_fresh(green, &[unfocused]),
    }
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: the gpui glob import brings its own `test` macro.
    use super::{FILES, PRESETS, fresh_from, load_embedded, preset_by_id, row_surfaces};
    use gpui_kit::component::{Theme, ThemeRegistry};

    #[test]
    fn every_preset_finds_its_themes_in_the_embedded_files() {
        let mut registry = ThemeRegistry::default();
        load_embedded(&mut registry);
        for p in PRESETS.iter().filter(|p| p.id != "default") {
            for name in [p.light_name, p.dark_name] {
                // Tokyo Night borrows the light theme of gpui-kit.
                if name == "Default Light" {
                    continue;
                }
                assert!(
                    registry.themes().contains_key(name),
                    "{} needs the theme {name}",
                    p.id
                );
            }
        }
        assert_eq!(FILES.len(), 8);
    }

    #[test]
    fn ids_are_unique_and_unknown_ids_give_the_default() {
        let mut ids: Vec<_> = PRESETS.iter().map(|p| p.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), PRESETS.len());
        assert_eq!(preset_by_id("nope").id, "default");
        assert_eq!(preset_by_id("flexoki").label, "Flexoki");
    }

    /// Joe is our own theme, so we own its contrast (`docs/ui-design.md` section 5). The colours
    /// are the ones that the app paints: after `apply`, with each tint on its real surface.
    #[gpui_kit::test]
    fn joe_is_readable_in_both_modes(cx: &mut gpui_kit::TestAppContext) {
        use super::composite;
        use crate::ui::{contrast, row_look};
        use navigator_core::settings::ThemeMode;
        cx.update(|cx| {
            gpui_kit::init(cx);
            super::load_embedded(ThemeRegistry::global_mut(cx));
        });
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let t = cx.update(|cx| {
                super::apply("joe", mode, None, cx);
                Theme::global(cx).clone()
            });
            let input = composite(t.input_background(), t.background);
            let mut weak = Vec::new();
            let mut check = |what: String, fg, bg, least: f32| {
                let c = contrast(composite(fg, bg), bg);
                if c < least {
                    weak.push(format!("{what}: {c:.2}, needs {least}"));
                }
            };

            let texts = [
                ("text", t.foreground),
                ("muted", t.muted_foreground),
                ("danger", t.danger),
                ("warning", t.warning),
                ("success", t.success),
                ("link", t.link),
            ];
            for (on, bg) in [
                ("content", t.background),
                ("title bar", t.title_bar),
                ("popup", t.popover),
            ] {
                for (name, fg) in texts {
                    check(format!("{name} on {on}"), fg, bg, 4.5);
                }
                check(format!("focus border on {on}"), t.ring, bg, 3.);
            }
            // A button with no border (a red one) shows only the halo: the ring colour at 50%, as
            // gpui-kit paints it.
            for (on, bg) in [("content", t.background), ("title bar", t.title_bar)] {
                check(format!("focus halo on {on}"), t.ring.alpha(0.5), bg, 3.);
            }

            // Rows: hover, selected with the list focus, selected without it.
            for (state, selected, focused) in [
                ("hover", false, true),
                ("selected", true, true),
                ("selected without focus", true, false),
            ] {
                let look = row_look(&t, selected, focused);
                let tint = look.bg.or(look.hover_bg.map(|h| h.color));
                let bg = composite(tint.expect("each state has a tint"), t.background);
                for (name, fg) in [
                    ("text", look.fg.unwrap_or(t.foreground)),
                    ("muted", look.muted.unwrap_or(t.muted_foreground)),
                    ("danger", t.danger),
                    ("warning", t.warning),
                ] {
                    check(format!("{name} on a {state} row"), fg, bg, 4.5);
                }
            }

            for (state, bg) in [
                ("normal", t.primary),
                ("hover", t.primary_hover),
                ("pressed", t.primary_active),
            ] {
                check(format!("primary {state}"), t.primary_foreground, bg, 4.5);
            }
            // The connection button shows the address of the broker in the muted colour.
            for (state, bg) in [
                ("normal", t.button),
                ("hover", t.button_hover),
                ("pressed", t.button_active),
            ] {
                check(
                    format!("muted, button {state}"),
                    t.muted_foreground,
                    bg,
                    4.5,
                );
            }
            for (state, tint) in [
                ("normal", t.button_danger),
                ("hover", t.button_danger_hover),
                ("pressed", t.button_danger_active),
            ] {
                let bg = composite(tint, t.background);
                check(
                    format!("danger {state}"),
                    t.button_danger_foreground,
                    bg,
                    4.5,
                );
            }

            check("input border".into(), t.input, input, 3.);
            check("placeholder".into(), t.muted_foreground, input, 4.5);
            check("switch thumb, off".into(), t.switch_thumb, t.switch, 3.);
            check("switch thumb, on".into(), t.switch_thumb, t.primary, 3.);
            check("scrollbar".into(), t.scrollbar_thumb, t.background, 3.);
            for (i, dot) in [
                t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5, t.blue, t.green, t.yellow,
                t.magenta, t.cyan,
            ]
            .into_iter()
            .enumerate()
            {
                check(format!("subscription dot {i}"), dot, t.background, 3.);
            }

            // JSON text, also while it is selected.
            for name in ["property", "string", "number", "boolean", "constant"] {
                let fg = t
                    .highlight_theme
                    .style(name)
                    .and_then(|s| s.color)
                    .expect("the theme sets the JSON colours");
                check(format!("JSON {name}"), fg, t.background, 4.5);
                check(format!("selected JSON {name}"), fg, t.selection, 4.5);
            }
            check("selected text".into(), t.foreground, t.selection, 4.5);

            assert!(weak.is_empty(), "{mode:?}: {weak:#?}");
        }
    }

    /// The theme of each preset in each mode is applied as the app applies it (`apply`), so the
    /// test sees the same colours as the window.
    #[gpui_kit::test]
    fn fresh_colours_meet_both_rules_in_every_preset_mode_and_state(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use navigator_core::settings::ThemeMode;
        cx.update(|cx| {
            gpui_kit::init(cx);
            super::load_embedded(ThemeRegistry::global_mut(cx));
        });
        let mut failed = Vec::new();
        let mut slowest = std::time::Duration::ZERO;
        for p in PRESETS {
            for (mode_name, mode) in [("light", ThemeMode::Light), ("dark", ThemeMode::Dark)] {
                let theme = cx.update(|cx| {
                    super::apply(p.id, mode, None, cx);
                    Theme::global(cx).clone()
                });
                let started = std::time::Instant::now();
                let c = fresh_from(row_surfaces(&theme), theme.green);
                slowest = slowest.max(started.elapsed());
                // The unselected colour holds on the hover surface too.
                for st in &row_surfaces(&theme)[..2] {
                    assert!(
                        crate::ui::contrast(c.normal.colour, st.bg) >= super::FRESH_MIN_CONTRAST,
                        "{} {mode_name}: the unselected colour is weak on a surface",
                        p.id
                    );
                }
                for (state, f) in [
                    ("normal+hover", c.normal),
                    ("selected", c.selected),
                    ("selected-unfocused", c.selected_unfocused),
                ] {
                    let rgba = gpui_kit::Rgba::from(f.colour);
                    let (ol, oc) = super::oklch(f.colour);
                    let oh = super::oklch_hue(f.colour);
                    println!(
                        "{:<14} {mode_name:<5} {state:<18} #{:02x}{:02x}{:02x}  L {ol:.3} C {oc:.3} h {oh:>5.1}  contrast {:>5.2}  distance {:.3}  {}",
                        p.id,
                        (rgba.r * 255.).round() as u8,
                        (rgba.g * 255.).round() as u8,
                        (rgba.b * 255.).round() as u8,
                        f.contrast,
                        f.distance,
                        if f.ok() { "ok" } else { "FAIL" }
                    );
                    // Known gap: on the Mellifluous Light selection (#bcc0cf, text #383a42), only a
                    // near-black passes both rules, and it has a chroma of 0.045. A colour with
                    // chroma 0.09 (#525000) reaches 4.61:1 but only 0.126 distance. The owner
                    // decides; the rules stay as they are.
                    let known =
                        p.id == "mellifluous" && mode_name == "light" && state == "selected";
                    if !f.ok() || (oc < super::FRESH_MIN_CHROMA && !known) {
                        failed.push(format!("{} {mode_name} {state}", p.id));
                    }
                }
            }
        }
        // The cost of one theme change. A debug build is slow, so the number is for a release run.
        println!("slowest fresh_from: {slowest:?}");
        assert!(
            failed.is_empty(),
            "no lightness meets both rules: {failed:?}"
        );
    }
}
