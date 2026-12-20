//! Design tokens (colors, radii, fonts) and egui style setup.
//!
//! The one bold idea: a session's state is a color shared by the sidebar row,
//! the header chip and the chat's "working" line (see [`status_color`]).

use std::sync::{LazyLock, RwLock};

use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, RichText, Stroke,
};
use serde::{Deserialize, Serialize};

use crate::state::{PendingReason, SessionStatus};

/// Serde helper: `Color32` as `"#RRGGBB"` (opaque) or `"#RRGGBBAA"`
/// (components stored premultiplied, as in `Color32`, so round trips are lossless).
mod hex_color {
    use egui::Color32;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn to_hex(c: Color32) -> String {
        let [r, g, b, a] = c.to_array();
        if a == 255 {
            format!("#{r:02X}{g:02X}{b:02X}")
        } else {
            format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
        }
    }

    pub fn from_hex(s: &str) -> Option<Color32> {
        let h = s.strip_prefix('#')?;
        if !h.is_ascii() || (h.len() != 6 && h.len() != 8) {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
        let a = if h.len() == 8 { byte(6)? } else { 255 };
        Some(Color32::from_rgba_premultiplied(
            byte(0)?,
            byte(2)?,
            byte(4)?,
            a,
        ))
    }

    pub fn serialize<S: Serializer>(c: &Color32, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&to_hex(*c))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Color32, D::Error> {
        let s = String::deserialize(d)?;
        from_hex(&s).ok_or_else(|| serde::de::Error::custom(format!("invalid color: {s}")))
    }
}

/// Every color token of the UI, plus whether the base is dark or light.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Palette {
    /// Dark base (`Visuals::dark`, dark syntax theme) or light.
    pub dark: bool,
    /// Central area.
    #[serde(with = "hex_color")]
    pub bg: Color32,
    /// Side/bottom panels and header.
    #[serde(with = "hex_color")]
    pub surface: Color32,
    /// User messages, cards, inputs.
    #[serde(with = "hex_color")]
    pub raised: Color32,
    /// 1 px borders.
    #[serde(with = "hex_color")]
    pub line: Color32,
    /// Prompt border while focused.
    #[serde(with = "hex_color")]
    pub line_focus: Color32,
    #[serde(with = "hex_color")]
    pub text: Color32,
    /// Dim gray for metadata.
    #[serde(with = "hex_color")]
    pub muted: Color32,
    /// Brand color (icon, selection, focus). Also the "working" state.
    #[serde(with = "hex_color")]
    pub accent: Color32,
    /// Needs permission; also auto mode.
    #[serde(with = "hex_color")]
    pub amber: Color32,
    /// Waiting for your message.
    #[serde(with = "hex_color")]
    pub blue: Color32,
    #[serde(with = "hex_color")]
    pub red: Color32,
    /// Tool call OK / diff additions.
    #[serde(with = "hex_color")]
    pub ok: Color32,
    /// Plan mode.
    #[serde(with = "hex_color")]
    pub teal: Color32,
    /// Bash (`!`) mode.
    #[serde(with = "hex_color")]
    pub pink: Color32,
    /// Accept-edits mode.
    #[serde(with = "hex_color")]
    pub purple: Color32,
    /// Background of added diff lines.
    #[serde(with = "hex_color")]
    pub diff_add_bg: Color32,
    /// Background of removed diff lines.
    #[serde(with = "hex_color")]
    pub diff_del_bg: Color32,
}

/// A user-defined palette, stored in the settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomTheme {
    pub name: String,
    pub palette: Palette,
    /// Preset this theme was derived from (target of "Reset"); `None` = Dark.
    #[serde(default)]
    pub base: Option<String>,
}

/// `#RRGGBB` / `#RRGGBBAA` text of a color (for display).
pub fn color_hex(c: Color32) -> String {
    hex_color::to_hex(c)
}

/// Parses `#RRGGBB` or `#RRGGBBAA` (surrounding spaces allowed).
pub fn parse_hex(s: &str) -> Option<Color32> {
    hex_color::from_hex(s.trim())
}

pub fn is_preset(name: &str) -> bool {
    presets().iter().any(|(n, _)| *n == name)
}

