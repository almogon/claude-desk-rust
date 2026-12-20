//! Message input at the bottom of the center area.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use egui::text::CCursor;
use egui::text_selection::CCursorRange;
use egui::{Event, Frame, Key, Margin, Modifiers, RichText, ScrollArea, Stroke, TextEdit, Ui};

use super::theme::{self, R_CARD, accent, bg, line, muted_color, raised, red, surface};
use super::{Action, DeckApp, native, pickers, reading_column, trunc};
use crate::input_tools::{PromptHistory, apply_mention, mention_query, next_mode, rank_files};
use crate::protocol::{Attachment, SlashCommand};
use crate::session::SessionKey;
use crate::state::{AppState, Item, SessionStatus, context_left_percent, filter_commands};

/// Pasted text longer than this becomes an attachment instead of going into the box.
const LONG_PASTE_LINES: usize = 15;
const LONG_PASTE_CHARS: usize = 1500;
/// PNGs bigger than this are downscaled before sending.
const MAX_PNG_BYTES: usize = 5 * 1024 * 1024;
const MAX_SIDE: u32 = 2000;
const THUMB: f32 = 48.0;

/// What the user is composing for one session.
#[derive(Default)]
pub struct Draft {
    pub text: String,
    pub attachments: Vec<Attachment>,
    /// Up/Down prompt history.
    hist: PromptHistory,
    /// Ctrl+R search popup, when open.
    search: Option<SearchState>,
    /// `#` memory popup, when open.
    save: Option<SaveState>,
    mention_sel: usize,
    mention_last: String,
    /// Start of a mention the user dismissed with Esc.
    mention_dismissed: Option<usize>,
    mention_rect: Option<egui::Rect>,
}

/// Ctrl+R popup state.
#[derive(Default)]
struct SearchState {
    query: String,
    last_query: String,
    selected: usize,
    /// Focus the query field on the first frame.
    fresh: bool,
}

/// `#` popup state: the note and the highlighted location (0 = project).
struct SaveState {
    text: String,
    sel: usize,
}

/// Max `@file` suggestions.
const MENTION_MAX: usize = 8;
/// Max Ctrl+R results.
const SEARCH_MAX: usize = 8;

/// Encodes an RGBA image as a PNG attachment, downscaling it if the PNG is huge.
fn image_attachment(mut img: image::RgbaImage) -> Option<Attachment> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let encode = |img: &image::RgbaImage| -> Option<Vec<u8>> {
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .ok()?;
        Some(buf)
    };
    let mut png = encode(&img)?;
    if png.len() > MAX_PNG_BYTES && img.width().max(img.height()) > MAX_SIDE {
        let (w, h) = (img.width(), img.height());
        let scale = f64::from(MAX_SIDE) / f64::from(w.max(h));
        let nw = ((f64::from(w) * scale).round() as u32).max(1);
        let nh = ((f64::from(h) * scale).round() as u32).max(1);
        img = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Lanczos3);
        png = encode(&img)?;
    }
    Some(Attachment::Image {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        png: Arc::from(png),
        w: img.width(),
        h: img.height(),
    })
}

/// True if the path looks like an image we can decode.
fn is_image_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp"))
}

/// Adds a file to the draft: images become attachments, anything else an `@path`.
fn add_path(draft: &mut Draft, path: &Path) {
    if is_image_path(path)
        && let Ok(bytes) = std::fs::read(path)
        && let Ok(img) = image::load_from_memory(&bytes)
        && let Some(a) = image_attachment(img.to_rgba8())
    {
        draft.attachments.push(a);
        return;
    }
    let p = path.display().to_string();
    if !draft.text.is_empty() && !draft.text.ends_with(char::is_whitespace) {
        draft.text.push(' ');
    }
    if p.contains(char::is_whitespace) {
        draft.text.push_str(&format!("@\"{p}\" "));
    } else {
        draft.text.push_str(&format!("@{p} "));
    }
}

