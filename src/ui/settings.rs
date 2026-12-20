//! Settings window: General (CLI `/config`-style options stored in the CLI's
//! `settings.json`) and Theme (palette presets and editor).

use egui::color_picker::{Alpha, color_edit_button_srgba};
use egui::{Color32, ComboBox, Context, Frame, Grid, Margin, RichText, Ui, vec2};
use serde_json::{Value, json};

use super::theme::{self, Palette, color_hex, muted_color, presets, red, text};
use super::{DeckApp, MODES};
use crate::cli_settings::{self, CliSettings};

/// Tab of the Settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Theme,
}

/// Options of the CLI's settings that the deck itself honors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliOptions {
    /// Desktop toasts and taskbar attention (`preferredNotifChannel`).
    pub notifications: bool,
    /// Show the per-turn summary line (`showTurnDuration`).
    pub show_turn_duration: bool,
    /// Apply `.gitignore` in the `@` file index (`respectGitignore`).
    pub respect_gitignore: bool,
}

impl Default for CliOptions {
    fn default() -> Self {
        CliOptions {
            notifications: true,
            show_turn_duration: true,
            respect_gitignore: true,
        }
    }
}

impl CliOptions {
    pub fn from_cli(cli: &CliSettings) -> CliOptions {
        CliOptions {
            notifications: cli.get_str("preferredNotifChannel") != Some("notifications_disabled"),
            show_turn_duration: cli.get_bool("showTurnDuration").unwrap_or(true),
            respect_gitignore: cli.get_bool("respectGitignore").unwrap_or(true),
        }
    }
}

/// Initial `(model, mode)` for new conversations: the CLI's `model` and
/// `permissions.defaultMode` win over the deck's own values (an unknown mode is ignored).
pub fn startup_model_mode(cli: &CliSettings, model: &str, mode: &str) -> (String, String) {
    let m = cli
        .get_str("model")
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(model);
    let d = cli
        .get_str("permissions.defaultMode")
        .filter(|d| MODES.iter().any(|(v, _)| v == d))
        .unwrap_or(mode);
    (m.to_owned(), d.to_owned())
}

/// UI-only state of the window.
#[derive(Default)]
pub struct SettingsUi {
    cli: Option<CliSettings>,
    error: Option<String>,
    /// The model combo is on "custom" (free text).
    model_custom: bool,
    model_text: String,
    language: String,
    output_style: String,
    /// Inline rename buffer of the selected custom theme.
    rename: Option<String>,
}

impl SettingsUi {
    fn reload(&mut self) {
        self.rename = None;
        let Some(path) = cli_settings::default_path() else {
            self.cli = None;
            self.error = Some("Home directory not found.".into());
            return;
        };
        match CliSettings::load(path) {
            Ok(cli) => {
                let model = cli.get_str("model").unwrap_or("");
                self.model_custom = !model.is_empty() && !MODEL_ALIASES.contains(&model);
                self.model_text = model.to_owned();
                self.language = cli.get_str("language").unwrap_or("").to_owned();
                self.output_style = cli.get_str("outputStyle").unwrap_or("").to_owned();
                self.cli = Some(cli);
                self.error = None;
            }
            Err(e) => {
                self.cli = None;
                self.error = Some(e.to_string());
            }
        }
    }

    fn bool_of(&self, key: &str, default: bool) -> bool {
        self.cli
            .as_ref()
            .and_then(|c| c.get_bool(key))
            .unwrap_or(default)
    }

    fn str_of(&self, key: &str) -> String {
        self.cli
            .as_ref()
            .and_then(|c| c.get_str(key))
            .unwrap_or("")
            .to_owned()
    }

