//! Execution of the native slash commands (see [`super::native`]).

use std::path::{Path, PathBuf};

use super::native::{self, NativeCmd};
use super::pickers::{Picker, PickerItem, PickerKind};
use super::{Action, DeckApp, Launch, MODELS};
use crate::session::SessionKey;
use crate::state::{ContextInfo, Item, NoteKind, SessionStatus, simple_context};

impl DeckApp {
    fn push_note(&mut self, k: SessionKey, kind: NoteKind, text: impl Into<String>) {
        if let Some(s) = self.state.session_mut(k) {
            s.transcript.push(Item::Note {
                kind,
                text: text.into(),
                at: chrono::Local::now(),
            });
        }
    }

    /// Runs a native command for session `k`.
    pub(super) fn run_native(&mut self, k: SessionKey, cmd: NativeCmd) {
        match cmd {
            NativeCmd::Model(Some(m)) => self.set_model_for(k, &m),
            NativeCmd::Model(None) => self.open_model_picker(k),
            NativeCmd::Clear => self.replace_session(k),
            NativeCmd::Resume => self.open_resume_picker(k),
            NativeCmd::Context => self.show_context(k),
            NativeCmd::Cost => {
                let Some(s) = self.state.session(k) else {
                    return;
                };
                let ms: u64 = s
                    .transcript
                    .iter()
                    .map(|i| match i {
                        Item::TurnSummary(t) => t.duration_ms,
                        _ => 0,
                    })
                    .sum();
                let text = native::format_cost(&s.usage, ms);
                self.push_note(k, NoteKind::Info, text);
            }
            NativeCmd::Export(arg) => self.export(k, arg),
            NativeCmd::AddDir(None) => {
                self.push_note(k, NoteKind::Info, "Usage: /add-dir <path>");
            }
            NativeCmd::AddDir(Some(p)) => self.add_dir(k, &p),
            NativeCmd::Effort(None) => self.open_effort_picker(k),
            NativeCmd::Effort(Some(level)) => self.set_effort(k, &level),
            NativeCmd::Help => self.push_note(k, NoteKind::Info, native::help_text()),
        }
    }

    // -- /model -----------------------------------------------------------