fn name_taken(name: &str, custom: &[CustomTheme]) -> bool {
    is_preset(name) || custom.iter().any(|c| c.name == name)
}

/// `want` if free, else `want 2`, `want 3`...
pub fn unique_theme_name(want: &str, custom: &[CustomTheme]) -> String {
    if !name_taken(want, custom) {
        return want.to_owned();
    }
    (2..)
        .map(|n| format!("{want} {n}"))
        .find(|n| !name_taken(n, custom))
        .expect("an unused suffix exists")
}

/// Adds a custom theme named after `hint` (made unique) with `palette`,
/// derived from the theme `source`. Returns its name.
pub fn add_custom(
    custom: &mut Vec<CustomTheme>,
    source: &str,
    hint: &str,
    palette: Palette,
) -> String {
    let base = match custom.iter().find(|c| c.name == source) {
        Some(c) => c.base.clone(),
        None => is_preset(source).then(|| source.to_owned()),
    };
    let name = unique_theme_name(hint, custom);
    custom.push(CustomTheme {
        name: name.clone(),
        palette,
        base,
    });
    name
}

/// Removes a custom theme; if it was the active one, the active theme becomes Dark.
pub fn delete_custom(custom: &mut Vec<CustomTheme>, active: &mut String, name: &str) {
    custom.retain(|c| c.name != name);
    if active == name {
        *active = DEFAULT_THEME.to_owned();
    }
}

/// Renames a custom theme (keeping the active theme in sync). Returns the new
/// name, or `None` if it is empty or already used by another theme.
pub fn rename_custom(
    custom: &mut [CustomTheme],
    active: &mut String,
    old: &str,
    new: &str,
) -> Option<String> {
    let new = new.trim();
    if new.is_empty() || (new != old && name_taken(new, custom)) {
        return None;
    }
    let c = custom.iter_mut().find(|c| c.name == old)?;
    c.name = new.to_owned();
    if active == old {
        *active = new.to_owned();
    }
    Some(new.to_owned())
}

/// Palette a custom theme goes back to on "Reset": its base preset, else Dark.
pub fn reset_palette(c: &CustomTheme) -> Palette {
    c.base
        .as_deref()
        .map(|b| resolve_theme(b, &[]))
        .unwrap_or_else(Palette::dark_base)
}

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

impl Palette {
    /// Sets the two diff backgrounds as tints of `ok` and `red`.
    fn with_diff_tints(mut self) -> Palette {
        self.diff_add_bg = tint(self.ok, 40);
        self.diff_del_bg = tint(self.red, 40);
        self
    }

    fn dark_base() -> Palette {
        Palette {
            dark: true,
            bg: rgb(0x141413),
            surface: rgb(0x1B1B1A),
            raised: rgb(0x242422),
            line: rgb(0x444442),
            line_focus: rgb(0x7A7A76),
            text: rgb(0xE8E6E3),
            muted: rgb(0x999999),
            accent: rgb(0xD77757),
            amber: rgb(0xE3A64A),
            blue: rgb(0x6FA3D8),
            red: rgb(0xFF6B80),
            ok: rgb(0x4EBA65),
            teal: rgb(0x48968C),
            pink: rgb(0xFD5DB1),
            purple: rgb(0xAF87FF),
            diff_add_bg: Color32::TRANSPARENT,
            diff_del_bg: Color32::TRANSPARENT,
        }
        .with_diff_tints()
    }

    fn dark_soft() -> Palette {
        Palette {
            bg: rgb(0x262624),
            surface: rgb(0x1F1E1D),
            raised: rgb(0x30302E),
            line: rgb(0x4A4945),
            text: rgb(0xF5F4EF),
            muted: rgb(0xA3A29C),
            ..Palette::dark_base()
        }
    }

    fn light_base() -> Palette {
        Palette {
            dark: false,
            bg: rgb(0xFAF9F5),
            surface: rgb(0xF0EEE6),
            raised: rgb(0xFFFFFF),
            line: rgb(0xD6D3C9),
            line_focus: rgb(0x8F8D85),
            text: rgb(0x1F1E1D),
            muted: rgb(0x6B6A65),
            accent: rgb(0xC96442),
            amber: rgb(0xB7791F),
            blue: rgb(0x2F6DB5),
            red: rgb(0xC62F45),
            ok: rgb(0x2E8B47),
            teal: rgb(0x2A7A70),
            pink: rgb(0xC2327F),
            purple: rgb(0x7A55D6),
            diff_add_bg: Color32::TRANSPARENT,
            diff_del_bg: Color32::TRANSPARENT,
        }
        .with_diff_tints()
    }

