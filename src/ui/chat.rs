//! Center area: transcript, welcome screen and history view.

use std::collections::HashMap;

use egui::{Align, Frame, Layout, Margin, RichText, ScrollArea, Sense, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

use super::inline_diff;
use super::theme::{self, R_BUBBLE, R_CARD, accent, bg, muted_color, ok, raised, red};
use super::{
    Action, DeckApp, Selected, dot, fmt_cost, fmt_duration_ms, fmt_tokens, input, permission,
    reading_column, short_dir, trunc,
};
use crate::session::SessionKey;
use crate::state::{Item, NoteKind, Session, TodoItem, TodoStatus, TurnSummary};

pub fn show(ui: &mut Ui, app: &mut DeckApp, actions: &mut Vec<Action>) {
    let verbose = app.state.verbose_transcript;
    ui.data_mut(|d| d.insert_temp(verbose_id(), verbose));
    let show_turns = app.cli_opts.show_turn_duration;
    ui.data_mut(|d| d.insert_temp(turn_summary_id(), show_turns));
    // The input panel must be declared before the central panel.
    if let Some(k) = app.active_key()
        && app.state.session(k).is_some()
    {
        input::show(ui, app, k, actions);
        // Declared after the input panel so it sits just above it.
        if !app.state.hide_todos
            && let Some(s) = app.state.session(k)
        {
            todo_strip(ui, s);
        }
    }

    egui::CentralPanel::default().show(ui, |ui| {
        let DeckApp {
            state,
            selected,
            md,
            shared_md,
            deny_reasons,
            queues,
            ..
        } = app;
        match selected {
            Some(Selected::Session(k)) if state.session(*k).is_some() => {
                let key = *k;
                let Some(s) = state.session(key) else { return };
                let cache = md.entry(key).or_default();
                ScrollArea::vertical()
                    .id_salt(("chat", key.0))
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        reading_column(ui, |ui| {
                            ui.add_space(12.0);
                            if s.transcript.is_empty() {
                                welcome_box(ui, &s.cwd);
                                ui.add_space(10.0);
                            }
                            let from = s.view_start.min(s.transcript.len());
                            render_items(
                                ui,
                                &s.transcript[from..],
                                "main",
                                cache,
                                Some(key),
                                deny_reasons,
                                actions,
                            );
                            working_line(ui, s);
                            for (text, _) in queues.get(&key).into_iter().flatten() {
                                ui.label(
                                    RichText::new(format!("> {} (queued)", trunc(text, 200)))
                                        .color(muted_color()),
                                );
                            }
                            ui.add_space(12.0);
                            scroll_to_end_on_open(
                                ui,
                                ("chat_opened", key.0),
                                !s.transcript.is_empty(),
                            );
                        });
                    });
            }
            Some(Selected::History(h)) => {
                reading_column(ui, |ui| {
                    ui.add_space(14.0);
                    ui.label(theme::title(trunc(&h.loaded.title, 90)));
                    let cwd = h.entry.cwd.as_deref().unwrap_or("?");
                    ui.horizontal(|ui| {
                        ui.label(theme::muted(short_dir(cwd))).on_hover_text(cwd);
                        ui.label(theme::muted(format!(
                            "· {}",
                            h.entry.modified.format("%d/%m/%Y %H:%M")
                        )));
                        ui.label(theme::muted("· read-only"));
                    });
                    ui.add_space(4.0);
                    let btn = egui::Button::new(RichText::new("Resume conversation").color(bg()))
                        .fill(accent())
                        .stroke(egui::Stroke::NONE);
                    if ui.add(btn).clicked() {
                        actions.push(Action::ResumeHistory);
                    }
                    ui.add_space(6.0);
                    ui.separator();
                });
                ScrollArea::vertical()
                    .id_salt(("history", &h.entry.session_id))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        reading_column(ui, |ui| {
                            render_items(
                                ui,
                                &h.loaded.items,
                                "hist",
                                shared_md,
                                None,
                                deny_reasons,
                                actions,
                            );
                            ui.add_space(12.0);
                            scroll_to_end_on_open(
                                ui,
                                ("history_opened", h.entry.session_id.clone()),
                                !h.loaded.items.is_empty(),
                            );
                        });
                    });
            }
            _ => welcome(ui, actions),
        }
    });
}

