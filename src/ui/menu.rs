//! Hamburger menu of the header, and the About window.

use egui::{Align2, Button, Popup, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::native::NativeCmd;
use super::settings::SettingsTab;
use super::theme::{self, R_BUTTON, muted_color, raised, text};
use super::{Action, DeckApp, FolderTarget};

const MENU_WIDTH: f32 = 240.0;
const REPO_URL: &str = "https://github.com/almogon/claude-desk-rust";

/// One menu row: label on the left, dim shortcut on the right. True if clicked.
fn entry(ui: &mut Ui, label: &str, shortcut: &str, enabled: bool) -> bool {
    let mut button = Button::new(label);
    if !shortcut.is_empty() {
        button = button.shortcut_text(RichText::new(shortcut).small().color(muted_color()));
    }
    let clicked = ui.add_enabled(enabled, button).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// The `☰` button (three drawn lines, no font dependency) and its dropdown.
pub fn button(ui: &mut Ui, app: &mut DeckApp, actions: &mut Vec<Action>) {
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 26.0), Sense::click());
    let resp = resp.on_hover_text("Menu");
    let lit = resp.hovered() || Popup::is_id_open(ui.ctx(), Popup::default_response_id(&resp));
    if lit {
        ui.painter().rect_filled(rect, R_BUTTON, raised());
    }
    let color = if lit { text() } else { muted_color() };
    for dy in [-5.0, 0.0, 5.0] {
        let y = rect.center().y + dy;
        ui.painter().line_segment(
            [
                pos2(rect.center().x - 7.0, y),
                pos2(rect.center().x + 7.0, y),
            ],
            Stroke::new(1.6, color),
        );
    }

    let active = app.active_key().filter(|k| app.state.session(*k).is_some());
    let has_session = active.is_some();
    let folder_target = match active {
        None => FolderTarget::Default,
        Some(k) if app.is_fresh(k) => FolderTarget::Replace(k),
        Some(_) => FolderTarget::NewConversation,
    };

    Popup::menu(&resp).width(MENU_WIDTH).show(|ui| {
        ui.set_width(MENU_WIDTH);
        if entry(ui, "New conversation", "Ctrl+N", true) {
            actions.push(Action::NewConversation);
        }
        if entry(ui, "Open folder…", "", true) {
            actions.push(Action::PickFolder(folder_target));
        }
        if entry(ui, "Resume conversation…", "", has_session) {
            actions.push(Action::Native(NativeCmd::Resume));
        }
        ui.separator();
        if entry(ui, "Model…", "", has_session) {
            actions.push(Action::Native(NativeCmd::Model(None)));
        }
        if entry(ui, "Effort…", "", has_session) {
            actions.push(Action::Native(NativeCmd::Effort(None)));
        }
        if entry(ui, "Context", "", has_session) {
            actions.push(Action::Native(NativeCmd::Context));
        }
        if entry(ui, "Cost", "", has_session) {
            actions.push(Action::Native(NativeCmd::Cost));
        }
        if entry(ui, "Export conversation", "", has_session) {
            actions.push(Action::Native(NativeCmd::Export(None)));
        }
        ui.separator();
        if entry(ui, "Settings…", "Ctrl+,", true) {
            actions.push(Action::OpenSettings(SettingsTab::General));
        }
        if entry(ui, "Theme…", "", true) {
            actions.push(Action::OpenSettings(SettingsTab::Theme));
        }
        ui.separator();
        if entry(ui, "Help", "", has_session) {
            actions.push(Action::Native(NativeCmd::Help));
        }
        if entry(ui, "About claude-deck", "", true) {
            actions.push(Action::OpenAbout);
        }
        if entry(ui, "Quit", "", true) {
            actions.push(Action::Quit);
        }
    });
}

/// Small About window.
pub fn about_window(ctx: &egui::Context, open: &mut bool) {
    if !*open {
        return;
    }
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        *open = false;
        return;
    }
    egui::Window::new("About claude-deck")
        .open(open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.label(theme::title("claude-deck"));
            ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
            ui.label("Desktop client for Claude Code.");
            ui.label(theme::muted("MIT license"));
            ui.hyperlink_to("github.com/almogon/claude-desk-rust", REPO_URL);
        });
}