/// Reads files or an image from the system clipboard into the draft.
/// Returns true if something was added.
fn paste_from_clipboard(draft: &mut Draft) -> bool {
    let Ok(mut cb) = arboard::Clipboard::new() else {
        return false;
    };
    if let Ok(files) = cb.get().file_list()
        && !files.is_empty()
    {
        for f in &files {
            add_path(draft, f);
        }
        return true;
    }
    if let Ok(img) = cb.get_image()
        && let Some(rgba) =
            image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())
        && let Some(a) = image_attachment(rgba)
    {
        draft.attachments.push(a);
        return true;
    }
    false
}

/// Rising edge of Ctrl+V according to the OS. egui-winit emits no event at all
/// when the clipboard has no text (image / file copies), so poll the key state.
#[cfg(windows)]
fn os_paste_edge(ctx: &egui::Context) -> bool {
    unsafe extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
    }
    // SAFETY: plain Win32 call with no pointers.
    let down = unsafe { GetAsyncKeyState(0x11) < 0 && GetAsyncKeyState(0x56) < 0 };
    let id = egui::Id::NULL.with("os_paste_prev");
    let prev = ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    ctx.data_mut(|d| d.insert_temp(id, down));
    if down {
        // Keep frames coming so the release is noticed.
        ctx.request_repaint_after(std::time::Duration::from_millis(30));
    }
    down && !prev
}

#[cfg(not(windows))]
fn os_paste_edge(_ctx: &egui::Context) -> bool {
    false
}

/// Handles dropped files and pastes for the focused input.
fn collect_incoming(ui: &mut Ui, draft: &mut Draft, focused: bool) {
    let dropped = ui.input(|i| i.raw.dropped_files.clone());
    for f in dropped {
        add_path(draft, f.path());
    }
    if !focused {
        return;
    }
    let edge = os_paste_edge(ui.ctx());
    let key_v = ui.input(|i| i.modifiers.command && i.key_pressed(Key::V));
    let text = ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            Event::Paste(t) => Some(t.clone()),
            _ => None,
        })
    });
    match text {
        Some(t) => {
            let lines = t.lines().count();
            if lines > LONG_PASTE_LINES || t.chars().count() > LONG_PASTE_CHARS {
                draft.attachments.push(Attachment::PastedText {
                    text: t.replace("\r\n", "\n"),
                    lines,
                });
                ui.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Paste(_))));
            }
        }
        None => {
            if (edge || key_v) && paste_from_clipboard(draft) {
                ui.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Paste(_))));
            }
        }
    }
}

/// Row of attachment chips; returns the index to remove, if any.
fn chips_row(ui: &mut Ui, atts: &[Attachment]) -> Option<usize> {
    let mut remove = None;
    ui.horizontal_wrapped(|ui| {
        for (i, a) in atts.iter().enumerate() {
            Frame::new()
                .fill(surface())
                .stroke(Stroke::new(1.0, line()))
                .corner_radius(R_CARD)
                .inner_margin(Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if let Attachment::Image { id, png, .. } = a {
                            ui.add(
                                egui::Image::from_bytes(
                                    format!("bytes://attachment-{id}.png"),
                                    egui::load::Bytes::Shared(png.clone()),
                                )
                                .max_height(THUMB)
                                .max_width(THUMB * 2.0)
                                .corner_radius(4),
                            );
                        }
                        ui.label(RichText::new(a.label()).small().color(muted_color()));
                        if ui
                            .small_button("×")
                            .on_hover_text("Remove attachment")
                            .clicked()
                        {
                            remove = Some(i);
                        }
                    });
                });
        }
    });
    remove
}

/// Max rows in the slash-command popup.
const POPUP_MAX: usize = 5;

/// Popup state kept in egui temp memory, keyed by the input.
#[derive(Clone, Default)]
struct PopupState {
    selected: usize,
    dismissed: bool,
    /// Draft text last frame, to detect edits.
    last_text: String,
    /// Popup rectangle last frame.
    rect: Option<egui::Rect>,
}

fn popup_open_id() -> egui::Id {
    egui::Id::NULL.with("slash_cmd_popup_open")
}

/// True if the slash-command popup was open last frame, so global
/// shortcuts (Esc = interrupt) leave its keys alone.
pub fn popup_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(popup_open_id()))
        .unwrap_or(false)
}