    /// Dark with blue (ok) and orange (red) instead of green and red.
    fn dark_daltonized() -> Palette {
        Palette {
            ok: rgb(0x3D9CE8),
            red: rgb(0xFF9E42),
            ..Palette::dark_base()
        }
        .with_diff_tints()
    }

    fn light_daltonized() -> Palette {
        Palette {
            ok: rgb(0x1F6FC2),
            red: rgb(0xC25E00),
            ..Palette::light_base()
        }
        .with_diff_tints()
    }
}

/// Built-in palettes, in menu order. The first one is the default.
pub fn presets() -> Vec<(&'static str, Palette)> {
    vec![
        ("Dark", Palette::dark_base()),
        ("Dark Soft", Palette::dark_soft()),
        ("Light", Palette::light_base()),
        ("Dark daltonized", Palette::dark_daltonized()),
        ("Light daltonized", Palette::light_daltonized()),
    ]
}

/// Name of the default theme.
pub const DEFAULT_THEME: &str = "Dark";

/// Palette for a theme name: custom themes first, then presets, else Dark.
pub fn resolve_theme(name: &str, custom: &[CustomTheme]) -> Palette {
    if let Some(c) = custom.iter().find(|c| c.name == name) {
        return c.palette;
    }
    presets()
        .into_iter()
        .find(|(n, _)| *n == name)
        .map(|(_, p)| p)
        .unwrap_or_else(Palette::dark_base)
}

static PALETTE: LazyLock<RwLock<Palette>> = LazyLock::new(|| RwLock::new(Palette::dark_base()));

/// Current palette (cheap copy).
pub fn palette() -> Palette {
    *PALETTE.read().unwrap_or_else(|e| e.into_inner())
}

/// Replaces the current palette and re-applies the egui style.
pub fn set_palette(ctx: &egui::Context, p: Palette) {
    *PALETTE.write().unwrap_or_else(|e| e.into_inner()) = p;
    apply_style(ctx);
}

macro_rules! token_fns {
    ($($name:ident),* $(,)?) => {
        $(
            #[doc = concat!("Current `", stringify!($name), "` color.")]
            pub fn $name() -> Color32 {
                palette().$name
            }
        )*
    };
}

// `muted` is already the small-text helper below, so the color is `muted_color`.
token_fns!(
    bg,
    surface,
    raised,
    line,
    line_focus,
    text,
    accent,
    amber,
    blue,
    red,
    ok,
    teal,
    pink,
    purple,
    diff_add_bg,
    diff_del_bg,
);

/// Dim gray for metadata (current palette).
pub fn muted_color() -> Color32 {
    palette().muted
}

/// Mix of two colors (`t` = 0 gives `a`, 1 gives `b`).
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

// -- radii (small, terminal-like) ---------------------------------------------
pub const R_CARD: u8 = 4;
pub const R_CHIP: u8 = 255;
pub const R_BUBBLE: u8 = 4;
pub const R_BUTTON: u8 = 3;

/// Family used for semibold text.
pub fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Semibold text (titles, group names).
pub fn semibold(text: impl Into<String>) -> RichText {
    RichText::new(text).family(semibold_family())
}

/// Section title (18 px semibold).
pub fn title(text: impl Into<String>) -> RichText {
    RichText::new(text)
        .family(semibold_family())
        .size(18.0)
        .color(palette().text)
}

/// Muted small text.
pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).small().color(muted_color())
}

/// Color of a session status.
pub fn status_color(status: &SessionStatus) -> Color32 {
    match status {
        SessionStatus::Starting | SessionStatus::Running => accent(),
        SessionStatus::Pending(PendingReason::Permission) => amber(),
        SessionStatus::Pending(PendingReason::AwaitingInput) => blue(),
        SessionStatus::Finished { error: Some(_) } => red(),
        SessionStatus::Finished { error: None } => muted_color(),
        SessionStatus::Background => teal(),
    }
}

