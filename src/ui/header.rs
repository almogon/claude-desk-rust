//! Top bar: brand, active conversation title, model / mode / folder chips.

use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Ui, vec2};

use super::theme::{self, R_CHIP, amber, line, muted_color, ok, red, surface, text};
use super::{
    Action, DeckApp, FolderTarget, MODELS, MODES, Selected, model_label, short_dir, trunc,
};

/// Short label of a permission mode for its chip.
fn mode_short(mode: &str) -> &'static str {
    match mode {
        "default" => "Ask",
        "acceptEdits" => "Accept edits",
        "plan" => "Plan",
        "bypassPermissions" => "Bypass permissions",
        _ => "Mode",
    }
}

/// Pill-shaped dropdown. Returns the button response (for tooltips).
fn chip(ui: &mut Ui, label: &str, color: Color32, menu: impl FnOnce(&mut Ui)) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for s in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            s.corner_radius = CornerRadius::same(R_CHIP);
        }
        ui.spacing_mut().button_padding = vec2(10.0, 3.0);
        ui.menu_button(RichText::new(format!("{label} ▾")).color(color), menu)
            .response
    })
    .inner
}

pub fn show(ui: &mut Ui, app: &mut DeckApp, actions: &mut Vec<Action>) {
    let active = app.active_key();
    let live = active.filter(|k| app.is_alive(*k));
    let (real_model, live_mode, folder, worktree) = {
        let s = active.and_then(|k| app.state.session(k));
        (
            s.and_then(|s| s.model.clone()),
            live.and_then(|k| app.state.session(k))
                .and_then(|s| s.mode.clone()),
            s.map(|s| s.cwd.clone()),
            s.and_then(|s| s.worktree.clone()),
        )
    };
    let conv_title: Option<String> = match &app.selected {
        Some(Selected::Session(k)) => app.state.session(*k).map(|s| {
            if s.title.is_empty() {
                "New conversation".to_owned()
            } else {
                s.title.clone()
            }
        }),
        Some(Selected::History(h)) => Some(h.loaded.title.clone()),
        None => None,
    };
    let next_conv = "Applies to the next conversation.";

    egui::Panel::top("header")
        .frame(
            Frame::new()
                .fill(surface())
                .stroke(egui::Stroke::new(1.0, line()))
                .inner_margin(Margin::symmetric(14, 8)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                super::menu::button(ui, app, actions);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // Diff panel toggle (rightmost)
                    let open = app.settings.diff_open;
                    if ui
                        .add(egui::Button::new("Changes").selected(open))
                        .on_hover_text("Show or hide repository changes")
                        .clicked()
                    {
                        actions.push(Action::ToggleDiff);
                    }

                    // Folder
                    let path = folder
                        .clone()
                        .unwrap_or_else(|| app.settings.folder.clone());
                    // A conversation with nothing sent yet is restarted in the new
                    // folder; one already started keeps its folder and the pick
                    // opens a new conversation instead.
                    let target = match active {
                        None => FolderTarget::Default,
                        Some(k) if app.is_fresh(k) => FolderTarget::Replace(k),
                        Some(_) => FolderTarget::NewConversation,
                    };
                    chip(ui, &trunc(&short_dir(&path), 22), text(), |ui| {
                        ui.label(theme::muted(path.clone()));
                        ui.separator();
                        let (label, tip) = match target {
                            FolderTarget::NewConversation => (
                                "New conversation in another folder…",
                                "The folder of a conversation already started cannot be changed.",
                            ),
                            _ => ("Change folder…", "Folder Claude works in."),
                        };
                        if ui.button(label).on_hover_text(tip).clicked() {
                            actions.push(Action::PickFolder(target));
                            ui.close();
                        }
                    })
                    .on_hover_text(path.clone());

                    // Worktree branch of the conversation
                    if let Some(wt) = &worktree {
                        Frame::new()
                            .fill(theme::tint(ok(), 38))
                            .corner_radius(R_CHIP)
                            .inner_margin(Margin::symmetric(9, 2))
                            .show(ui, |ui| {
                                ui.label(RichText::new(trunc(&wt.branch, 34)).small().color(ok()));
                            })
                            .response
                            .on_hover_text(wt.path.display().to_string());
                    }

                    // Another client (the terminal) wrote to this session recently
                    let in_terminal = active
                        .and_then(|k| app.state.session(k))
                        .is_some_and(|s| s.external_recent(chrono::Local::now()));
                    if in_terminal {
                        Frame::new()
                            .fill(theme::tint(amber(), 38))
                            .corner_radius(R_CHIP)
                            .inner_margin(Margin::symmetric(9, 2))
                            .show(ui, |ui| {
                                ui.label(RichText::new("Also open in terminal").small().color(amber()));
                            })
                            .response
                            .on_hover_text(
                                "This conversation was used from a terminal in the last 10 minutes.",
                            );
                    }

                    // Mode
                    let mut mode = live_mode.unwrap_or_else(|| app.settings.mode.clone());
                    let before = mode.clone();
                    let mode_color = match mode.as_str() {
                        "plan" => amber(),
                        "bypassPermissions" => red(),
                        _ => text(),
                    };
                    let mut mode_tip = "Permission mode".to_owned();
                    if live.is_none() {
                        mode_tip = format!("{mode_tip}. {next_conv}");
                    }
                    chip(ui, mode_short(&mode), mode_color, |ui| {
                        for (v, label) in MODES {
                            if ui.selectable_label(mode == v, label).clicked() {
                                mode = v.to_owned();
                                ui.close();
                            }
                        }
                    })
                    .on_hover_text(mode_tip);
                    if mode != before {
                        app.settings.mode = mode.clone();
                        actions.push(Action::SetMode(mode));
                    }

                    // Model
                    let mut model = app.settings.model.clone();
                    let mut model_tip = match real_model.as_deref() {
                        Some(r) => format!("Model: {r}"),
                        None => "Model".to_owned(),
                    };
                    if live.is_none() {
                        model_tip = format!("{model_tip}. {next_conv}");
                    }
                    let seen: Vec<String> = app
                        .state
                        .sessions()
                        .iter()
                        .filter_map(|s| s.model.clone())
                        .collect();
                    let label = |m: &str| model_label(m, seen.iter().map(String::as_str));
                    chip(ui, &label(&model), text(), |ui| {
                        for m in MODELS {
                            if ui.selectable_label(model == m, label(m)).clicked() {
                                model = m.to_owned();
                                ui.close();
                            }
                        }
                    })
                    .on_hover_text(model_tip);
                    if model != app.settings.model {
                        app.settings.model = model.clone();
                        actions.push(Action::SetModel(model));
                    }

                    // Read guard (per session): blocks reading whole big files
                    if let Some(h) = live.and_then(|k| app.handles.get(&k)) {
                        let mut on = h.read_guard_enabled();
                        if ui
                            .checkbox(&mut on, "Grep")
                            .on_hover_text("Blocks reading whole files longer than 300 lines")
                            .changed()
                        {
                            h.set_read_guard(on);
                        }
                    }

                    // Center: conversation title
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let Some(t) = conv_title else { return };
                        let t = trunc(&t, 56);
                        let font = egui::FontId::new(15.0, theme::semibold_family());
                        let tw = ui
                            .painter()
                            .layout_no_wrap(t.clone(), font, text())
                            .size()
                            .x;
                        ui.add_space(((ui.available_width() - tw) / 2.0).max(8.0));
                        ui.label(theme::semibold(t).size(15.0));
                    });
                });
            });
        });

    if let Some(e) = app.error.clone() {
        egui::Panel::top("error_strip")
            .frame(
                Frame::new()
                    .fill(theme::tint(red(), 40))
                    .inner_margin(Margin::symmetric(14, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(e).color(red()));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(RichText::new("Close").color(muted_color()))
                            .clicked()
                        {
                            app.error = None;
                        }
                    });
                });
            });
    }
}