/// Frames during which a freshly shown transcript is pinned to its end. More
/// than one, because markdown, code blocks and images can change height on
/// the frames after the first layout.
const OPEN_SCROLL_FRAMES: u8 = 3;

/// Call at the end of a scroll area's content: the first frames after a
/// transcript (with content) is shown, scrolls to its end, so opening or
/// resuming a conversation lands on the latest message like the CLI. After
/// that, `stick_to_bottom` and the user's own scrolling take over.
fn scroll_to_end_on_open(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    has_content: bool,
) {
    if !has_content {
        return;
    }
    let id = ui.make_persistent_id(id);
    let done: u8 = ui.data(|d| d.get_temp(id)).unwrap_or(0);
    if done < OPEN_SCROLL_FRAMES {
        ui.scroll_to_cursor(Some(Align::BOTTOM));
        ui.data_mut(|d| d.insert_temp(id, done + 1));
        ui.ctx().request_repaint();
    }
}

fn welcome(ui: &mut Ui, actions: &mut Vec<Action>) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() / 3.0);
        ui.add(
            egui::Image::new(egui::include_image!("../../assets/icon.svg"))
                .fit_to_exact_size(egui::vec2(56.0, 56.0)),
        );
        ui.add_space(10.0);
        ui.label(theme::title("Claude Deck"));
        ui.label(theme::muted(
            "Select a conversation from the sidebar or start a new one.",
        ));
        ui.add_space(12.0);
        let btn = egui::Button::new(RichText::new("New conversation").color(bg()))
            .fill(accent())
            .stroke(egui::Stroke::NONE);
        if ui.add(btn).clicked() {
            actions.push(Action::NewConversation);
        }
        ui.add_space(6.0);
        ui.label(theme::muted(
            "Ctrl+N new · Esc stops · Ctrl+F searches history",
        ));
    });
}

/// Spinner glyphs, rotated every ~120 ms.
const SPINNER_GLYPHS: [&str; 6] = ["·", "✢", "✳", "✶", "✻", "✽"];
/// Verbs shown while working, rotated every few seconds.
const WORKING_VERBS: [&str; 12] = [
    "Thinking",
    "Pondering",
    "Crafting",
    "Brewing",
    "Noodling",
    "Percolating",
    "Synthesizing",
    "Cogitating",
    "Musing",
    "Clauding",
    "Ruminating",
    "Conjuring",
];

/// Tokens as `850` or `1.2k`.
fn fmt_tokens_short(n: usize) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        format!("{:.1}k", n as f64 / 1000.0)
    }
}

/// `12s` or `1m 5s`.
fn fmt_elapsed(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// Live row at the end of the transcript while Claude is working:
/// `✻ Thinking… (12s · ↓ 1.2k tokens · esc to interrupt)`.
fn working_line(ui: &mut Ui, s: &Session) {
    if !s.is_working() {
        return;
    }
    let secs = s.turn_started_at.map_or(0, |t| t.elapsed().as_secs());
    let time = ui.input(|i| i.time);
    let glyph = SPINNER_GLYPHS[(time * 1000.0 / 120.0) as usize % SPINNER_GLYPHS.len()];
    let verb = WORKING_VERBS[(secs / 4) as usize % WORKING_VERBS.len()];
    let mut text = format!(
        "{verb}… ({} · ↓ {} tokens · esc to interrupt)",
        fmt_elapsed(secs),
        fmt_tokens_short(s.streamed_chars / 4)
    );
    let running_tool = s.transcript.iter().rev().find_map(|i| match i {
        Item::ToolUse {
            name, result: None, ..
        } => Some(name),
        _ => None,
    });
    if let Some(name) = running_tool {
        text.push_str(&format!(" · {name}"));
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new(glyph).color(accent()));
        ui.label(RichText::new(text).color(accent()));
    });
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(120));
}