    fn set_model_for(&mut self, k: SessionKey, model: &str) {
        let Some(h) = self.handles.get(&k) else {
            self.push_note(k, NoteKind::Error, "This conversation has ended.");
            return;
        };
        match h.set_model(model) {
            Ok(()) => {
                self.settings.model = model.to_owned();
                if let Some(s) = self.state.session_mut(k) {
                    s.model = Some(model.to_owned());
                }
                self.push_note(k, NoteKind::Info, format!("Set model to {model}"));
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn open_model_picker(&mut self, k: SessionKey) {
        let current = self
            .state
            .session(k)
            .and_then(|s| s.model.clone())
            .unwrap_or_default();
        let mut names: Vec<String> = ["opus", "sonnet", "haiku"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        // The current model and the configured one, when they are not aliases above.
        for extra in [current.clone(), self.settings.model.clone()] {
            let known = names.contains(&extra);
            let covered = MODELS.contains(&extra.as_str()) && extra != "fable";
            if !extra.is_empty() && !known && !covered {
                names.push(extra);
            }
        }
        let items: Vec<PickerItem> = names
            .into_iter()
            .map(|n| PickerItem {
                checked: !current.is_empty() && (current == n || current.contains(&n)),
                label: n,
                detail: String::new(),
            })
            .collect();
        self.picker = Some(Picker {
            key: k,
            kind: PickerKind::Model,
            title: "Select a model:".into(),
            selected: items.iter().position(|i| i.checked).unwrap_or(0),
            items,
        });
    }

    // -- /effort and /add-dir ---------------------------------------------

    fn open_effort_picker(&mut self, k: SessionKey) {
        let current = self.state.session(k).and_then(|s| s.effort.clone());
        let items: Vec<PickerItem> = native::EFFORT_LEVELS
            .iter()
            .map(|l| PickerItem {
                label: (*l).to_owned(),
                detail: String::new(),
                checked: current.as_deref() == Some(*l),
            })
            .collect();
        self.picker = Some(Picker {
            key: k,
            kind: PickerKind::Effort,
            title: "Select the effort level:".into(),
            selected: items.iter().position(|i| i.checked).unwrap_or(2),
            items,
        });
    }

    fn set_effort(&mut self, k: SessionKey, level: &str) {
        if !native::is_effort(level) {
            self.push_note(
                k,
                NoteKind::Error,
                format!(
                    "Unknown effort level \"{level}\". Use one of: {}",
                    native::EFFORT_LEVELS.join(", ")
                ),
            );
            return;
        }
        let Some(s) = self.state.session(k) else {
            return;
        };
        let dirs = s.extra_dirs.clone();
        self.restart_with(
            k,
            dirs,
            Some(level.to_owned()),
            format!("Effort set to {level}"),
            false,
        );
    }

    fn add_dir(&mut self, k: SessionKey, arg: &str) {
        let Some(s) = self.state.session(k) else {
            return;
        };
        let arg = arg.trim().trim_matches('"');
        let mut path = PathBuf::from(arg);
        if path.is_relative() {
            path = Path::new(&s.cwd).join(path);
        }
        if !path.is_dir() {
            self.push_note(
                k,
                NoteKind::Error,
                format!("\"{arg}\" is not a folder that exists."),
            );
            return;
        }
        let mut dirs = s.extra_dirs.clone();
        if dirs.contains(&path) {
            self.push_note(k, NoteKind::Info, format!("{arg} was already added."));
            return;
        }
        dirs.push(path);
        let effort = s.effort.clone();
        self.restart_with(
            k,
            dirs,
            effort,
            format!("Added {arg} to the allowed folders"),
            false,
        );
    }

    /// Restarts the process with `--resume` and new `--add-dir` / `--effort`
    /// options, keeping the visible transcript. The new session gets `note`.
    fn restart_with(
        &mut self,
        k: SessionKey,
        extra_dirs: Vec<PathBuf>,
        effort: Option<String>,
        note: String,
        fork: bool,
    ) -> Option<SessionKey> {
        let s = self.state.session(k)?;
        if matches!(s.status, SessionStatus::Running) {
            self.push_note(
                k,
                NoteKind::Error,
                "Wait for the current turn to finish, or press Esc, and try again.",
            );
            return None;
        }
        let Some(id) = s.session_id.clone() else {
            self.push_note(
                k,
                NoteKind::Error,
                "Send a message first: the conversation has no session yet.",
            );
            return None;
        };
        let (cwd, title, items) = (s.cwd.clone(), s.title.clone(), s.transcript.clone());
        let worktree = s.worktree.clone();
        let launch = Launch {
            extra_dirs,
            effort,
            mode: s.mode.clone(),
            rewind_points: s.rewind_points.clone(),
            last_assistant_uuid: s.last_assistant_uuid.clone(),
            fork,
            ..Launch::default()
        };
        let new_key = self.spawn_session_with(cwd, Some((id, title, items)), worktree, launch)?;
        self.remove_session(k);
        self.push_note(new_key, NoteKind::Info, note);
        Some(new_key)
    }

    /// [`Self::restart_with`] keeping the folders and effort of the session.
    pub(super) fn restart_with_current(
        &mut self,
        k: SessionKey,
        note: &str,
        fork: bool,
    ) -> Option<SessionKey> {
        let s = self.state.session(k)?;
        let (dirs, effort) = (s.extra_dirs.clone(), s.effort.clone());
        self.restart_with(k, dirs, effort, note.to_owned(), fork)
    }

    // -- /clear and /new --------------------------------------------------

    /// Replaces the conversation with a fresh one in the same folder and mode.
    fn replace_session(&mut self, k: SessionKey) {
        let Some(s) = self.state.session(k) else {
            return;
        };
        let (cwd, worktree) = (s.cwd.clone(), s.worktree.clone());
        let launch = Launch {
            extra_dirs: s.extra_dirs.clone(),
            effort: s.effort.clone(),
            mode: s.mode.clone(),
            ..Launch::default()
        };
        if self
            .spawn_session_with(cwd, None, worktree, launch)
            .is_some()
        {
            self.remove_session(k);
        }
    }

    // -- /resume ----------------------------------------------------------

    fn open_resume_picker(&mut self, k: SessionKey) {
        let Some(cwd) = self.state.session(k).map(|s| s.cwd.clone()) else {
            return;
        };
        let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_lowercase();
        let want = norm(&cwd);
        let now = chrono::Local::now();
        let entries: Vec<_> = self
            .history
            .iter()
            .filter(|e| e.cwd.as_deref().is_some_and(|c| norm(c) == want))
            .take(9)
            .cloned()
            .collect();
        if entries.is_empty() {
            self.push_note(
                k,
                NoteKind::Info,
                "No previous conversations in this folder.",
            );
            return;
        }
        let items = entries
            .iter()
            .map(|e| PickerItem {
                label: super::trunc(&e.title, 70),
                detail: native::rel_time(now, e.modified),
                checked: false,
            })
            .collect();
        self.picker = Some(Picker {
            key: k,
            kind: PickerKind::Resume(entries),
            title: "Resume a conversation:".into(),
            items,
            selected: 0,
        });
    }

    // -- rewind (Esc Esc) -------------------------------------------------

    /// Opens the picker with the user's previous messages, newest first.
    pub(super) fn open_rewind_picker(&mut self, k: SessionKey) {
        let Some(s) = self.state.session(k) else {
            return;
        };
        let mut idxs: Vec<usize> = Vec::new();
        let mut items: Vec<PickerItem> = Vec::new();
        for (n, p) in s.rewind_points.iter().enumerate().rev() {
            let Some(Item::UserText { text, .. }) = s.transcript.get(p.item_index) else {
                continue;
            };
            let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
            items.push(PickerItem {
                label: super::trunc(first.trim(), 80),
                detail: if items.is_empty() {
                    "(current)".into()
                } else {
                    String::new()
                },
                checked: false,
            });
            idxs.push(n);
        }
        if items.is_empty() {
            self.push_note(k, NoteKind::Info, "Nothing to rewind to yet.");
            return;
        }
        self.picker = Some(Picker {
            key: k,
            kind: PickerKind::Rewind(idxs),
            title: "Rewind to before a message:".into(),
            items,
            selected: 0,
        });
    }

    /// Relaunches the conversation forked just before the chosen message and
    /// puts that message back in the input box.
    fn rewind_to(&mut self, k: SessionKey, point: usize) {
        let Some(s) = self.state.session(k) else {
            return;
        };
        if matches!(s.status, SessionStatus::Running) {
            return;
        }
        let Some(p) = s.rewind_points.get(point).cloned() else {
            return;
        };
        let Some(Item::UserText { text, .. }) = s.transcript.get(p.item_index) else {
            return;
        };
        let text = text.clone();
        let kept: Vec<Item> = s.transcript[..p.item_index].to_vec();
        let had_earlier_user = kept.iter().any(|i| matches!(i, Item::UserText { .. }));
        let (cwd, title, worktree) = (s.cwd.clone(), s.title.clone(), s.worktree.clone());
        let id = s.session_id.clone();
        let mut launch = Launch {
            extra_dirs: s.extra_dirs.clone(),
            effort: s.effort.clone(),
            mode: s.mode.clone(),
            rewind_points: s.rewind_points[..point].to_vec(),
            last_assistant_uuid: p.prev_uuid.clone(),
            fork_at: p.prev_uuid.clone(),
            fork: false,
        };
        let resume = match (&p.prev_uuid, id) {
            (Some(_), Some(id)) => Some((id, title, kept)),
            (None, _) if !had_earlier_user => {
                // Before the very first message: a fresh conversation.
                launch.fork_at = None;
                None
            }
            _ => {
                self.push_note(
                    k,
                    NoteKind::Error,
                    "Cannot rewind to that message (no checkpoint for it).",
                );
                return;
            }
        };
        if let Some(new_key) = self.spawn_session_with(cwd, resume, worktree, launch) {
            self.remove_session(k);
            self.drafts.entry(new_key).or_default().text = text;
            self.push_note(
                new_key,
                NoteKind::Info,
                "Rewound: edit the message and send it again.",
            );
        }
    }

    // -- pickers ----------------------------------------------------------

    /// The user chose item `i` of the open picker.
    pub(super) fn picker_chosen(&mut self, i: usize) {
        let Some(p) = self.picker.take() else {
            return;
        };
        let Some(item) = p.items.get(i) else {
            return;
        };
        match p.kind {
            PickerKind::Model => self.set_model_for(p.key, &item.label),
            PickerKind::Effort => self.set_effort(p.key, &item.label),
            PickerKind::Rewind(points) => {
                if let Some(n) = points.get(i) {
                    self.rewind_to(p.key, *n);
                }
            }
            PickerKind::Resume(entries) => {
                if let Some(e) = entries.get(i) {
                    self.auto_resume = true;
                    self.perform(Action::OpenHistory(Box::new(e.clone())));
                }
            }
        }
    }

    // -- /context ---------------------------------------------------------

    fn show_context(&mut self, k: SessionKey) {
        // Ask the CLI for the full breakdown; the answer becomes an `Item::Context`
        // (or the estimate if the request fails).
        let asked = self
            .handles
            .get(&k)
            .is_some_and(|h| h.request_context_usage().is_ok());
        if !asked {
            let info: Option<ContextInfo> = self
                .state
                .session(k)
                .map(|s| simple_context(s.model.as_deref(), s.last_context_tokens));
            if let (Some(info), Some(s)) = (info, self.state.session_mut(k)) {
                s.transcript.push(Item::Context(info));
            }
        }
    }

    // -- /export ----------------------------------------------------------

    fn export(&mut self, k: SessionKey, arg: Option<String>) {
        let Some(s) = self.state.session(k) else {
            return;
        };
        let md = native::export_markdown(&s.transcript);
        match arg {
            Some(name) => {
                let name = name.trim().trim_matches('"').to_owned();
                let mut path = PathBuf::from(&name);
                if path.is_relative() {
                    path = Path::new(&s.cwd).join(path);
                }
                match std::fs::write(&path, md) {
                    Ok(()) => self.push_note(
                        k,
                        NoteKind::Info,
                        format!("Exported the conversation to {name}"),
                    ),
                    Err(e) => self.push_note(k, NoteKind::Error, format!("Could not export: {e}")),
                }
            }
            None => {
                self.ctx.copy_text(md);
                self.push_note(k, NoteKind::Info, "Conversation copied to the clipboard");
            }
        }
    }
}