/// Draws one popup row; returns true if it was clicked.
fn command_row(ui: &mut Ui, c: &SlashCommand, selected: bool, id: egui::Id) -> bool {
    let fill = if selected {
        accent().gamma_multiply(0.2)
    } else {
        egui::Color32::TRANSPARENT
    };
    let inner = Frame::new()
        .fill(fill)
        .corner_radius(4)
        .inner_margin(Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let name = RichText::new(format!("/{}", c.name)).strong();
                ui.label(if selected { name.color(accent()) } else { name });
                if !c.argument_hint.is_empty() {
                    ui.label(theme::muted(c.argument_hint.as_str()));
                }
                if !c.description.is_empty() {
                    ui.add(egui::Label::new(theme::muted(c.description.as_str())).truncate());
                }
            });
        });
    let resp = ui.interact(inner.response.rect, id, egui::Sense::click());
    resp.clicked()
}

/// What the prompt box is currently composing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Normal,
    /// Starts with `!`: a local shell command.
    Bash,
    /// Starts with `#`: a memory note.
    Memory,
}

/// Memory (time of the last "nothing to copy" Ctrl+C) for the exit hint.
pub fn ctrl_c_id() -> egui::Id {
    egui::Id::NULL.with("ctrl_c_hint")
}

/// Line under the prompt box: permission mode hint (left), context left (right).
fn status_line(
    ui: &mut Ui,
    mode: Option<&str>,
    ctx_left: Option<f64>,
    kind: InputKind,
    custom: Option<&super::statusline::StatusRun>,
) {
    let now = ui.input(|i| i.time);
    let ctrl_c = ui
        .data(|d| d.get_temp::<f64>(ctrl_c_id()))
        .is_some_and(|t| now - t < 2.0);
    let (text, color) = if ctrl_c {
        ("Press Ctrl+C again to exit", muted_color())
    } else if kind == InputKind::Bash {
        ("! for bash mode", theme::pink())
    } else if kind == InputKind::Memory {
        ("# to memorize", theme::blue())
    } else {
        match mode {
            Some("acceptEdits") => ("⏵⏵ accept edits on (shift+tab to cycle)", theme::purple()),
            Some("plan") => ("⏸ plan mode on (shift+tab to cycle)", theme::teal()),
            Some("auto" | "bypassPermissions") => {
                ("⏵⏵ auto mode on (shift+tab to cycle)", theme::amber())
            }
            _ => ("? for shortcuts", muted_color()),
        }
    };
    if ctrl_c {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(2100));
    }
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(text).small().color(color));
        if let Some(p) = ctx_left
            && p <= 20.0
        {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("Context left until auto-compact: {p:.0}%"))
                        .small()
                        .color(muted_color()),
                );
            });
        }
    });
    if let Some(run) = custom {
        use egui::text::{LayoutJob, TextFormat};
        let mut job = LayoutJob::default();
        for sp in &run.spans {
            let family = if sp.bold {
                theme::semibold_family()
            } else {
                egui::FontFamily::Proportional
            };
            let color = sp
                .color
                .map_or(muted_color(), |(r, g, b)| egui::Color32::from_rgb(r, g, b));
            job.append(
                &sp.text,
                0.0,
                TextFormat {
                    font_id: egui::FontId::new(11.5, family),
                    color,
                    ..Default::default()
                },
            );
        }
        ui.horizontal(|ui| {
            ui.add_space(run.padding as f32 * 6.0);
            ui.add(egui::Label::new(job).truncate());
        });
    }
}