/// CLI-style welcome box, shown while the transcript is empty.
fn welcome_box(ui: &mut Ui, cwd: &str) {
    Frame::new()
        .stroke(egui::Stroke::new(1.0, accent()))
        .corner_radius(R_CARD)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("✻").color(accent()));
                ui.label("Welcome to Claude Code!");
            });
            ui.add_space(4.0);
            ui.label(theme::muted("/help for help"));
            ui.label(theme::muted(format!("cwd: {cwd}")));
        });
    ui.add_space(10.0);
    ui.label(RichText::new("Tips for getting started:").color(muted_color()));
    for tip in [
        "1. Ask Claude to explain the codebase",
        "2. Use @ to reference files",
        "3. Use ! to run shell commands",
    ] {
        ui.label(RichText::new(tip).color(muted_color()));
    }
}

/// Renders a list of items (main transcript, subagent or history).
/// `interactive` is the session whose permissions can be answered.
pub fn render_items(
    ui: &mut Ui,
    items: &[Item],
    id_prefix: &str,
    cache: &mut CommonMarkCache,
    interactive: Option<SessionKey>,
    reasons: &mut HashMap<String, String>,
    actions: &mut Vec<Action>,
) {
    for (i, item) in items.iter().enumerate() {
        ui.push_id((id_prefix, i), |ui| {
            item_view(ui, item, cache, interactive, reasons, actions);
        });
        ui.add_space(4.0);
    }
}

fn turn_summary_id() -> egui::Id {
    egui::Id::NULL.with("show_turn_summary")
}

fn verbose_id() -> egui::Id {
    egui::Id::NULL.with("verbose_transcript")
}

/// Whether the transcript is in verbose mode (Ctrl+O). Published each frame by [`show`].
fn is_verbose(ui: &Ui) -> bool {
    ui.data(|d| d.get_temp::<bool>(verbose_id()))
        .unwrap_or(false)
}