    /// Sets (or removes) a key and writes the file. False if it failed; the
    /// error is then shown in the window.
    fn save(&mut self, key: &str, value: Option<Value>) -> bool {
        let Some(cli) = self.cli.as_mut() else {
            return false;
        };
        cli.set(key, value);
        match cli.save() {
            Ok(()) => {
                self.error = None;
                true
            }
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }
}

const MODEL_ALIASES: [&str; 3] = ["opus", "sonnet", "haiku"];
const OUTPUT_STYLES: [&str; 3] = ["default", "Explanatory", "Learning"];

impl DeckApp {
    /// Startup: model, mode and the options the deck honors come from the CLI settings.
    pub(super) fn load_cli_settings(&mut self) {
        let Some(path) = cli_settings::default_path() else {
            return;
        };
        let Ok(cli) = CliSettings::load(path) else {
            return;
        };
        let (model, mode) = startup_model_mode(&cli, &self.settings.model, &self.settings.mode);
        self.settings.model = model;
        self.settings.mode = mode;
        self.cli_opts = CliOptions::from_cli(&cli);
        if let Some(v) = cli.get_bool("verbose") {
            self.state.verbose_transcript = v;
        }
    }

    pub(super) fn open_settings(&mut self, tab: SettingsTab) {
        self.settings_open = Some(tab);
        self.settings_ui.reload();
    }
}

/// Draws the Settings window when open.
pub fn show(ctx: &Context, app: &mut DeckApp) {
    let Some(mut tab) = app.settings_open else {
        return;
    };
    let mut st = std::mem::take(&mut app.settings_ui);
    let resp = egui::Modal::new(egui::Id::NULL.with("settings_modal")).show(ctx, |ui| {
        ui.set_min_size(vec2(560.0, 480.0));
        ui.set_max_width(560.0);
        let mut close = false;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut tab, SettingsTab::General, "General");
            ui.selectable_value(&mut tab, SettingsTab::Theme, "Theme");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("Close").clicked();
            });
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .max_height(420.0)
            .auto_shrink([false, false])
            .show(ui, |ui| match tab {
                SettingsTab::General => general_tab(ui, app, &mut st),
                SettingsTab::Theme => theme_tab(ui, ctx, app, &mut st),
            });
        close
    });
    if resp.inner || resp.should_close() {
        app.settings_open = None;
    } else {
        app.settings_open = Some(tab);
    }
    app.settings_ui = st;
}

// -- General ------------------------------------------------------------------

fn toggle(ui: &mut Ui, st: &mut SettingsUi, label: &str, key: &str, default: bool) -> Option<bool> {
    ui.label(label);
    let mut v = st.bool_of(key, default);
    let changed = ui.checkbox(&mut v, "").changed();
    ui.end_row();
    (changed && st.save(key, Some(json!(v)))).then_some(v)
}