/// Label of a session status.
pub fn status_label(status: &SessionStatus) -> &'static str {
    match status {
        SessionStatus::Starting => "Starting",
        SessionStatus::Running => "Working",
        SessionStatus::Pending(PendingReason::Permission) => "Needs permission",
        SessionStatus::Pending(PendingReason::AwaitingInput) => "Waiting for your message",
        SessionStatus::Finished { error: Some(_) } => "Error",
        SessionStatus::Finished { error: None } => "Finished",
        SessionStatus::Background => "Background",
    }
}

/// Dark tint of a color, for chip/card backgrounds.
pub fn tint(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

/// Lucida Console from the Windows fonts folder, if present.
fn system_console_font() -> Option<Vec<u8>> {
    let windir = std::env::var_os("WINDIR")?;
    std::fs::read(
        std::path::Path::new(&windir)
            .join("Fonts")
            .join("lucon.ttf"),
    )
    .ok()
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, bytes: &'static [u8]| {
        fonts
            .font_data
            .insert(name.to_owned(), FontData::from_static(bytes).into());
    };
    add(
        "plex-sans",
        include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf"),
    );
    add(
        "plex-sans-semibold",
        include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf"),
    );
    add(
        "plex-mono",
        include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf"),
    );
    // Plex first, egui's bundled fonts stay as fallback for missing glyphs.
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "plex-sans".to_owned());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "plex-mono".to_owned());
    // Terminal look: the default (proportional) family is Plex Mono; Plex Sans
    // stays as a fallback for missing glyphs.
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "plex-mono".to_owned());
    // Same face as the Git Bash console (mintty's default font, Lucida
    // Console). It ships with Windows and is not redistributable, so it is read
    // from the system at runtime; Plex Mono stays as fallback (other systems,
    // glyphs it lacks such as ● ⎿ ✻).
    if let Some(bytes) = system_console_font() {
        fonts
            .font_data
            .insert("console".to_owned(), FontData::from_owned(bytes).into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .insert(0, "console".to_owned());
        }
    }
    let mut semi = vec!["plex-sans-semibold".to_owned()];
    semi.extend(
        fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default(),
    );
    fonts.families.insert(semibold_family(), semi);
    ctx.set_fonts(fonts);
}

/// Installs fonts, visuals and text styles.
pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    apply_style(ctx);
}