/// Collapsible `✻ Thinking…` line; click (or verbose mode) shows the text.
fn thinking_view(ui: &mut Ui, text: &str) {
    let state_id = ui.make_persistent_id("think_open");
    let open = ui.data(|d| d.get_temp::<bool>(state_id)).unwrap_or(false);
    let verbose = is_verbose(ui);
    let shown = open || verbose;
    let label = if shown {
        "✻ Thinking…"
    } else {
        "✻ Thinking… (ctrl+o to expand)"
    };
    let head = ui.add(
        egui::Label::new(RichText::new(label).italics().color(muted_color())).selectable(false),
    );
    let resp = ui
        .interact(head.rect, state_id.with("click"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        ui.data_mut(|d| d.insert_temp(state_id, !open));
    }
    if shown {
        ui.horizontal_top(|ui| {
            ui.add_space(16.0);
            ui.add(egui::Label::new(RichText::new(text).italics().color(muted_color())).wrap());
        });
    }
}

/// Draws diff rows: line number, `+`/`-`, tinted full-width background, mono font.
fn diff_block(ui: &mut Ui, lines: &[inline_diff::DiffLine]) {
    use inline_diff::DiffKind;
    const ROW_H: f32 = 16.0;
    let font = egui::FontId::monospace(12.0);
    ui.spacing_mut().item_spacing.y = 0.0;
    for l in lines {
        let (rect, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::hover());
        let (bg, prefix) = match l.kind {
            DiffKind::Add => (Some(theme::diff_add_bg()), "+ "),
            DiffKind::Remove => (Some(theme::diff_del_bg()), "- "),
            DiffKind::Context => (None, "  "),
            DiffKind::Note => (None, ""),
        };
        let painter = ui.painter().with_clip_rect(rect);
        if let Some(bg) = bg {
            painter.rect_filled(rect, 0, bg);
        }
        if let Some(n) = l.number {
            painter.text(
                rect.left_center() + egui::vec2(4.0, 0.0),
                egui::Align2::LEFT_CENTER,
                format!("{n:>4}"),
                font.clone(),
                muted_color(),
            );
        }
        let color = if l.kind == DiffKind::Note {
            muted_color()
        } else {
            theme::text()
        };
        let text: String = l.text.replace('\t', "    ").chars().take(400).collect();
        painter.text(
            rect.left_center() + egui::vec2(48.0, 0.0),
            egui::Align2::LEFT_CENTER,
            format!("{prefix}{text}"),
            font.clone(),
            color,
        );
    }
}

/// Main argument of a tool call, shown in parentheses after its name.
pub(super) fn tool_arg(name: &str, input: &serde_json::Value) -> String {
    let text = |k: &str| input.get(k).and_then(|v| v.as_str());
    let key = match name {
        "Bash" | "PowerShell" => Some("command"),
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => Some("file_path"),
        "Grep" | "Glob" => Some("pattern"),
        "WebFetch" => Some("url"),
        "WebSearch" => Some("query"),
        "Task" | "Agent" => Some("description"),
        _ => None,
    };
    let found = match key {
        Some(k) => text(k),
        None => input
            .as_object()
            .and_then(|o| o.values().find_map(|v| v.as_str())),
    };
    found
        .map(|v| v.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// File name (last path component) of a path.
fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// One-line result of a tool call (the `⎿` row) and its color.
fn tool_result_line(
    name: &str,
    input: &serde_json::Value,
    result: &Option<(String, bool)>,
) -> (String, egui::Color32) {
    let Some((text, is_err)) = result else {
        return ("Running…".into(), muted_color());
    };
    let first_line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if *is_err {
        let l = if first_line.is_empty() {
            "Error"
        } else {
            first_line
        };
        return (trunc(l, 200), red());
    }
    let file = input
        .get("file_path")
        .and_then(|v| v.as_str())
        .map(base_name)
        .unwrap_or("file");
    let s = match name {
        "Read" => format!("Read {} lines", text.lines().count()),
        "Edit" | "MultiEdit" => match inline_diff::tool_diff(name, input) {
            Some(d) => {
                let (a, r) = inline_diff::counts(&d);
                format!(
                    "Updated {file} with {a} addition{} and {r} removal{}",
                    if a == 1 { "" } else { "s" },
                    if r == 1 { "" } else { "s" }
                )
            }
            None => format!("Updated {file}"),
        },
        "Write" => {
            let n = input
                .get("content")
                .and_then(|v| v.as_str())
                .map_or(0, |c| c.lines().count());
            format!("Wrote {n} lines to {file}")
        }
        "Bash" | "PowerShell" => {
            let total = text.lines().filter(|l| !l.trim().is_empty()).count();
            if total == 0 {
                "(No content)".into()
            } else if total > 1 {
                format!("{} … +{} lines", trunc(first_line, 160), total - 1)
            } else {
                trunc(first_line, 200)
            }
        }
        _ => {
            if first_line.is_empty() {
                "Done".into()
            } else {
                trunc(first_line, 200)
            }
        }
    };
    (s, muted_color())
}

/// One tool call, CLI style: `● Name(arg)` plus a `⎿` result line. Click toggles the full output.
fn tool_row(ui: &mut Ui, item: &Item) {
    let Item::ToolUse {
        id,
        name,
        input,
        result,
    } = item
    else {
        return;
    };
    let bullet = match result {
        None => {
            // Soft pulse while running.
            let t = ui.input(|i| i.time);
            let a = 0.55 + 0.45 * (0.5 + 0.5 * (t * 5.0).sin()) as f32;
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(60));
            accent().gamma_multiply(a)
        }
        Some((_, true)) => red(),
        Some((_, false)) => ok(),
    };
    let state_id = ui.make_persistent_id(("tool_open", id));
    let open = ui.data(|d| d.get_temp::<bool>(state_id)).unwrap_or(false);
    let arg = tool_arg(name, input);
    let (mut line, line_color) = tool_result_line(name, input, result);
    let diff = inline_diff::tool_diff(name, input);
    let verbose = is_verbose(ui);
    let expandable = match result {
        Some((text, false)) => diff.is_some() || text.lines().count() > 1,
        _ => false,
    };
    if expandable && !verbose && !open {
        line.push_str("  (ctrl+o to expand)");
    }
    let group = ui.vertical(|ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.label(RichText::new("●").color(bullet));
            ui.add_space(8.0);
            ui.label(theme::semibold(name).color(theme::text()));
            if !arg.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(format!("({})", trunc(&arg, 120))))
                        .selectable(false)
                        .truncate(),
                );
            }
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(RichText::new(format!("⎿  {line}")).color(line_color))
                    .selectable(false)
                    .truncate(),
            );
        });
    });
    let resp = ui
        .interact(group.response.rect, state_id.with("click"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        ui.data_mut(|d| d.insert_temp(state_id, !open));
    }
    if (open || verbose)
        && let Some((text, is_err)) = result
    {
        ui.horizontal(|ui| {
            ui.add_space(22.0);
            Frame::new()
                .fill(raised())
                .corner_radius(R_CARD)
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ScrollArea::vertical()
                        .id_salt(("tool_out", id))
                        .max_height(320.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let show_diff = !*is_err && diff.is_some();
                            if let Some(d) = diff.as_ref().filter(|_| show_diff) {
                                diff_block(ui, d);
                            } else {
                                let c = if *is_err { red() } else { theme::text() };
                                ui.label(
                                    RichText::new(trunc(text, 20_000))
                                        .monospace()
                                        .small()
                                        .color(c),
                                );
                            }
                        });
                });
        });
    }
}