fn general_tab(ui: &mut Ui, app: &mut DeckApp, st: &mut SettingsUi) {
    if let Some(e) = &st.error {
        ui.colored_label(red(), e);
    }
    if st.cli.is_none() {
        return;
    }
    Grid::new("general_grid")
        .num_columns(2)
        .spacing([24.0, 10.0])
        .show(ui, |ui| {
            // Model
            ui.label("Model");
            ui.horizontal(|ui| {
                let cur = st.str_of("model");
                let custom = st.model_custom;
                let shown = if custom {
                    "custom"
                } else if cur.is_empty() {
                    "default"
                } else {
                    cur.as_str()
                };
                ComboBox::from_id_salt("cfg_model")
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(!custom && cur.is_empty(), "default")
                            .clicked()
                        {
                            st.model_custom = false;
                            st.model_text.clear();
                            st.save("model", None);
                        }
                        for m in MODEL_ALIASES {
                            if ui.selectable_label(!custom && cur == m, m).clicked() {
                                st.model_custom = false;
                                st.model_text = m.to_owned();
                                if st.save("model", Some(json!(m))) {
                                    app.settings.model = m.to_owned();
                                }
                            }
                        }
                        if ui.selectable_label(custom, "custom").clicked() {
                            st.model_custom = true;
                        }
                    });
                if st.model_custom {
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut st.model_text)
                            .desired_width(160.0)
                            .hint_text("model id"),
                    );
                    let v = st.model_text.trim().to_owned();
                    if r.lost_focus()
                        && !v.is_empty()
                        && v != cur
                        && st.save("model", Some(json!(v)))
                    {
                        app.settings.model = v;
                    }
                }
            });
            ui.end_row();

            // Default permission mode
            ui.label("Default permission mode");
            let cur = match st.str_of("permissions.defaultMode") {
                m if m.is_empty() => "default".to_owned(),
                m => m,
            };
            ComboBox::from_id_salt("cfg_mode")
                .selected_text(super::mode_label(&cur))
                .show_ui(ui, |ui| {
                    for (v, label) in MODES {
                        if ui.selectable_label(cur == v, label).clicked()
                            && st.save("permissions.defaultMode", Some(json!(v)))
                        {
                            app.settings.mode = v.to_owned();
                        }
                    }
                });
            ui.end_row();

            toggle(ui, st, "Thinking mode", "alwaysThinkingEnabled", false);
            toggle(ui, st, "Auto-compact", "autoCompactEnabled", true);
            if let Some(v) = toggle(ui, st, "Verbose output", "verbose", false) {
                app.state.verbose_transcript = v;
            }
            if let Some(v) = toggle(
                ui,
                st,
                "Respect .gitignore in file picker",
                "respectGitignore",
                true,
            ) {
                app.cli_opts.respect_gitignore = v;
                // The `@` index is rebuilt with the new rule.
                app.file_cache.clear();
            }
            if let Some(v) = toggle(ui, st, "Show turn duration", "showTurnDuration", true) {
                app.cli_opts.show_turn_duration = v;
            }

            // Notifications
            ui.label("Notifications");
            let cur = match st.str_of("preferredNotifChannel") {
                m if m.is_empty() => "auto".to_owned(),
                m => m,
            };
            ComboBox::from_id_salt("cfg_notif")
                .selected_text(cur.as_str())
                .show_ui(ui, |ui| {
                    for v in ["auto", "notifications_disabled"] {
                        if ui.selectable_label(cur == v, v).clicked()
                            && st.save("preferredNotifChannel", Some(json!(v)))
                        {
                            app.cli_opts.notifications = v != "notifications_disabled";
                        }
                    }
                });
            ui.end_row();

            // Language
            ui.label("Language");
            let r = ui.add(
                egui::TextEdit::singleline(&mut st.language)
                    .desired_width(160.0)
                    .hint_text("e.g. Spanish"),
            );
            if r.lost_focus() {
                let v = st.language.trim().to_owned();
                if v != st.str_of("language") {
                    st.save("language", (!v.is_empty()).then(|| json!(v)));
                }
            }
            ui.end_row();

            // Output style
            ui.label("Output style");
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut st.output_style)
                        .desired_width(140.0)
                        .hint_text("default"),
                );
                let mut commit = r.lost_focus();
                ui.menu_button("▾", |ui| {
                    for s in OUTPUT_STYLES {
                        if ui.button(s).clicked() {
                            st.output_style = s.to_owned();
                            commit = true;
                            ui.close();
                        }
                    }
                });
                let v = st.output_style.trim().to_owned();
                if commit && !v.is_empty() && v != st.str_of("outputStyle") {
                    st.save("outputStyle", Some(json!(v)));
                }
            });
            ui.end_row();
        });
    ui.add_space(12.0);
    ui.label(theme::muted(
        "Saved to ~/.claude/settings.json. CLI options apply to new conversations.",
    ));
}

// -- Theme --------------------------------------------------------------------

type Field = fn(&mut Palette) -> &mut Color32;