/// Installs visuals and text styles from the current palette (no fonts, so it
/// is cheap enough to run on every color edit).
fn apply_style(ctx: &egui::Context) {
    let p = palette();
    let mut v = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = p.bg;
    v.window_fill = p.raised;
    v.window_stroke = Stroke::new(1.0, p.line);
    v.extreme_bg_color = p.bg;
    v.faint_bg_color = p.surface;
    v.widgets.noninteractive.fg_stroke.color = p.text;
    v.widgets.inactive.fg_stroke.color = p.text;
    v.selection.bg_fill = tint(p.accent, 90);
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.hyperlink_color = p.accent;
    let r = CornerRadius::same(R_BUTTON);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.weak_bg_fill = p.raised;
    v.widgets.inactive.bg_fill = p.raised;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.line);
    v.widgets.inactive.corner_radius = r;
    let hover = mix(p.raised, p.text, 0.05);
    v.widgets.hovered.weak_bg_fill = hover;
    v.widgets.hovered.bg_fill = hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.muted);
    v.widgets.hovered.corner_radius = r;
    let pressed = mix(p.raised, p.text, 0.10);
    v.widgets.active.weak_bg_fill = pressed;
    v.widgets.active.bg_fill = pressed;
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.active.corner_radius = r;
    v.widgets.open.corner_radius = r;
    ctx.set_visuals(v);

    ctx.all_styles_mut(|s| {
        use egui::TextStyle;
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(13.5));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(13.5));
        s.text_styles
            .insert(TextStyle::Heading, FontId::new(18.0, semibold_family()));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::monospace(13.0));
        s.text_styles
            .insert(TextStyle::Small, FontId::proportional(11.5));
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_serde_round_trip_uses_hex() {
        for (_, p) in presets() {
            let json = serde_json::to_string(&p).unwrap();
            let back: Palette = serde_json::from_str(&json).unwrap();
            assert_eq!(p, back);
            assert_eq!(json, serde_json::to_string(&back).unwrap());
        }
        let json = serde_json::to_value(Palette::dark_base()).unwrap();
        assert_eq!(json["bg"], "#141413");
        // Translucent colors keep their premultiplied components.
        assert_eq!(json["diff_add_bg"].as_str().unwrap().len(), 9);
    }

    #[test]
    fn custom_from_preset_gets_unique_names() {
        let mut custom = Vec::new();
        let a = add_custom(&mut custom, "Dark", "Dark (custom)", Palette::dark_base());
        let b = add_custom(&mut custom, "Dark", "Dark (custom)", Palette::dark_base());
        assert_eq!(a, "Dark (custom)");
        assert_eq!(b, "Dark (custom) 2");
        assert_eq!(custom[1].base.as_deref(), Some("Dark"));
        // A copy of a custom theme keeps its base preset.
        let c = add_custom(&mut custom, &a, "Copy", Palette::light_base());
        assert_eq!(c, "Copy");
        assert_eq!(custom[2].base.as_deref(), Some("Dark"));
        // A preset name is never reused.
        assert_eq!(unique_theme_name("Light", &custom), "Light 2");
    }

    #[test]
    fn deleting_the_active_theme_falls_back_to_dark() {
        let mut custom = Vec::new();
        let n = add_custom(&mut custom, "Light", "Mine", Palette::light_base());
        let mut active = n.clone();
        delete_custom(&mut custom, &mut active, &n);
        assert!(custom.is_empty());
        assert_eq!(active, "Dark");
        // Deleting another theme keeps the active one.
        let n = add_custom(&mut custom, "Light", "Mine", Palette::light_base());
        let mut active = "Light".to_owned();
        delete_custom(&mut custom, &mut active, &n);
        assert_eq!(active, "Light");
    }

    #[test]
    fn rename_and_reset() {
        let mut custom = Vec::new();
        let n = add_custom(&mut custom, "Light", "Mine", Palette::dark_base());
        let mut active = n.clone();
        assert_eq!(rename_custom(&mut custom, &mut active, &n, "  "), None);
        assert_eq!(rename_custom(&mut custom, &mut active, &n, "Dark"), None);
        assert_eq!(
            rename_custom(&mut custom, &mut active, &n, "Renamed").as_deref(),
            Some("Renamed")
        );
        assert_eq!(active, "Renamed");
        assert_eq!(reset_palette(&custom[0]), Palette::light_base());
        custom[0].base = None;
        assert_eq!(reset_palette(&custom[0]), Palette::dark_base());
    }

    #[test]
    fn parse_hex_accepts_both_forms_and_round_trips() {
        assert_eq!(parse_hex(" #112233 "), Some(rgb(0x112233)));
        let c = parse_hex("#11223344").unwrap();
        assert_eq!(color_hex(c), "#11223344");
        assert_eq!(parse_hex("#12"), None);
        assert_eq!(parse_hex("#12345g"), None);
        assert_eq!(parse_hex(""), None);
    }

    #[test]
    fn invalid_hex_is_rejected() {
        assert!(hex_color::from_hex("141413").is_none());
        assert!(hex_color::from_hex("#12345").is_none());
        assert!(hex_color::from_hex("#GG0000").is_none());
        assert!(hex_color::from_hex("#112233").is_some());
    }

    #[test]
    fn resolve_theme_order_and_fallback() {
        let mut mine = Palette::light_base();
        mine.accent = rgb(0x123456);
        let custom = vec![
            CustomTheme {
                name: "Mine".into(),
                palette: mine,
                base: None,
            },
            CustomTheme {
                name: "Dark".into(),
                palette: mine,
                base: None,
            },
        ];
        assert_eq!(resolve_theme("Mine", &custom), mine);
        // Custom wins over a preset with the same name.
        assert_eq!(resolve_theme("Dark", &custom), mine);
        assert_eq!(resolve_theme("Light", &[]), Palette::light_base());
        assert_eq!(resolve_theme("Missing", &[]), Palette::dark_base());
        assert!(!resolve_theme("Light daltonized", &[]).dark);
    }
}