fn item_view(
    ui: &mut Ui,
    item: &Item,
    cache: &mut CommonMarkCache,
    interactive: Option<SessionKey>,
    reasons: &mut HashMap<String, String>,
    actions: &mut Vec<Action>,
) {
    match item {
        Item::UserText {
            text,
            attachments,
            external,
            ..
        } => {
            Frame::new()
                .fill(raised())
                .corner_radius(R_BUBBLE)
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        ui.label(RichText::new(">").color(muted_color()));
                        ui.vertical(|ui| {
                            if !attachments.is_empty() {
                                ui.horizontal_wrapped(|ui| {
                                    for a in attachments {
                                        if let Some(t) = &a.thumb {
                                            ui.add(
                                                egui::Image::from_bytes(
                                                    format!("bytes://thumb-{}.png", t.id),
                                                    egui::load::Bytes::Shared(t.png.clone()),
                                                )
                                                .max_height(120.0)
                                                .corner_radius(4),
                                            );
                                            continue;
                                        }
                                        Frame::new()
                                            .fill(bg())
                                            .corner_radius(R_CARD)
                                            .inner_margin(Margin::symmetric(8, 2))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(&a.label)
                                                        .small()
                                                        .color(muted_color()),
                                                );
                                            });
                                    }
                                });
                            }
                            if !text.is_empty() {
                                ui.label(text);
                            }
                            if *external {
                                ui.label(
                                    RichText::new("· from terminal")
                                        .small()
                                        .color(muted_color()),
                                );
                            }
                        });
                    });
                });
        }
        Item::AssistantText { text, .. } => {
            let w = ui.available_width() - 22.0;
            ui.horizontal_top(|ui| {
                ui.label(RichText::new("●").color(theme::text()));
                ui.vertical(|ui| {
                    ui.set_max_width(w);
                    CommonMarkViewer::new()
                        .syntax_theme_dark("base16-ocean.dark")
                        .syntax_theme_light("base16-ocean.light")
                        .show(ui, cache, text);
                });
            });
        }
        Item::Thinking { text, .. } => thinking_view(ui, text),
        Item::Context(info) => context_view(ui, info),
        Item::Shell {
            command,
            output,
            failed,
        } => {
            ui.label(RichText::new(format!("! {command}")).color(theme::pink()));
            let body = if output.is_empty() {
                "(No content)".to_owned()
            } else {
                trunc(output, 20_000)
            };
            let color = if *failed { red() } else { muted_color() };
            ui.horizontal_top(|ui| {
                ui.add_space(4.0);
                ui.label(RichText::new("⎿").color(muted_color()));
                ui.label(RichText::new(body).monospace().color(color));
            });
        }
        Item::ToolUse { .. } => tool_row(ui, item),
        Item::PermissionRequest(p) => {
            permission::card(ui, p, interactive, cache, reasons, actions);
        }
        Item::Note { kind, text, .. } => match kind {
            NoteKind::Compact => {
                ui.separator();
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(format!("✻ {text}"))
                            .small()
                            .color(muted_color()),
                    );
                });
                ui.separator();
            }
            NoteKind::Hook => {
                if is_verbose(ui) {
                    ui.label(
                        RichText::new(format!("⎿  {text}"))
                            .small()
                            .color(muted_color()),
                    );
                }
            }
            _ => {
                let color = if *kind == NoteKind::Error {
                    red()
                } else {
                    muted_color()
                };
                ui.label(RichText::new(text).small().color(color));
            }
        },
        Item::TurnSummary(t) => {
            // `showTurnDuration` = false in the CLI settings hides the summary.
            if ui
                .data(|d| d.get_temp::<bool>(turn_summary_id()))
                .is_some_and(|show| !show)
            {
                return;
            }
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                ui.label(RichText::new(turn_short(t)).small().color(muted_color()))
                    .on_hover_text(turn_text(t));
            });
        }
    }
}