/// Editable tokens: label, field and whether alpha is editable.
fn token_rows() -> [(&'static str, Field, bool); 17] {
    [
        ("Background", |p| &mut p.bg, false),
        ("Panels", |p| &mut p.surface, false),
        ("Raised / cards", |p| &mut p.raised, false),
        ("Border", |p| &mut p.line, false),
        ("Border (focus)", |p| &mut p.line_focus, false),
        ("Text", |p| &mut p.text, false),
        ("Muted text", |p| &mut p.muted, false),
        ("Accent", |p| &mut p.accent, false),
        ("Permission / auto (amber)", |p| &mut p.amber, false),
        ("Waiting (blue)", |p| &mut p.blue, false),
        ("Error", |p| &mut p.red, false),
        ("Success / additions", |p| &mut p.ok, false),
        ("Plan mode", |p| &mut p.teal, false),
        ("Bash mode", |p| &mut p.pink, false),
        ("Accept-edits mode", |p| &mut p.purple, false),
        ("Diff added bg", |p| &mut p.diff_add_bg, true),
        ("Diff removed bg", |p| &mut p.diff_del_bg, true),
    ]
}

/// Small hex field next to a color button: applies a valid `#RRGGBB[AA]` on
/// Enter or focus loss; an invalid text is drawn red and not applied.
fn hex_edit(ui: &mut Ui, label: &str, color: &mut Color32) {
    let id = ui.make_persistent_id(("hex_edit", label));
    let mut buf: String = ui
        .data(|d| d.get_temp(id))
        .unwrap_or_else(|| color_hex(*color));
    let valid = theme::parse_hex(&buf).is_some();
    let r = ui.add(
        egui::TextEdit::singleline(&mut buf)
            .desired_width(80.0)
            .font(egui::TextStyle::Small)
            .text_color(if valid { text() } else { red() }),
    );
    if r.lost_focus() {
        if let Some(c) = theme::parse_hex(&buf) {
            *color = c;
        }
        ui.data_mut(|d| d.remove::<String>(id));
    } else if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, buf));
    } else {
        ui.data_mut(|d| d.remove::<String>(id));
    }
}

fn select_theme(ctx: &Context, app: &mut DeckApp, name: &str) {
    app.settings.theme = name.to_owned();
    theme::set_palette(ctx, theme::resolve_theme(name, &app.settings.custom_themes));
}

fn theme_tab(ui: &mut Ui, ctx: &Context, app: &mut DeckApp, st: &mut SettingsUi) {
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(170.0);
            theme_list(ui, ctx, app);
        });
        ui.separator();
        ui.vertical(|ui| theme_editor(ui, ctx, app, st));
    });
}

fn theme_list(ui: &mut Ui, ctx: &Context, app: &mut DeckApp) {
    let active = app.settings.theme.clone();
    let mut chosen: Option<String> = None;
    let mut row = |ui: &mut Ui, name: &str| {
        let on = name == active;
        let label = format!("{} {name}", if on { "✔" } else { " " });
        if ui.selectable_label(on, label).clicked() {
            chosen = Some(name.to_owned());
        }
    };
    ui.label(theme::muted("Presets"));
    for (name, _) in presets() {
        row(ui, name);
    }
    if !app.settings.custom_themes.is_empty() {
        ui.add_space(6.0);
        ui.label(theme::muted("Custom"));
        for c in &app.settings.custom_themes {
            row(ui, &c.name);
        }
    }
    if let Some(n) = chosen {
        select_theme(ctx, app, &n);
    }
}

fn theme_editor(ui: &mut Ui, ctx: &Context, app: &mut DeckApp, st: &mut SettingsUi) {
    let active = app.settings.theme.clone();
    let is_custom = app.settings.custom_themes.iter().any(|c| c.name == active);
    let original = theme::resolve_theme(&active, &app.settings.custom_themes);
    let mut p = original;

    Grid::new("theme_grid")
        .num_columns(3)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            for (label, field, alpha) in token_rows() {
                ui.label(label);
                let mode = if alpha {
                    Alpha::OnlyBlend
                } else {
                    Alpha::Opaque
                };
                color_edit_button_srgba(ui, field(&mut p), mode);
                hex_edit(ui, label, field(&mut p));
                ui.end_row();
            }
        });
    ui.checkbox(&mut p.dark, "Dark base");

    if p != original {
        if !is_custom {
            // Presets are never modified: edit a custom copy instead.
            let name = theme::add_custom(
                &mut app.settings.custom_themes,
                &active,
                &format!("{active} (custom)"),
                p,
            );
            app.settings.theme = name;
        } else if let Some(c) = app
            .settings
            .custom_themes
            .iter_mut()
            .find(|c| c.name == active)
        {
            c.palette = p;
        }
        theme::set_palette(ctx, p);
    }

    ui.add_space(8.0);
    let active = app.settings.theme.clone();
    let is_custom = app.settings.custom_themes.iter().any(|c| c.name == active);
    if let Some(buf) = st.rename.as_mut() {
        let mut done = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            let r = ui.text_edit_singleline(buf);
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                done = true;
            }
            done |= ui.button("OK").clicked();
            cancel = ui.button("Cancel").clicked();
        });
        if done {
            let new = buf.clone();
            if theme::rename_custom(
                &mut app.settings.custom_themes,
                &mut app.settings.theme,
                &active,
                &new,
            )
            .is_some()
            {
                st.rename = None;
            }
        } else if cancel {
            st.rename = None;
        }
    } else {
        ui.horizontal(|ui| {
            if ui.button("Duplicate").clicked() {
                let palette = theme::resolve_theme(&active, &app.settings.custom_themes);
                let name = theme::add_custom(
                    &mut app.settings.custom_themes,
                    &active,
                    &format!("{active} copy"),
                    palette,
                );
                select_theme(ctx, app, &name);
            }
            if ui
                .add_enabled(is_custom, egui::Button::new("Rename"))
                .clicked()
            {
                st.rename = Some(active.clone());
            }
            if ui
                .add_enabled(is_custom, egui::Button::new("Delete"))
                .clicked()
            {
                theme::delete_custom(
                    &mut app.settings.custom_themes,
                    &mut app.settings.theme,
                    &active,
                );
                let now = app.settings.theme.clone();
                select_theme(ctx, app, &now);
            }
            if ui
                .add_enabled(is_custom, egui::Button::new("Reset"))
                .clicked()
                && let Some(c) = app
                    .settings
                    .custom_themes
                    .iter_mut()
                    .find(|c| c.name == active)
            {
                c.palette = theme::reset_palette(c);
                let palette = c.palette;
                theme::set_palette(ctx, palette);
            }
        });
    }

    ui.add_space(10.0);
    ui.label(theme::muted("Preview"));
    preview(ui);
}