pub fn show(ui: &mut Ui, app: &mut DeckApp, key: SessionKey, actions: &mut Vec<Action>) {
    let Some(s) = app.state.session(key) else {
        return;
    };
    let status = s.status.clone();
    let has_id = s.session_id.is_some();
    let mode = s.mode.clone();
    let ctx_left = (s.last_context_tokens > 0)
        .then(|| context_left_percent(s.model.as_deref(), s.last_context_tokens));
    let alive = app.is_alive(key);
    let custom = app
        .status_runs
        .get(&key)
        .filter(|r| !r.spans.is_empty())
        .cloned();

    egui::Panel::bottom("input_panel")
        .frame(
            Frame::new()
                .fill(bg())
                .inner_margin(Margin::symmetric(14, 10)),
        )
        .show(ui, |ui| {
            if status == SessionStatus::Background {
                reading_column(ui, |ui| {
                    Frame::new()
                        .fill(surface())
                        .stroke(Stroke::new(1.0, line()))
                        .corner_radius(R_CARD)
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(theme::muted(
                                    "This conversation is running in the background in Claude Code. Showing it live.",
                                ));
                                let take = egui::Button::new(
                                    RichText::new("Take over here").color(bg()),
                                )
                                .fill(accent())
                                .stroke(Stroke::NONE);
                                if ui.add_enabled(has_id, take).clicked() {
                                    actions.push(Action::AskTakeOver(key));
                                }
                                if ui
                                    .add_enabled(has_id, egui::Button::new("Fork a copy"))
                                    .clicked()
                                {
                                    actions.push(Action::ForkBackground(key));
                                }
                            });
                        });
                });
                return;
            }
            if !alive || matches!(status, SessionStatus::Finished { .. }) {
                reading_column(ui, |ui| {
                    Frame::new()
                        .fill(surface())
                        .stroke(Stroke::new(1.0, line()))
                        .corner_radius(R_CARD)
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(theme::muted("The conversation has ended."));
                                let btn = egui::Button::new(
                                    RichText::new("Resume conversation").color(bg()),
                                )
                                .fill(accent())
                                .stroke(Stroke::NONE);
                                if ui
                                    .add_enabled(has_id, btn)
                                    .on_disabled_hover_text("No session ID yet")
                                    .clicked()
                                {
                                    actions.push(Action::ResumeSession(key));
                                }
                            });
                        });
                });
                return;
            }

            let id = ui.make_persistent_id(("input", key.0));
            let focused = ui.memory(|m| m.has_focus(id));
            let ctx = ui.ctx().clone();
            let cwd = app
                .state
                .session(key)
                .map(|s| s.cwd.clone())
                .unwrap_or_default();
            let pending_perm = app
                .state
                .session(key)
                .is_some_and(|s| s.pending_permissions().next().is_some());
            app.request_prompts(&cwd);
            // The draft is moved out while this panel runs and put back at the end.
            let mut draft = std::mem::take(app.drafts.entry(key).or_default());
            let cursor_idx = TextEdit::load_state(&ctx, id)
                .and_then(|s| s.cursor.char_range())
                .map(|r| -> usize { r.primary.index.into() });

            // Slash-command popup: keys are consumed here, before the TextEdit.
            let popup_id = ui.make_persistent_id(("cmd_popup", key.0));
            let mut pstate: PopupState = ui.data(|d| d.get_temp(popup_id)).unwrap_or_default();
            let text_now = draft.text.clone();
            if pstate.last_text != text_now {
                pstate.last_text.clone_from(&text_now);
                pstate.selected = 0;
                pstate.dismissed = false;
            }
            // A click on the popup first steals focus from the input, so keep
            // the popup alive while the pointer is over it.
            let pointer_in_popup = pstate.rect.is_some_and(|r| {
                ui.input(|i| i.pointer.hover_pos())
                    .is_some_and(|p| r.contains(p))
            });
            let matches: Vec<SlashCommand> = if (focused || pointer_in_popup)
                && !pstate.dismissed
                && text_now.starts_with('/')
                && !text_now.chars().any(char::is_whitespace)
            {
                app.state
                    .session(key)
                    .map(|s| {
                        filter_commands(
                            &native::merge_commands(&native::native_slash_commands(), &s.commands),
                            &text_now[1..],
                            POPUP_MAX,
                        )
                        .into_iter()
                        .cloned()
                        .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let popup_visible = !matches.is_empty();
            if popup_visible {
                pstate.selected = pstate.selected.min(matches.len() - 1);
            }
            let mut chosen: Option<String> = None;
            if popup_visible && focused {
                let n = matches.len();
                ui.input_mut(|i| {
                    if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                        pstate.selected = (pstate.selected + 1) % n;
                    }
                    if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                        pstate.selected = (pstate.selected + n - 1) % n;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Escape) {
                        pstate.dismissed = true;
                    }
                    let tab = i.consume_key(Modifiers::NONE, Key::Tab);
                    let enter = !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter);
                    if tab || enter {
                        chosen = Some(matches[pstate.selected].name.clone());
                    }
                });
            }

            // `@file` mentions.
            let pointer_in_mention = draft.mention_rect.is_some_and(|r| {
                ui.input(|i| i.pointer.hover_pos())
                    .is_some_and(|p| r.contains(p))
            });
            let mention = if (focused || pointer_in_mention)
                && !popup_visible
                && draft.search.is_none()
                && draft.save.is_none()
            {
                cursor_idx.and_then(|c| mention_query(&text_now, c))
            } else {
                None
            };
            if mention.is_none() {
                draft.mention_dismissed = None;
            }
            let mention_matches: Vec<String> = match &mention {
                Some((start, q)) if !q.is_empty() && draft.mention_dismissed != Some(*start) => {
                    app.request_files(&cwd);
                    app.file_cache
                        .get(&cwd)
                        .and_then(|o| o.as_ref())
                        .map(|idx| {
                            rank_files(idx, q, MENTION_MAX)
                                .into_iter()
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default()
                }
                _ => Vec::new(),
            };
            let mention_visible = !mention_matches.is_empty();
            if let Some((_, q)) = &mention
                && draft.mention_last != *q
            {
                draft.mention_last.clone_from(q);
                draft.mention_sel = 0;
            }
            draft.mention_sel = draft
                .mention_sel
                .min(mention_matches.len().saturating_sub(1));
            let mut mention_chosen: Option<usize> = None;
            if mention_visible && focused {
                let n = mention_matches.len();
                let start = mention.as_ref().map(|m| m.0);
                let sel = &mut draft.mention_sel;
                let dismissed = &mut draft.mention_dismissed;
                ui.input_mut(|i| {
                    if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                        *sel = (*sel + 1) % n;
                    }
                    if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                        *sel = (*sel + n - 1) % n;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Escape) {
                        *dismissed = start;
                    }
                    let tab = i.consume_key(Modifiers::NONE, Key::Tab);
                    let enter = !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter);
                    if tab || enter {
                        mention_chosen = Some(*sel);
                    }
                });
            }

            // Ctrl+R: reverse search over past prompts.
            if draft.search.is_none()
                && draft.save.is_none()
                && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::R))
            {
                let entries = prompt_entries(&app.state, &app.prompt_cache, key, &cwd);
                draft.hist.set_entries(entries);
                draft.search = Some(SearchState {
                    fresh: true,
                    ..SearchState::default()
                });
            }
            let search_open = draft.search.is_some();
            let mut search_pick: Option<String> = None;
            let mut search_close = false;
            let search_results: Vec<String> = match &draft.search {
                Some(st) => draft.hist.search(&st.query, SEARCH_MAX),
                None => Vec::new(),
            };
            if let Some(st) = draft.search.as_mut() {
                if st.last_query != st.query {
                    st.last_query.clone_from(&st.query);
                    st.selected = 0;
                }
                st.selected = st.selected.min(search_results.len().saturating_sub(1));
                let n = search_results.len();
                ui.input_mut(|i| {
                    if n > 0 && i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                        st.selected = (st.selected + 1) % n;
                    }
                    if n > 0 && i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                        st.selected = (st.selected + n - 1) % n;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Enter) {
                        search_pick = search_results.get(st.selected).cloned();
                        search_close = true;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Escape) {
                        search_close = true;
                    }
                });
            }

            // `#` memory: where to save.
            let mut save_choice: Option<bool> = None;
            let mut save_cancel = false;
            if let Some(sv) = draft.save.as_mut() {
                ui.input_mut(|i| {
                    if i.consume_key(Modifiers::NONE, Key::Num1) {
                        save_choice = Some(true);
                    }
                    if i.consume_key(Modifiers::NONE, Key::Num2) {
                        save_choice = Some(false);
                    }
                    if i.consume_key(Modifiers::NONE, Key::ArrowDown)
                        || i.consume_key(Modifiers::NONE, Key::ArrowUp)
                    {
                        sv.sel = 1 - sv.sel;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Enter) {
                        save_choice = Some(sv.sel == 0);
                    }
                    if i.consume_key(Modifiers::NONE, Key::Escape) {
                        save_cancel = true;
                    }
                    super::pickers::swallow_digit_text(i);
                });
            }
            let save_open = draft.save.is_some();

            // `/model`, `/effort`, `/resume` pickers.
            let mut picker_open = false;
            if let Some(p) = app.picker.as_mut().filter(|p| p.key == key) {
                picker_open = true;
                match pickers::show(ui, p) {
                    pickers::Outcome::Chosen(i) => actions.push(Action::PickerChosen(i)),
                    pickers::Outcome::Cancel => actions.push(Action::PickerCancel),
                    pickers::Outcome::None => {}
                }
            }

            // Shift+Tab cycles the permission mode.
            if focused
                && !popup_visible
                && !mention_visible
                && !search_open
                && !save_open
                && !picker_open
                && !pending_perm
                && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Tab))
            {
                let cur = mode.clone().unwrap_or_else(|| app.settings.mode.clone());
                let next = next_mode(&cur).to_owned();
                app.settings.mode.clone_from(&next);
                actions.push(Action::SetMode(next));
            }

            // Up / Down walk the prompt history.
            if focused
                && !popup_visible
                && !mention_visible
                && !search_open
                && !save_open
                && !picker_open
            {
                let c = cursor_idx.unwrap_or_else(|| text_now.chars().count());
                let first_line = !text_now.chars().take(c).any(|ch| ch == '\n');
                let last_line = !text_now.chars().skip(c).any(|ch| ch == '\n');
                let up =
                    first_line && ui.input(|i| i.key_pressed(Key::ArrowUp) && !i.modifiers.any());
                let down = last_line
                    && draft.hist.is_navigating()
                    && ui.input(|i| i.key_pressed(Key::ArrowDown) && !i.modifiers.any());
                let mut loaded: Option<String> = None;
                if up {
                    if !draft.hist.is_navigating() {
                        let entries = prompt_entries(&app.state, &app.prompt_cache, key, &cwd);
                        draft.hist.set_entries(entries);
                    }
                    loaded = draft.hist.older(&text_now);
                } else if down {
                    loaded = draft.hist.newer();
                }
                if let Some(t) = loaded {
                    ui.input_mut(|i| {
                        i.consume_key(Modifiers::NONE, Key::ArrowUp);
                        i.consume_key(Modifiers::NONE, Key::ArrowDown);
                    });
                    set_cursor(&ctx, id, t.chars().count());
                    draft.text = t;
                }
            }

            // Enter sends; Shift+Enter falls through to the text edit (newline).
            let enter = focused
                && !popup_visible
                && !mention_visible
                && !search_open
                && !save_open
                && !picker_open
                && ui.input_mut(|i| {
                    !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter)
                });

            // -- popups (drawn above the box) --
            if popup_visible && !pstate.dismissed {
                pstate.rect = popup_frame(ui, |ui| {
                    for (i, c) in matches.iter().enumerate() {
                        if command_row(ui, c, i == pstate.selected, popup_id.with(i)) {
                            chosen = Some(c.name.clone());
                        }
                    }
                });
            } else {
                pstate.rect = None;
            }
            draft.mention_rect = if mention_visible {
                let sel = draft.mention_sel;
                popup_frame(ui, |ui| {
                    for (i, p) in mention_matches.iter().enumerate() {
                        if plain_row(ui, &format!("@{p}"), i == sel, popup_id.with(("m", i))) {
                            mention_chosen = Some(i);
                        }
                    }
                })
            } else {
                None
            };
            if let Some(st) = draft.search.as_mut() {
                let sel = st.selected;
                let search_id = ui.make_persistent_id(("search", key.0));
                popup_frame(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("search prompts:").color(muted_color()));
                        let r = ui.add(
                            TextEdit::singleline(&mut st.query)
                                .id(search_id)
                                .frame(Frame::NONE)
                                .desired_width(ui.available_width()),
                        );
                        if st.fresh {
                            r.request_focus();
                            st.fresh = false;
                        }
                    });
                    for (i, p) in search_results.iter().enumerate() {
                        let one_line = p.split_whitespace().collect::<Vec<_>>().join(" ");
                        if plain_row(
                            ui,
                            &trunc(&one_line, 140),
                            i == sel,
                            popup_id.with(("s", i)),
                        ) {
                            search_pick = Some(p.clone());
                            search_close = true;
                        }
                    }
                });
            }
            if let Some(sv) = draft.save.as_mut() {
                let sel = sv.sel;
                popup_frame(ui, |ui| {
                    ui.label(RichText::new("Save to:").color(muted_color()));
                    if plain_row(
                        ui,
                        "1. Project memory (./CLAUDE.md)",
                        sel == 0,
                        popup_id.with("save1"),
                    ) {
                        save_choice = Some(true);
                    }
                    if plain_row(
                        ui,
                        "2. User memory (~/.claude/CLAUDE.md)",
                        sel == 1,
                        popup_id.with("save2"),
                    ) {
                        save_choice = Some(false);
                    }
                });
            }

            // -- apply popup results --
            let mut draft_text_changed = false;
            if let Some(name) = chosen {
                let text = format!("/{name} ");
                set_cursor(&ctx, id, text.chars().count());
                draft.text = text;
                ui.memory_mut(|m| m.request_focus(id));
                draft_text_changed = true;
            }
            if let Some(i) = mention_chosen
                && let (Some((start, _)), Some(path)) = (&mention, mention_matches.get(i))
            {
                let c = cursor_idx.unwrap_or_else(|| draft.text.chars().count());
                let (t, nc) = apply_mention(&draft.text, *start, c, path);
                draft.text = t;
                set_cursor(&ctx, id, nc);
                draft.mention_dismissed = None;
                ui.memory_mut(|m| m.request_focus(id));
            }
            if search_close {
                draft.search = None;
                if let Some(t) = search_pick {
                    set_cursor(&ctx, id, t.chars().count());
                    draft.text = t;
                }
                ui.memory_mut(|m| m.request_focus(id));
            }
            if save_cancel {
                draft.save = None;
                ui.memory_mut(|m| m.request_focus(id));
            }
            if let Some(project) = save_choice
                && let Some(sv) = draft.save.take()
            {
                actions.push(Action::SaveMemory {
                    key,
                    project,
                    text: sv.text,
                });
                draft.text.clear();
                ui.memory_mut(|m| m.request_focus(id));
            }
            if draft_text_changed {
                pstate.last_text.clone_from(&draft.text);
                pstate.selected = 0;
                pstate.dismissed = false;
            }
            let open = (popup_visible && !pstate.dismissed)
                || mention_visible
                || search_open
                || save_open
                || picker_open;
            ui.data_mut(|d| {
                d.insert_temp(popup_id, pstate);
                d.insert_temp(popup_open_id(), open);
            });
            collect_incoming(ui, &mut draft, focused);

            let kind = if draft.text.starts_with('!') {
                InputKind::Bash
            } else if draft.text.starts_with('#') {
                InputKind::Memory
            } else {
                InputKind::Normal
            };
            let (prefix, kind_color) = match kind {
                InputKind::Bash => ("!", Some(theme::pink())),
                InputKind::Memory => ("#", Some(theme::blue())),
                InputKind::Normal => (">", None),
            };
            let border = kind_color.unwrap_or(if focused { theme::line_focus() } else { line() });
            let mut send = enter;
            reading_column(ui, |ui| {
                Frame::new()
                    .fill(raised())
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(R_CARD)
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if !draft.attachments.is_empty() {
                            if let Some(i) = chips_row(ui, &draft.attachments) {
                                draft.attachments.remove(i);
                            }
                            ui.add_space(4.0);
                        }
                        ui.horizontal_top(|ui| {
                            ui.label(
                                RichText::new(prefix).color(kind_color.unwrap_or(muted_color())),
                            );
                            let btn_w = 92.0;
                            let edit_w = (ui.available_width() - btn_w - 8.0).max(80.0);
                            let line_h = ui.text_style_height(&egui::TextStyle::Body);
                            ScrollArea::vertical()
                                .id_salt(("input_scroll", key.0))
                                .max_height(line_h * 8.0 + 8.0)
                                .max_width(edit_w)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.add(
                                        TextEdit::multiline(&mut draft.text)
                                            .id(id)
                                            .frame(Frame::NONE)
                                            .desired_rows(2)
                                            .desired_width(ui.available_width())
                                            .hint_text("Message to Claude"),
                                    );
                                });
                            let has_content =
                                !draft.text.trim().is_empty() || !draft.attachments.is_empty();
                            let stop = status == SessionStatus::Running && !has_content;
                            if stop {
                                let b = egui::Button::new(RichText::new("Stop").color(red()))
                                    .stroke(Stroke::new(1.0, red()));
                                if ui
                                    .add_sized([btn_w, 28.0], b)
                                    .on_hover_text("Esc")
                                    .clicked()
                                {
                                    actions.push(Action::Interrupt(key));
                                }
                            } else {
                                let b = egui::Button::new(RichText::new("Send").color(bg()))
                                    .fill(accent())
                                    .stroke(Stroke::NONE);
                                if ui
                                    .add_enabled_ui(has_content, |ui| {
                                        ui.add_sized([btn_w, 28.0], b)
                                    })
                                    .inner
                                    .on_hover_text("Enter sends · Shift+Enter new line")
                                    .clicked()
                                {
                                    send = true;
                                }
                            }
                        });
                    });
                status_line(ui, mode.as_deref(), ctx_left, kind, custom.as_ref());
            });
            if send && (!draft.text.trim().is_empty() || !draft.attachments.is_empty()) {
                match kind {
                    InputKind::Bash => {
                        let cmd = draft.text[1..].trim().to_owned();
                        if !cmd.is_empty() {
                            actions.push(Action::Shell(key, cmd));
                            draft.text.clear();
                            draft.hist.reset();
                        }
                    }
                    InputKind::Memory => {
                        let text = draft.text[1..].trim().to_owned();
                        if !text.is_empty() {
                            draft.save = Some(SaveState { text, sel: 0 });
                        }
                    }
                    InputKind::Normal => {
                        let text = draft.text.trim().to_owned();
                        let atts = std::mem::take(&mut draft.attachments);
                        actions.push(Action::Send(key, text, atts));
                        draft.text.clear();
                        draft.hist.reset();
                    }
                }
                ui.memory_mut(|m| m.request_focus(id));
            }
            app.drafts.insert(key, draft);
        });
}