/// One-line turn summary: duration · tokens · cost.
fn turn_short(t: &TurnSummary) -> String {
    let mut s = format!(
        "{} · {} tokens",
        fmt_duration_ms(t.duration_ms),
        fmt_tokens(t.input_tokens + t.output_tokens)
    );
    if t.total_cost_usd > 0.0 {
        s.push_str(&format!(" · {}", fmt_cost(t.turn_cost_usd)));
    }
    if t.is_error {
        s.push_str(" · with error");
    }
    s
}

/// Full turn detail (tooltip).
fn turn_text(t: &TurnSummary) -> String {
    let mut s = format!(
        "Duration {}\nInput {} · output {}\nCache read {} · written {}",
        fmt_duration_ms(t.duration_ms),
        fmt_tokens(t.input_tokens),
        fmt_tokens(t.output_tokens),
        fmt_tokens(t.cache_read_tokens),
        fmt_tokens(t.cache_creation_tokens),
    );
    if t.total_cost_usd > 0.0 {
        s.push_str(&format!(
            "\nCoste {} (acumulado {})",
            fmt_cost(t.turn_cost_usd),
            fmt_cost(t.total_cost_usd)
        ));
    }
    if t.is_error {
        s.push_str("\nThe turn ended with an error");
    }
    s
}

/// Collapsible task list (`TodoWrite`) shown just above the input box.
fn todo_strip(ui: &mut Ui, s: &Session) {
    let todos = s.todos();
    let running = s.is_working();
    let done = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    if todos.is_empty() || (done == todos.len() && !running) {
        return;
    }
    let id = egui::Id::NULL.with(("todo_collapsed", s.key.0));
    let mut collapsed: bool = ui.data(|d| d.get_temp(id)).unwrap_or(false);
    egui::Panel::bottom(egui::Id::NULL.with(("todo_panel", s.key.0)))
        .frame(
            Frame::new()
                .fill(bg())
                .inner_margin(Margin::symmetric(14, 6)),
        )
        .show(ui, |ui| {
            reading_column(ui, |ui| {
                Frame::new()
                    .fill(raised())
                    .corner_radius(R_CARD)
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let head = ui.horizontal(|ui| {
                            let chevron = if collapsed { "▸" } else { "▾" };
                            ui.label(RichText::new(chevron).color(muted_color()));
                            ui.label(theme::semibold("Tasks"));
                            ui.label(theme::muted(format!("{done}/{}", todos.len())));
                        });
                        if ui
                            .interact(head.response.rect, id.with("head"), Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            collapsed = !collapsed;
                        }
                        if collapsed {
                            return;
                        }
                        ui.add_space(2.0);
                        ScrollArea::vertical()
                            .id_salt(("todo_scroll", s.key.0))
                            .max_height(8.0 * 20.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for t in &todos {
                                    todo_row(ui, t);
                                }
                            });
                    });
            });
        });
    ui.data_mut(|d| d.insert_temp(id, collapsed));
}

fn todo_row(ui: &mut Ui, t: &TodoItem) {
    ui.horizontal(|ui| match t.status {
        TodoStatus::Pending => {
            let (r, _) = ui.allocate_exact_size(egui::vec2(11.0, 16.0), Sense::hover());
            ui.painter()
                .circle_stroke(r.center(), 4.0, egui::Stroke::new(1.0, muted_color()));
            ui.label(RichText::new(&t.content).color(muted_color()));
        }
        TodoStatus::InProgress => {
            dot(ui, accent(), 4.0);
            let text = t.active_form.as_deref().unwrap_or(&t.content);
            ui.label(RichText::new(text));
        }
        TodoStatus::Completed => {
            ui.label(RichText::new("✔").color(ok()));
            ui.label(
                RichText::new(&t.content)
                    .color(muted_color())
                    .strikethrough(),
            );
        }
    });
}