/// A simulated chat snippet drawn with the current palette.
fn preview(ui: &mut Ui) {
    Frame::new()
        .fill(theme::bg())
        .stroke(egui::Stroke::new(1.0, theme::line()))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            Frame::new()
                .fill(theme::raised())
                .inner_margin(Margin::symmetric(6, 2))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(">").color(muted_color()));
                        ui.label(RichText::new("user prompt").color(text()));
                    });
                });
            ui.horizontal(|ui| {
                ui.label(RichText::new("●").color(text()));
                ui.label(theme::semibold("Read(file.rs)").color(text()));
            });
            ui.label(RichText::new("⎿ Read 12 lines").color(muted_color()));
            ui.label(
                RichText::new("+ added")
                    .color(text())
                    .background_color(theme::diff_add_bg()),
            );
            ui.label(
                RichText::new("- removed")
                    .color(text())
                    .background_color(theme::diff_del_bg()),
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(text: &str) -> (tempfile::TempDir, CliSettings) {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(&p, text).unwrap();
        let cli = CliSettings::load(&p).unwrap();
        (dir, cli)
    }

    #[test]
    fn cli_model_and_mode_override_the_deck_values() {
        let (_d, c) = cli(r#"{"model":"opus","permissions":{"defaultMode":"plan"}}"#);
        assert_eq!(
            startup_model_mode(&c, "sonnet", "default"),
            ("opus".to_owned(), "plan".to_owned())
        );
    }

    #[test]
    fn missing_or_unknown_values_keep_the_deck_values() {
        let (_d, c) = cli(r#"{"model":"  ","permissions":{"defaultMode":"dontAsk"}}"#);
        assert_eq!(
            startup_model_mode(&c, "sonnet", "acceptEdits"),
            ("sonnet".to_owned(), "acceptEdits".to_owned())
        );
        let (_d, c) = cli("{}");
        assert_eq!(
            startup_model_mode(&c, "haiku", "default"),
            ("haiku".to_owned(), "default".to_owned())
        );
    }

    #[test]
    fn options_default_on_and_follow_the_file() {
        let (_d, c) = cli("{}");
        assert_eq!(CliOptions::from_cli(&c), CliOptions::default());
        let (_d, c) = cli(
            r#"{"preferredNotifChannel":"notifications_disabled","showTurnDuration":false,"respectGitignore":false}"#,
        );
        assert_eq!(
            CliOptions::from_cli(&c),
            CliOptions {
                notifications: false,
                show_turn_duration: false,
                respect_gitignore: false,
            }
        );
    }
}