/// Moves the text cursor of the input to a char index.
fn set_cursor(ctx: &egui::Context, id: egui::Id, idx: usize) {
    let mut st = TextEdit::load_state(ctx, id).unwrap_or_default();
    st.cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(idx))));
    st.store(ctx, id);
}

/// Past prompts for Up / Ctrl+R: the project's history, then this session's messages.
fn prompt_entries(
    state: &AppState,
    cache: &HashMap<String, Option<Vec<String>>>,
    key: SessionKey,
    cwd: &str,
) -> Vec<String> {
    let mut v = cache.get(cwd).and_then(Clone::clone).unwrap_or_default();
    if let Some(s) = state.session(key) {
        for it in &s.transcript {
            if let Item::UserText { text, .. } = it {
                v.push(text.clone());
            }
        }
    }
    v
}

/// Framed popup above the prompt box; returns its rect.
pub(super) fn popup_frame(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> Option<egui::Rect> {
    reading_column(ui, |ui| {
        let r = Frame::new()
            .fill(surface())
            .stroke(Stroke::new(1.0, line()))
            .corner_radius(R_CARD)
            .inner_margin(Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                add(ui);
            });
        ui.add_space(4.0);
        Some(r.response.rect)
    })
}

/// One-line popup row; returns true if clicked.
pub(super) fn plain_row(ui: &mut Ui, text: &str, selected: bool, id: egui::Id) -> bool {
    let fill = if selected {
        accent().gamma_multiply(0.2)
    } else {
        egui::Color32::TRANSPARENT
    };
    let inner = Frame::new()
        .fill(fill)
        .corner_radius(4)
        .inner_margin(Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let t = RichText::new(text);
            ui.add(egui::Label::new(if selected { t.color(accent()) } else { t }).truncate());
        });
    ui.interact(inner.response.rect, id, egui::Sense::click())
        .clicked()
}