/// Short human description of a tool call (command, path, ...).
pub fn tool_summary(name: &str, input: &serde_json::Value) -> String {
    if name == "TodoWrite"
        && let Some(arr) = input.get("todos").and_then(|v| v.as_array())
    {
        let done = arr
            .iter()
            .filter(|t| t.get("status").and_then(|s| s.as_str()) == Some("completed"))
            .count();
        return format!("Task list updated ({done}/{})", arr.len());
    }
    let text = |k: &str| input.get(k).and_then(|v| v.as_str());
    match name {
        "TaskCreate" => {
            return format!("New task: {}", trunc(text("subject").unwrap_or("?"), 70));
        }
        "TaskUpdate" => {
            let label = match text("status") {
                Some("in_progress") => "in progress",
                Some("completed") => "completed",
                Some("pending") => "pending",
                Some("deleted") => "deleted",
                _ => "updated",
            };
            let id = match input.get("taskId") {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Number(n)) => n.to_string(),
                _ => "?".into(),
            };
            return format!("Task #{id} {label}");
        }
        "TaskList" => return "Task list".into(),
        "TaskGet" => return format!("Task #{}", text("taskId").unwrap_or("?")),
        _ => {}
    }
    for k in [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "description",
        "query",
        "prompt",
    ] {
        if let Some(v) = input.get(k).and_then(|v| v.as_str()) {
            return trunc(&v.split_whitespace().collect::<Vec<_>>().join(" "), 80);
        }
    }
    String::new()
}

/// Color of a `/context` category by its position.
fn context_color(kind: &str, idx: usize) -> egui::Color32 {
    let palette = [
        theme::blue(),
        theme::purple(),
        theme::amber(),
        accent(),
        ok(),
        theme::teal(),
    ];
    match kind {
        "free" => theme::line(),
        "buffer" => muted_color(),
        _ => palette[idx % palette.len()],
    }
}

/// `/context`: a 10x10 grid on the left, the numbers on the right.
fn context_view(ui: &mut Ui, info: &crate::state::ContextInfo) {
    use super::native::{context_grid, grid_categories};
    use egui::text::{LayoutJob, TextFormat};
    let cats = grid_categories(info);
    let grid = context_grid(info);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row in grid.chunks(10) {
                let mut job = LayoutJob::default();
                for cell in row {
                    let kind = cats.get(cell.category).map_or("used", |c| c.2.as_str());
                    job.append(
                        &format!("{} ", cell.glyph),
                        0.0,
                        TextFormat {
                            font_id: egui::FontId::monospace(13.0),
                            color: context_color(kind, cell.category),
                            ..Default::default()
                        },
                    );
                }
                ui.label(job);
            }
        });
        ui.add_space(12.0);
        ui.vertical(|ui| {
            ui.label(theme::semibold("Context Usage"));
            if let Some(m) = &info.model {
                ui.label(RichText::new(m).color(muted_color()));
            }
            ui.label(format!(
                "{}/{}k tokens ({:.0}%)",
                fmt_tokens_short_u64(info.total),
                info.max / 1000,
                info.percent_used()
            ));
            if info.categories.is_empty() {
                ui.label(theme::muted("(estimate from the last message)"));
            }
            for (i, (name, tokens, kind)) in cats.iter().enumerate() {
                if info.categories.is_empty() && kind == "free" {
                    continue;
                }
                let glyph = match kind.as_str() {
                    "free" => "⛶",
                    "buffer" => "⛝",
                    _ => "⛁",
                };
                ui.label(
                    RichText::new(format!(
                        "{glyph} {name}: {} tokens ({:.1}%)",
                        fmt_tokens_short_u64(*tokens),
                        *tokens as f64 / info.max.max(1) as f64 * 100.0
                    ))
                    .small()
                    .color(context_color(kind, i)),
                );
            }
            ui.label(
                RichText::new(format!(
                    "Context left until auto-compact: {:.0}%",
                    info.left_until_compact()
                ))
                .color(muted_color()),
            );
        });
    });
}

/// `1234` -> `1.2k` (for `u64` token counts).
fn fmt_tokens_short_u64(n: u64) -> String {
    fmt_tokens_short(n as usize)
}
