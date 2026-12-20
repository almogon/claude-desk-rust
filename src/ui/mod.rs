//! egui front end. `DeckApp` owns the core `AppState`, the live
//! `SessionHandle`s and all UI-only state. Views never mutate the core
//! directly: they push [`Action`]s that `DeckApp` applies at the end of the frame.

pub mod chat;
mod commands;
pub mod diff;
pub mod header;
pub mod inline_diff;
pub mod input;
pub mod menu;
pub mod native;
pub mod permission;
pub mod pickers;
pub mod settings;
pub mod sidebar;
mod statusline;
pub mod subagents;
pub mod theme;
pub mod usage;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use egui_commonmark::CommonMarkCache;
use serde::{Deserialize, Serialize};

use crate::git::{self, FileDiff, WorktreeInfo};
use crate::history::{self, HistoryEntry, LoadedSession};
use crate::input_tools::{self, ShellOutput};
use crate::protocol::{Attachment, Incoming, PermissionDecision, PermissionMode};
use crate::session::{
    self, Notifier, SessionConfig, SessionEvent, SessionEventKind, SessionHandle, SessionKey,
    run_usage_command,
};
use crate::state::{AppState, Item, NewSession, PendingReason, SessionStatus};

/// Models offered in the header (CLI aliases).
pub const MODELS: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

/// Version each alias resolved to when this was written; replaced by the
/// version of a real model id seen in any session of the same family.
const MODEL_VERSIONS: [(&str, &str); 4] = [
    ("opus", "5.5"),
    ("sonnet", "5.5"),
    ("haiku", "5.5"),
    ("fable", "5.2"),
];

/// Family and version of a model id such as `claude-opus-5-5` or
/// `claude-sonnet-5-5-20261001` -> `("opus", "5.5")`.
pub fn model_version(id: &str) -> Option<(String, String)> {
    let mut parts = id.strip_prefix("claude-")?.split('-');
    let family = parts.next()?.to_owned();
    let major = parts.next().filter(|p| p.len() <= 2)?.parse::<u32>().ok()?;
    let version = match parts.next().filter(|p| p.len() <= 2).map(str::parse::<u32>) {
        Some(Ok(minor)) => format!("{major}.{minor}"),
        _ => major.to_string(),
    };
    Some((family, version))
}

/// Label of a model alias for the dropdown: `opus` -> `Opus 5.5`. `seen` are
/// real model ids reported by the CLI; the last one of the family wins.
pub fn model_label<'a>(alias: &str, seen: impl IntoIterator<Item = &'a str>) -> String {
    let version = seen
        .into_iter()
        .filter_map(model_version)
        .filter(|(f, _)| f == alias)
        .map(|(_, v)| v)
        .last()
        .or_else(|| {
            MODEL_VERSIONS
                .iter()
                .find(|(a, _)| *a == alias)
                .map(|(_, v)| (*v).to_owned())
        });
    let mut name: String = alias.chars().take(1).flat_map(char::to_uppercase).collect();
    name.push_str(&alias[alias.chars().next().map_or(0, char::len_utf8)..]);
    match version {
        Some(v) => format!("{name} {v}"),
        None => name,
    }
}

/// Modes offered in the header: CLI value and Spanish label.
pub const MODES: [(&str, &str); 4] = [
    ("default", "Ask (default)"),
    ("acceptEdits", "Accept edits"),
    ("plan", "Plan"),
    ("bypassPermissions", "Bypass permissions (dangerous)"),
];

/// Spanish label for a CLI permission mode.
pub fn mode_label(mode: &str) -> String {
    MODES
        .iter()
        .find(|(m, _)| *m == mode)
        .map(|(_, l)| (*l).to_owned())
        .unwrap_or_else(|| mode.to_owned())
}

/// Tab of the bottom panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BottomTab {
    #[default]
    Subagents,
    Usage,
}

/// Persisted user settings (eframe storage). Panel sizes are persisted by
/// egui itself (its memory is saved by eframe).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folder: String,
    pub model: String,
    pub mode: String,
    pub bottom_tab: BottomTab,
    pub all_subagents: bool,
    /// Bottom panel folded to its tab bar.
    pub bottom_collapsed: bool,
    /// Show throwaway sessions (temp dir, `target/tmp`, `sandbox`) in the history.
    pub show_test_sessions: bool,
    /// Diff side panel open.
    pub diff_open: bool,
    /// Run new conversations in their own git worktree (when the folder is a repo).
    pub use_worktree: bool,
    /// Name of the active theme (custom themes first, then presets).
    pub theme: String,
    /// User-defined palettes.
    pub custom_themes: Vec<theme::CustomTheme>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            folder: dirs::home_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| ".".into()),
            model: "sonnet".into(),
            mode: "default".into(),
            bottom_tab: BottomTab::Subagents,
            all_subagents: false,
            bottom_collapsed: false,
            show_test_sessions: false,
            diff_open: false,
            use_worktree: false,
            theme: theme::DEFAULT_THEME.into(),
            custom_themes: Vec::new(),
        }
    }
}

/// Result of one diff refresh.
pub enum DiffOutcome {
    NotRepo,
    Files(Vec<FileDiff>),
    Error(String),
}

/// Last diff computed, with the folder it belongs to.
pub struct DiffView {
    pub cwd: String,
    pub outcome: DiffOutcome,
}

/// A past session opened read-only.
pub struct HistoryView {
    pub entry: HistoryEntry,
    pub loaded: LoadedSession,
}

/// What the center area shows.
pub enum Selected {
    Session(SessionKey),
    History(Box<HistoryView>),
}

/// Intent produced by a view, applied by [`DeckApp::perform`].
pub enum Action {
    NewConversation,
    Select(SessionKey),
    OpenHistory(Box<HistoryEntry>),
    /// Ask for confirmation before deleting a history entry from disk.
    AskDeleteHistory(Box<HistoryEntry>),
    /// Permanently delete a history entry (already confirmed).
    DeleteHistory(Box<HistoryEntry>),
    /// Resume a finished live session or the open history view.
    ResumeSession(SessionKey),
    ResumeHistory,
    Close(SessionKey),
    Delete(SessionKey),
    Send(SessionKey, String, Vec<Attachment>),
    Interrupt(SessionKey),
    /// Ask for confirmation before stopping a background session to resume it here.
    AskTakeOver(SessionKey),
    /// Stop the background session (`claude stop`) and resume it here.
    TakeOver(SessionKey),
    /// Resume a copy of the background session (`--fork-session`).
    ForkBackground(SessionKey),
    Permission {
        key: SessionKey,
        request_id: String,
        decision: PermissionDecision,
        /// Extra instructions, sent as a user message right after an allow.
        note: Option<String>,
    },
    /// Approve an `ExitPlanMode` request (optionally with an edited plan in
    /// `updated_input`) and switch that session to `mode`.
    ApprovePlan {
        key: SessionKey,
        request_id: String,
        updated_input: serde_json::Value,
        mode: PermissionMode,
        /// Extra instructions, sent as a user message after the mode change.
        note: Option<String>,
    },
    SetModel(String),
    SetMode(String),
    /// An item of the open picker was chosen / the picker was dismissed.
    PickerChosen(usize),
    PickerCancel,
    /// Run a `!` command locally in the session's folder.
    Shell(SessionKey, String),
    /// Save a `#` note to project (`true`) or user memory.
    SaveMemory {
        key: SessionKey,
        project: bool,
        text: String,
    },
    PickFolder(FolderTarget),
    RefreshHistory,
    RefreshUsage,
    RefreshDiff,
    ToggleDiff,
    /// Run a native command on the active session (menu entries).
    Native(native::NativeCmd),
    OpenSettings(settings::SettingsTab),
    OpenAbout,
    Quit,
}

/// Launch options of a CLI process beyond folder / resume.
#[derive(Debug, Clone, Default)]
struct Launch {
    extra_dirs: Vec<std::path::PathBuf>,
    effort: Option<String>,
    /// Permission mode; `None` = the default one from the settings.
    mode: Option<String>,
    /// Fork the resumed session at this assistant message uuid (rewind).
    fork_at: Option<String>,
    /// Branch off a copy of the resumed session (`--fork-session`).
    fork: bool,
    rewind_points: Vec<crate::state::RewindPoint>,
    last_assistant_uuid: Option<String>,
}

/// What a picked folder is applied to (besides becoming the default).
#[derive(Debug, Clone, Copy)]
pub enum FolderTarget {
    /// Only the default folder for the next conversation.
    Default,
    /// Restart this conversation (nothing sent yet) in the new folder.
    Replace(SessionKey),
    /// Start a new conversation in the new folder.
    NewConversation,
}

/// A tiny typed channel pair.
pub struct Chan<T> {
    pub tx: Sender<T>,
    pub rx: Receiver<T>,
}

impl<T> Chan<T> {
    fn new() -> Self {
        let (tx, rx) = channel();
        Chan { tx, rx }
    }
}

/// The application.
pub struct DeckApp {
    pub state: AppState,
    pub handles: HashMap<SessionKey, SessionHandle>,
    pub settings: Settings,
    pub selected: Option<Selected>,
    pub history: Vec<HistoryEntry>,
    pub history_filter: String,
    /// Folder (full cwd) the history is restricted to; `None` = all.
    pub history_folder: Option<String>,
    pub history_busy: bool,
    /// History entry waiting for delete confirmation.
    pub confirm_delete: Option<HistoryEntry>,
    /// Transcript markdown caches, one per session.
    pub md: HashMap<SessionKey, CommonMarkCache>,
    /// Cache for history/subagent views.
    pub shared_md: CommonMarkCache,
    pub drafts: HashMap<SessionKey, input::Draft>,
    pub deny_reasons: HashMap<String, String>,
    /// Messages sent while a turn runs; held here and sent one per finished turn.
    pub queues: HashMap<SessionKey, Vec<(String, Vec<Attachment>)>>,
    /// User `statusLine` per folder (`None` = not configured) and its last output per session.
    status_cfg: HashMap<String, Option<crate::status_line::StatusLineCfg>>,
    pub status_runs: HashMap<SessionKey, statusline::StatusRun>,
    /// Turn (start time) each session last sent a desktop notification for.
    notified: HashMap<SessionKey, Option<std::time::Instant>>,
    /// `!` outputs waiting to be prepended to the next user message.
    pub pending_bash: HashMap<SessionKey, String>,
    /// Watchers of the session files, to pick up turns written from a terminal.
    /// The flag is true for a watcher that reports every line (background session).
    watchers: HashMap<SessionKey, (crate::terminal_sync::SessionWatcher, bool)>,
    /// Result of `claude stop` for a take-over.
    takeover_chan: Chan<(SessionKey, Result<(), String>)>,
    /// Background session the user is asked to confirm taking over.
    pub confirm_takeover: Option<SessionKey>,
    /// Open `/model`, `/effort` or `/resume` picker.
    pub picker: Option<pickers::Picker>,
    /// Resume the history entry as soon as it finishes loading (`/resume`).
    auto_resume: bool,
    /// Past prompts per cwd (`None` while loading).
    pub prompt_cache: HashMap<String, Option<Vec<String>>>,
    /// File index per cwd (`None` while loading).
    pub file_cache: HashMap<String, Option<Vec<String>>>,
    pub usage_busy: bool,
    pub usage_error: Option<String>,
    /// Transient error shown under the header.
    pub error: Option<String>,
    /// Last diff result (diff panel).
    pub diff: Option<DiffView>,
    pub diff_busy: bool,
    /// Path of the file selected in the diff panel.
    pub diff_selected: Option<String>,
    /// (active session, cwd) of the last diff request; a change triggers a refresh.
    diff_target: Option<(Option<SessionKey>, String)>,
    /// A refresh was requested while another one was running.
    diff_dirty: bool,
    /// Whether `settings.folder` is a git repo: (folder, answer). Computed on a
    /// thread whenever the folder changes.
    repo_cache: Option<(String, bool)>,
    repo_pending: Option<String>,
    /// Options read from the CLI's settings file that the deck itself honors.
    pub cli_opts: settings::CliOptions,
    /// Open Settings window tab (not persisted).
    pub settings_open: Option<settings::SettingsTab>,
    settings_ui: settings::SettingsUi,
    about_open: bool,
    ctx: egui::Context,
    events: Chan<SessionEvent>,
    notifier: Notifier,
    history_chan: Chan<Vec<HistoryEntry>>,
    load_chan: Chan<Result<HistoryView, String>>,
    usage_chan: Chan<Result<String, String>>,
    folder_chan: Chan<(String, FolderTarget)>,
    diff_chan: Chan<(String, DiffOutcome)>,
    repo_chan: Chan<(String, bool)>,
    worktree_chan: Chan<Result<WorktreeInfo, String>>,
    notice_chan: Chan<String>,
    prompts_chan: Chan<(String, Vec<String>)>,
    files_chan: Chan<(String, Vec<String>)>,
    shell_chan: Chan<(SessionKey, String, ShellOutput)>,
    status_chan: Chan<(SessionKey, Option<String>)>,
}

impl DeckApp {
    /// Builds the app, restoring persisted settings and installing the theme.
    pub fn new(cc: &eframe::CreationContext<'_>) -> DeckApp {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, "settings"))
            .unwrap_or_default();
        theme::set_palette(
            &cc.egui_ctx,
            theme::resolve_theme(&settings.theme, &settings.custom_themes),
        );
        theme::apply(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        let repaint_ctx = ctx.clone();
        let notifier: Notifier = Arc::new(move || repaint_ctx.request_repaint());
        let mut app = DeckApp {
            state: AppState::new(),
            handles: HashMap::new(),
            settings,
            selected: None,
            history: Vec::new(),
            history_filter: String::new(),
            history_folder: None,
            history_busy: false,
            confirm_delete: None,
            md: HashMap::new(),
            shared_md: CommonMarkCache::default(),
            drafts: HashMap::new(),
            deny_reasons: HashMap::new(),
            queues: HashMap::new(),
            pending_bash: HashMap::new(),
            watchers: HashMap::new(),
            takeover_chan: Chan::new(),
            confirm_takeover: None,
            notified: HashMap::new(),
            status_cfg: HashMap::new(),
            status_runs: HashMap::new(),
            picker: None,
            auto_resume: false,
            prompt_cache: HashMap::new(),
            file_cache: HashMap::new(),
            usage_busy: false,
            usage_error: None,
            error: None,
            diff: None,
            diff_busy: false,
            diff_selected: None,
            diff_target: None,
            diff_dirty: false,
            repo_cache: None,
            repo_pending: None,
            cli_opts: settings::CliOptions::default(),
            settings_open: None,
            settings_ui: settings::SettingsUi::default(),
            about_open: false,
            ctx,
            events: Chan::new(),
            notifier,
            history_chan: Chan::new(),
            load_chan: Chan::new(),
            usage_chan: Chan::new(),
            folder_chan: Chan::new(),
            diff_chan: Chan::new(),
            repo_chan: Chan::new(),
            worktree_chan: Chan::new(),
            notice_chan: Chan::new(),
            prompts_chan: Chan::new(),
            files_chan: Chan::new(),
            shell_chan: Chan::new(),
            status_chan: Chan::new(),
        };
        app.load_cli_settings();
        app.refresh_history();
        app
    }

    /// Key of the selected live-or-finished session.
    pub fn active_key(&self) -> Option<SessionKey> {
        match &self.selected {
            Some(Selected::Session(k)) => Some(*k),
            _ => None,
        }
    }

    /// True if the session has a running process.
    pub fn is_alive(&self, key: SessionKey) -> bool {
        self.handles.contains_key(&key)
            && self
                .state
                .session(key)
                .is_some_and(|s| !matches!(s.status, SessionStatus::Finished { .. }))
    }

    /// True if the session is alive and nothing has been sent to it yet, so
    /// it can be restarted in another folder without losing anything.
    pub fn is_fresh(&self, key: SessionKey) -> bool {
        self.is_alive(key)
            && self.state.session(key).is_some_and(|s| {
                !s.transcript
                    .iter()
                    .any(|i| matches!(i, Item::UserText { .. }))
            })
    }

    fn drain(&mut self) {
        while let Ok(ev) = self.events.rx.try_recv() {
            let exited = matches!(ev.kind, SessionEventKind::Exited { .. });
            let is_result = matches!(
                &ev.kind,
                SessionEventKind::Incoming(i) if matches!(**i, Incoming::Result(_))
            );
            let before = self.state.session(ev.session_key).map(|s| s.status.clone());
            self.state.apply(&ev);
            let flushed = is_result && self.flush_queue(ev.session_key);
            if exited {
                // Never lose a queued message: give it back to the input box.
                self.restore_queue(ev.session_key);
            }
            if is_result && self.settings.diff_open && self.active_key() == Some(ev.session_key) {
                self.refresh_diff();
            }
            let after = self.state.session(ev.session_key).map(|s| s.status.clone());
            if before != after
                && !flushed
                && matches!(
                    after,
                    Some(
                        SessionStatus::Pending(
                            PendingReason::Permission | PendingReason::AwaitingInput
                        ) | SessionStatus::Finished { .. }
                    )
                )
                && self.cli_opts.notifications
                && !self.ctx.input(|i| i.focused)
            {
                self.ctx
                    .send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                        egui::UserAttentionType::Informational,
                    ));
                if let Some(st) = &after {
                    self.toast(ev.session_key, st);
                }
            }
            if exited {
                self.handles.remove(&ev.session_key);
            }
            self.ensure_watcher(ev.session_key);
        }
        while let Ok((k, r)) = self.takeover_chan.rx.try_recv() {
            match r {
                Ok(()) => {
                    self.restart_with_current(k, "Took over the background session", false);
                }
                Err(e) => {
                    if let Some(s) = self.state.session_mut(k) {
                        s.transcript.push(Item::Note {
                            kind: crate::state::NoteKind::Error,
                            text: e,
                            at: chrono::Local::now(),
                        });
                    }
                }
            }
        }
        while let Ok((cwd, list)) = self.prompts_chan.rx.try_recv() {
            self.prompt_cache.insert(cwd, Some(list));
        }
        while let Ok((cwd, list)) = self.files_chan.rx.try_recv() {
            self.file_cache.insert(cwd, Some(list));
        }
        while let Ok((key, command, out)) = self.shell_chan.rx.try_recv() {
            self.add_shell_output(key, command, &out);
        }
        while let Ok(list) = self.history_chan.rx.try_recv() {
            self.history = list;
            self.history_busy = false;
        }
        while let Ok(r) = self.load_chan.rx.try_recv() {
            match r {
                Ok(v) => {
                    self.selected = Some(Selected::History(Box::new(v)));
                    if std::mem::take(&mut self.auto_resume) {
                        self.perform(Action::ResumeHistory);
                    }
                }
                Err(e) => self.error = Some(e),
            }
        }
        while let Ok(r) = self.usage_chan.rx.try_recv() {
            self.usage_busy = false;
            match r {
                Ok(t) => {
                    self.usage_error = None;
                    self.state.set_usage_text(t);
                }
                Err(e) => self.usage_error = Some(e),
            }
        }
        while let Ok((f, target)) = self.folder_chan.rx.try_recv() {
            self.settings.folder = f.clone();
            match target {
                FolderTarget::Default => {}
                FolderTarget::Replace(k) => {
                    if self.is_fresh(k) {
                        self.remove_session(k);
                    }
                    self.new_conversation();
                }
                FolderTarget::NewConversation => self.new_conversation(),
            }
        }
        while let Ok((cwd, outcome)) = self.diff_chan.rx.try_recv() {
            self.diff_busy = false;
            self.diff = Some(DiffView { cwd, outcome });
            if std::mem::take(&mut self.diff_dirty) && self.settings.diff_open {
                self.refresh_diff();
            }
        }
        while let Ok(r) = self.repo_chan.rx.try_recv() {
            if self.repo_pending.as_deref() == Some(r.0.as_str()) {
                self.repo_pending = None;
            }
            self.repo_cache = Some(r);
        }
        while let Ok(r) = self.worktree_chan.rx.try_recv() {
            match r {
                Ok(info) => {
                    let cwd = info.path.display().to_string();
                    self.spawn_session(cwd, None, Some(info));
                }
                Err(e) => self.error = Some(e),
            }
        }
        while let Ok(msg) = self.notice_chan.rx.try_recv() {
            self.error = Some(msg);
        }
    }

    /// Folder the diff panel looks at: the active session's, else the default.
    fn diff_cwd(&self) -> String {
        self.active_key()
            .and_then(|k| self.state.session(k))
            .map(|s| s.cwd.clone())
            .unwrap_or_else(|| self.settings.folder.clone())
    }

    /// Recomputes the diff on a worker thread (queued if one is running).
    fn refresh_diff(&mut self) {
        let cwd = self.diff_cwd();
        self.diff_target = Some((self.active_key(), cwd.clone()));
        if self.diff_busy {
            self.diff_dirty = true;
            return;
        }
        self.diff_busy = true;
        let tx = self.diff_chan.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let dir = std::path::Path::new(&cwd);
            let outcome = if !git::is_repo(dir) {
                DiffOutcome::NotRepo
            } else {
                match git::diff(dir) {
                    Ok(f) => DiffOutcome::Files(f),
                    Err(e) => DiffOutcome::Error(e),
                }
            };
            let _ = tx.send((cwd, outcome));
            ctx.request_repaint();
        });
    }

    /// Per-frame bookkeeping: refresh the diff when the session/folder it
    /// shows changed, and probe whether the default folder is a git repo.
    fn housekeeping(&mut self) {
        if self.settings.diff_open {
            let now = (self.active_key(), self.diff_cwd());
            if self.diff_target.as_ref() != Some(&now) {
                self.refresh_diff();
            }
        } else {
            self.diff_target = None;
        }
        let folder = &self.settings.folder;
        let known = self.repo_cache.as_ref().is_some_and(|(f, _)| f == folder);
        if !known && self.repo_pending.as_ref() != Some(folder) {
            self.repo_pending = Some(folder.clone());
            let f = folder.clone();
            let tx = self.repo_chan.tx.clone();
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                let ok = git::is_repo(std::path::Path::new(&f));
                let _ = tx.send((f, ok));
                ctx.request_repaint();
            });
        }
    }

    /// True if the default folder is known to be a git repo (cached).
    pub fn folder_is_repo(&self) -> bool {
        self.repo_cache
            .as_ref()
            .is_some_and(|(f, ok)| *ok && *f == self.settings.folder)
    }

    /// Starts a conversation in the default folder, in a fresh worktree when
    /// the option is on and the folder is a repo.
    fn new_conversation(&mut self) {
        let cwd = self.settings.folder.clone();
        if !(self.settings.use_worktree && self.folder_is_repo()) {
            self.spawn_session(cwd, None, None);
            return;
        }
        let tx = self.worktree_chan.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let r = git::repo_root(std::path::Path::new(&cwd))
                .ok_or_else(|| "The folder is not a git repository".to_owned())
                .and_then(|root| git::create_worktree_auto(&root));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    /// Removes the worktree if it has no changes, otherwise keeps it; reports
    /// the outcome through `notice_chan`. Retries because Windows may still
    /// hold the folder for a moment after the process was killed.
    fn cleanup_worktree(&self, info: WorktreeInfo) {
        let tx = self.notice_chan.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let keep = format!(
                "Worktree kept at {} (branch {})",
                info.path.display(),
                info.branch
            );
            let msg = if !git::worktree_is_pristine(&info) {
                keep
            } else {
                let mut last = String::new();
                let mut done = false;
                for attempt in 0..5 {
                    if attempt > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(600));
                    }
                    match git::remove_worktree(&info) {
                        Ok(()) => {
                            done = true;
                            break;
                        }
                        Err(e) => last = e,
                    }
                }
                if done {
                    "Worktree removed (no changes)".to_owned()
                } else {
                    format!("{keep}. No se pudo eliminar: {last}")
                }
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
    }

    fn refresh_history(&mut self) {
        if self.history_busy {
            return;
        }
        self.history_busy = true;
        let tx = self.history_chan.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let list = history::default_projects_dir()
                .map(|d| history::scan_history(&d, 100))
                .unwrap_or_default();
            let _ = tx.send(list);
            ctx.request_repaint();
        });
    }

    /// Starts loading the user's past prompts for `cwd` (once per cwd).
    pub fn request_prompts(&mut self, cwd: &str) {
        if self.prompt_cache.contains_key(cwd) {
            return;
        }
        self.prompt_cache.insert(cwd.to_owned(), None);
        let (tx, ctx, cwd) = (
            self.prompts_chan.tx.clone(),
            self.ctx.clone(),
            cwd.to_owned(),
        );
        std::thread::spawn(move || {
            let list = history::default_projects_dir()
                .map(|d| history::load_user_prompts(&d, &cwd, 30))
                .unwrap_or_default();
            let _ = tx.send((cwd, list));
            ctx.request_repaint();
        });
    }

    /// Starts indexing the files of `cwd` (once per cwd; reset when a session opens).
    pub fn request_files(&mut self, cwd: &str) {
        if self.file_cache.contains_key(cwd) {
            return;
        }
        self.file_cache.insert(cwd.to_owned(), None);
        let (tx, ctx, cwd) = (self.files_chan.tx.clone(), self.ctx.clone(), cwd.to_owned());
        let respect = self.cli_opts.respect_gitignore;
        std::thread::spawn(move || {
            let list =
                input_tools::build_file_index_with(std::path::Path::new(&cwd), 20_000, respect);
            let _ = tx.send((cwd, list));
            ctx.request_repaint();
        });
    }

    /// Starts watching the session file once the session id is known, and
    /// stops when the process is gone. A background session has no process of
    /// ours, so its watcher reports every line, whoever wrote it.
    fn ensure_watcher(&mut self, k: SessionKey) {
        let background = self
            .state
            .session(k)
            .is_some_and(|s| s.status == SessionStatus::Background);
        if !background && !self.is_alive(k) {
            self.watchers.remove(&k);
            return;
        }
        if self
            .watchers
            .get(&k)
            .is_some_and(|(_, all)| *all == background)
        {
            return;
        }
        let Some(id) = self.state.session(k).and_then(|s| s.session_id.clone()) else {
            return;
        };
        let Some(dir) = history::default_projects_dir() else {
            return;
        };
        let w = crate::terminal_sync::SessionWatcher::start(
            k,
            id,
            dir,
            self.events.tx.clone(),
            self.notifier.clone(),
            background,
        );
        self.watchers.insert(k, (w, background));
    }

    /// Sends a message now (with any pending `!` output in front of it).
    fn send_now(&mut self, k: SessionKey, text: String, attachments: Vec<Attachment>) {
        let prefix = self.pending_bash.remove(&k).unwrap_or_default();
        if let Some(h) = self.handles.get(&k) {
            let r = if !prefix.is_empty() {
                h.send_user_message_prefixed(&prefix, &text, &attachments)
            } else if attachments.is_empty() {
                h.send_user_message(&text)
            } else {
                h.send_user_message_blocks(&text, &attachments)
            };
            if let Err(e) = r {
                self.error = Some(e.to_string());
            }
        }
    }

    /// A turn ended: send the oldest queued message, if any. Returns true if one was sent.
    fn flush_queue(&mut self, k: SessionKey) -> bool {
        if !self.handles.contains_key(&k) {
            return false;
        }
        if self.queues.get(&k).is_some_and(|q| !q.is_empty()) {
            let k = self.resync_if_needed(k);
            if let Some(q) = self.queues.get_mut(&k)
                && !q.is_empty()
            {
                let (text, atts) = q.remove(0);
                self.send_now(k, text, atts);
                return true;
            }
        }
        false
    }

    /// If a terminal wrote turns this idle process has not seen, restarts it
    /// with `--resume` and returns the new key (the queue and pending `!`
    /// output move along); otherwise returns `k`.
    fn resync_if_needed(&mut self, k: SessionKey) -> SessionKey {
        let needed = self.handles.contains_key(&k)
            && self.state.session(k).is_some_and(|s| {
                crate::terminal_sync::needs_resync(
                    s.status == SessionStatus::Pending(PendingReason::AwaitingInput),
                    s.external_pending,
                    s.session_id.is_some(),
                )
            });
        if !needed {
            return k;
        }
        // remove_session drops these for the old key: carry them over.
        let queue = self.queues.remove(&k);
        let pending = self.pending_bash.remove(&k);
        let new_key = self.restart_with_current(
            k,
            "Conversation reloaded: it had new messages from the terminal",
            false,
        );
        let target = new_key.unwrap_or(k);
        if let Some(q) = queue {
            self.queues.insert(target, q);
        }
        if let Some(p) = pending {
            self.pending_bash.insert(target, p);
        }
        target
    }

    /// Desktop notification (on a thread) when a session finished or needs
    /// permission while the window is in the background; one per session and turn.
    fn toast(&mut self, k: SessionKey, status: &SessionStatus) {
        let Some(s) = self.state.session(k) else {
            return;
        };
        let turn = s.turn_started_at;
        if self.notified.get(&k) == Some(&turn) {
            return;
        }
        let title = if s.title.is_empty() {
            "Conversation"
        } else {
            s.title.as_str()
        };
        let what = if matches!(status, SessionStatus::Pending(PendingReason::Permission)) {
            "needs your permission"
        } else {
            "finished"
        };
        let body = format!("{title}: {what}");
        self.notified.insert(k, turn);
        std::thread::spawn(move || {
            let _ = notify_rust::Notification::new()
                .summary("Claude Code")
                .body(&body)
                .show();
        });
    }

    /// Moves queued messages back into the input box (joined by newlines).
    pub fn restore_queue(&mut self, k: SessionKey) {
        let Some(q) = self.queues.remove(&k).filter(|q| !q.is_empty()) else {
            return;
        };
        let d = self.drafts.entry(k).or_default();
        let mut parts: Vec<String> = Vec::new();
        if !d.text.trim().is_empty() {
            parts.push(d.text.clone());
        }
        for (t, atts) in q {
            parts.push(t);
            d.attachments.extend(atts);
        }
        d.text = parts.join("\n");
    }

    fn add_shell_output(&mut self, key: SessionKey, command: String, out: &ShellOutput) {
        let mut text = out.stdout.trim_end().to_owned();
        let err = out.stderr.trim_end();
        if !err.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(err);
        }
        if out.timed_out {
            text.push_str("\n(timed out after 120 s)");
        }
        let failed = out.timed_out || out.code != Some(0);
        self.pending_bash
            .entry(key)
            .or_default()
            .push_str(&input_tools::bash_input_block(
                &command,
                &out.stdout,
                &out.stderr,
            ));
        if let Some(s) = self.state.session_mut(key) {
            s.transcript.push(Item::Shell {
                command,
                output: text,
                failed,
            });
        }
    }

    /// Starts a new CLI process and registers it. Returns the new key.
    fn spawn_session(
        &mut self,
        cwd: String,
        resume: Option<(String, String, Vec<Item>)>,
        worktree: Option<WorktreeInfo>,
    ) -> Option<SessionKey> {
        self.spawn_session_with(cwd, resume, worktree, Launch::default())
    }

    /// [`Self::spawn_session`] with explicit launch options.
    fn spawn_session_with(
        &mut self,
        cwd: String,
        resume: Option<(String, String, Vec<Item>)>,
        worktree: Option<WorktreeInfo>,
        launch: Launch,
    ) -> Option<SessionKey> {
        let key = SessionKey::new();
        // Refresh the caches that depend on the folder when a session opens.
        self.prompt_cache.remove(&cwd);
        self.file_cache.remove(&cwd);
        self.forget_status_cfg(&cwd);
        let mode_name = launch.mode.as_deref().unwrap_or(&self.settings.mode);
        let mode = PermissionMode::parse(mode_name).unwrap_or(PermissionMode::Default);
        let mut cfg = SessionConfig::new(&cwd);
        cfg.permission_mode = mode;
        cfg.extra_dirs.clone_from(&launch.extra_dirs);
        cfg.effort.clone_from(&launch.effort);
        cfg.fork_at.clone_from(&launch.fork_at);
        cfg.fork = launch.fork;
        cfg.model = Some(self.settings.model.clone());
        let mut n = NewSession::new(key, cwd);
        n.model = Some(self.settings.model.clone());
        n.mode = Some(mode.as_str().to_owned());
        n.worktree = worktree;
        n.extra_dirs = launch.extra_dirs;
        n.effort = launch.effort;
        n.rewind_points = launch.rewind_points;
        n.last_assistant_uuid = launch.last_assistant_uuid;
        if let Some((id, title, items)) = resume {
            cfg.resume = Some(id.clone());
            n.resume_session_id = Some(id);
            n.title = Some(title);
            n.transcript = items;
        }
        self.state.add_session(n);
        match SessionHandle::spawn(key, &cfg, self.events.tx.clone(), self.notifier.clone()) {
            Ok(h) => {
                self.handles.insert(key, h);
                self.selected = Some(Selected::Session(key));
                self.error = None;
                Some(key)
            }
            Err(e) => {
                self.state.remove_session(key);
                self.error = Some(e.to_string());
                None
            }
        }
    }

    fn remove_session(&mut self, key: SessionKey) {
        if let Some(h) = self.handles.remove(&key) {
            h.kill();
        }
        self.state.remove_session(key);
        self.watchers.remove(&key);
        self.md.remove(&key);
        self.drafts.remove(&key);
        self.queues.remove(&key);
        self.pending_bash.remove(&key);
        self.drop_status_run(key);
        if self.active_key() == Some(key) {
            self.selected = None;
        }
    }

    /// Applies one action.
    pub fn perform(&mut self, action: Action) {
        match action {
            Action::NewConversation => self.new_conversation(),
            Action::Native(cmd) => {
                if let Some(k) = self.active_key() {
                    self.run_native(k, cmd);
                }
            }
            Action::OpenSettings(tab) => self.open_settings(tab),
            Action::OpenAbout => self.about_open = true,
            Action::Quit => self.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Action::Select(k) => self.selected = Some(Selected::Session(k)),
            Action::OpenHistory(entry) => {
                let tx = self.load_chan.tx.clone();
                let ctx = self.ctx.clone();
                std::thread::spawn(move || {
                    let r = history::load_session(&entry.path)
                        .map(|loaded| HistoryView {
                            entry: (*entry).clone(),
                            loaded,
                        })
                        .map_err(|e| format!("Could not read the conversation: {e}"));
                    let _ = tx.send(r);
                    ctx.request_repaint();
                });
            }
            Action::AskDeleteHistory(entry) => self.confirm_delete = Some(*entry),
            Action::DeleteHistory(entry) => {
                self.confirm_delete = None;
                match history::delete_session(&entry.path) {
                    Ok(()) => {
                        self.history.retain(|e| e.session_id != entry.session_id);
                        if matches!(&self.selected, Some(Selected::History(h))
                            if h.entry.session_id == entry.session_id)
                        {
                            self.selected = None;
                        }
                    }
                    Err(e) => {
                        self.error = Some(format!("Could not delete the conversation: {e}"));
                    }
                }
            }
            Action::ResumeSession(k) => {
                let Some(s) = self.state.session(k) else {
                    return;
                };
                let Some(id) = s.session_id.clone() else {
                    self.error = Some("This conversation has no ID yet.".into());
                    return;
                };
                let (cwd, title, items) = (s.cwd.clone(), s.title.clone(), s.transcript.clone());
                let worktree = s.worktree.clone();
                if self
                    .spawn_session(cwd, Some((id, title, items)), worktree)
                    .is_some()
                {
                    self.remove_session(k);
                    // remove_session cleared the selection if it pointed at `k`;
                    // spawn_session already selected the new one afterwards.
                }
            }
            Action::ResumeHistory => {
                let Some(Selected::History(h)) = &self.selected else {
                    return;
                };
                let cwd = h
                    .entry
                    .cwd
                    .clone()
                    .unwrap_or_else(|| self.settings.folder.clone());
                let r = (
                    h.entry.session_id.clone(),
                    h.loaded.title.clone(),
                    h.loaded.items.clone(),
                );
                self.spawn_session(cwd, Some(r), None);
            }
            Action::Close(k) => {
                if let Some(h) = self.handles.get(&k) {
                    h.kill();
                }
            }
            Action::Delete(k) => {
                let worktree = self.state.session(k).and_then(|s| s.worktree.clone());
                // remove_session kills the process if it is still alive.
                self.remove_session(k);
                if let Some(info) = worktree {
                    self.cleanup_worktree(info);
                }
            }
            Action::Send(k, text, attachments) => {
                // Native commands run in the app, even while a turn is running.
                if attachments.is_empty()
                    && let Some(cmd) = native::parse_native_command(&text)
                {
                    self.run_native(k, cmd);
                    return;
                }
                // While a turn runs the message waits here (so it can be taken
                // back with Esc) and goes out when the turn ends.
                let busy = self.state.session(k).is_some_and(|s| {
                    matches!(
                        s.status,
                        SessionStatus::Running | SessionStatus::Pending(PendingReason::Permission)
                    )
                });
                let queued = self.queues.get(&k).is_some_and(|q| !q.is_empty());
                if (busy || queued) && self.handles.contains_key(&k) {
                    self.queues.entry(k).or_default().push((text, attachments));
                } else {
                    // A terminal wrote turns this process has not seen: restart
                    // it with `--resume` first so the message has the context.
                    let target = self.resync_if_needed(k);
                    self.send_now(target, text, attachments);
                }
            }
            Action::PickerChosen(i) => self.picker_chosen(i),
            Action::PickerCancel => self.picker = None,
            Action::Shell(k, cmd) => {
                let cwd = self.state.session(k).map(|s| s.cwd.clone());
                if let Some(cwd) = cwd {
                    let (tx, ctx) = (self.shell_chan.tx.clone(), self.ctx.clone());
                    std::thread::spawn(move || {
                        let out = input_tools::run_shell(
                            std::path::Path::new(&cwd),
                            &cmd,
                            std::time::Duration::from_secs(120),
                        );
                        let _ = tx.send((k, cmd, out));
                        ctx.request_repaint();
                    });
                }
            }
            Action::SaveMemory { key, project, text } => {
                let cwd = self
                    .state
                    .session(key)
                    .map(|s| s.cwd.clone())
                    .unwrap_or_default();
                let (kind, msg) = match input_tools::memory_path(project, &cwd) {
                    Some(p) => match input_tools::append_memory(&p, &text) {
                        Ok(()) => (
                            crate::state::NoteKind::Info,
                            format!(
                                "Saved to {}",
                                if project {
                                    "./CLAUDE.md"
                                } else {
                                    "~/.claude/CLAUDE.md"
                                }
                            ),
                        ),
                        Err(e) => (
                            crate::state::NoteKind::Error,
                            format!("Could not save memory: {e}"),
                        ),
                    },
                    None => (
                        crate::state::NoteKind::Error,
                        "Could not find the home folder".to_owned(),
                    ),
                };
                if let Some(s) = self.state.session_mut(key) {
                    s.transcript.push(Item::Note {
                        kind,
                        text: msg,
                        at: chrono::Local::now(),
                    });
                }
            }
            Action::AskTakeOver(k) => self.confirm_takeover = Some(k),
            Action::TakeOver(k) => {
                self.confirm_takeover = None;
                let Some(id) = self.state.session(k).and_then(|s| s.session_id.clone()) else {
                    return;
                };
                let (tx, ctx) = (self.takeover_chan.tx.clone(), self.ctx.clone());
                std::thread::spawn(move || {
                    let _ = tx.send((k, session::stop_background_session(&id)));
                    ctx.request_repaint();
                });
            }
            Action::ForkBackground(k) => {
                self.restart_with_current(k, "Resumed a copy of the background session", true);
            }
            Action::Interrupt(k) => {
                if let Some(h) = self.handles.get(&k) {
                    let _ = h.interrupt();
                }
            }
            Action::Permission {
                key,
                request_id,
                decision,
                note,
            } => {
                if let Some(h) = self.handles.get(&key)
                    && let Err(e) = h.respond_permission(&request_id, decision).and_then(|()| {
                        match note.as_deref().map(str::trim) {
                            Some(n) if !n.is_empty() => h.send_user_message(n),
                            _ => Ok(()),
                        }
                    })
                {
                    self.error = Some(e.to_string());
                }
            }
            Action::ApprovePlan {
                key,
                request_id,
                updated_input,
                mode,
                note,
            } => {
                if let Some(h) = self.handles.get(&key) {
                    let decision = PermissionDecision::Allow {
                        updated_input,
                        updated_permissions: Vec::new(),
                    };
                    // Same order as the spike: allow first, then the mode change.
                    if let Err(e) = h
                        .respond_permission(&request_id, decision)
                        .and_then(|()| h.set_permission_mode(mode))
                        .and_then(|()| match note.as_deref().map(str::trim) {
                            Some(n) if !n.is_empty() => h.send_user_message(n),
                            _ => Ok(()),
                        })
                    {
                        self.error = Some(e.to_string());
                    }
                }
            }
            Action::SetModel(m) => {
                if let Some(k) = self.active_key()
                    && self.is_alive(k)
                    && let Some(h) = self.handles.get(&k)
                {
                    let _ = h.set_model(&m);
                }
            }
            Action::SetMode(m) => {
                if let Some(k) = self.active_key()
                    && self.is_alive(k)
                    && let Some(h) = self.handles.get(&k)
                    && let Some(mode) = PermissionMode::parse(&m)
                {
                    let _ = h.set_permission_mode(mode);
                }
            }
            Action::PickFolder(target) => {
                let tx = self.folder_chan.tx.clone();
                let ctx = self.ctx.clone();
                let start = self.settings.folder.clone();
                std::thread::spawn(move || {
                    if let Some(p) = rfd::FileDialog::new()
                        .set_title("Choose working folder")
                        .set_directory(start)
                        .pick_folder()
                    {
                        let _ = tx.send((p.display().to_string(), target));
                        ctx.request_repaint();
                    }
                });
            }
            Action::RefreshHistory => self.refresh_history(),
            Action::RefreshDiff => self.refresh_diff(),
            Action::ToggleDiff => {
                self.settings.diff_open = !self.settings.diff_open;
                if self.settings.diff_open {
                    self.refresh_diff();
                }
            }
            Action::RefreshUsage => {
                if self.usage_busy {
                    return;
                }
                self.usage_busy = true;
                let cwd = self
                    .active_key()
                    .and_then(|k| self.state.session(k))
                    .map(|s| s.cwd.clone())
                    .unwrap_or_else(|| self.settings.folder.clone());
                let tx = self.usage_chan.tx.clone();
                let ctx = self.ctx.clone();
                std::thread::spawn(move || {
                    let r =
                        run_usage_command(std::path::Path::new(&cwd)).map_err(|e| e.to_string());
                    let _ = tx.send(r);
                    ctx.request_repaint();
                });
            }
        }
    }

    /// Ctrl+N new conversation, Esc stops the active turn, Ctrl+F focuses the history filter.
    fn shortcuts(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        use egui::{Key, Modifiers};
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N)) {
            actions.push(Action::NewConversation);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Comma)) {
            actions.push(Action::OpenSettings(settings::SettingsTab::General));
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            ctx.memory_mut(|m| m.request_focus(sidebar::filter_id()));
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) {
            self.state.verbose_transcript = !self.state.verbose_transcript;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::T)) {
            self.state.hide_todos = !self.state.hide_todos;
        }
        if let Some(k) = self.active_key()
            && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::L))
            && let Some(s) = self.state.session_mut(k)
        {
            s.view_start = s.transcript.len();
        }
        // Settings, About and the menu own Esc while open (they close on it).
        let overlay =
            self.settings_open.is_some() || self.about_open || egui::Popup::is_any_open(ctx);
        // Esc with an empty box and queued messages takes them back (no interrupt).
        if let Some(k) = self.active_key()
            && !(overlay || input::popup_open(ctx))
            && self.queues.get(&k).is_some_and(|q| !q.is_empty())
            && self.drafts.get(&k).is_none_or(|d| d.text.trim().is_empty())
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            self.restore_queue(k);
        }
        if let Some(k) = self.active_key()
            && self.is_alive(k)
            && self
                .state
                .session(k)
                .is_some_and(|s| s.status == SessionStatus::Running)
            && !(overlay || input::popup_open(ctx))
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            actions.push(Action::Interrupt(k));
        }
        // Esc Esc (twice within 500 ms) with an empty box and no turn running: rewind.
        // Priority: popups, then the queue and the interrupt above, then this.
        if let Some(k) = self.active_key()
            && self.is_alive(k)
            && self.picker.is_none()
            && !(overlay || input::popup_open(ctx))
            && self.queues.get(&k).is_none_or(Vec::is_empty)
            && self
                .drafts
                .get(&k)
                .is_none_or(|d| d.text.trim().is_empty() && d.attachments.is_empty())
            && self.state.session(k).is_some_and(|s| {
                !matches!(s.status, SessionStatus::Running | SessionStatus::Starting)
                    && s.pending_permissions().next().is_none()
            })
            && ctx.input(|i| i.key_pressed(Key::Escape))
        {
            let now = ctx.input(|i| i.time);
            let id = egui::Id::NULL.with("last_escape");
            let last: Option<f64> = ctx.data(|d| d.get_temp(id));
            if last.is_some_and(|t| now - t < 0.5) {
                ctx.data_mut(|d| d.remove::<f64>(id));
                ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
                self.open_rewind_picker(k);
            } else {
                ctx.data_mut(|d| d.insert_temp(id, now));
            }
        }
    }

    fn kill_all(&mut self) {
        for h in self.handles.values() {
            h.kill();
        }
    }
}

impl Drop for DeckApp {
    fn drop(&mut self) {
        self.kill_all();
    }
}

impl eframe::App for DeckApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain();
        self.drain_status_lines();
        self.tick_status_line();
        self.housekeeping();
        let mut actions: Vec<Action> = Vec::new();
        self.shortcuts(ui.ctx(), &mut actions);
        let copy_pressed = ui.input(|i| {
            i.events.iter().any(|e| matches!(e, egui::Event::Copy))
                || (i.modifiers.command && i.key_pressed(egui::Key::C))
        });

        header::show(ui, self, &mut actions);
        usage::show_bottom(ui, self, &mut actions);
        sidebar::show(ui, self, &mut actions);
        diff::show(ui, self, &mut actions);
        chat::show(ui, self, &mut actions);
        sidebar::confirm_delete(ui.ctx(), self, &mut actions);
        sidebar::confirm_takeover(ui.ctx(), self, &mut actions);
        settings::show(ui.ctx(), self);
        menu::about_window(ui.ctx(), &mut self.about_open);

        // Ctrl+C with nothing to copy and an empty box: show the exit hint.
        let copied = ui.ctx().output(|o| {
            o.commands
                .iter()
                .any(|c| matches!(c, egui::OutputCommand::CopyText(t) if !t.is_empty()))
        });
        if copy_pressed
            && !copied
            && self
                .active_key()
                .is_none_or(|k| self.drafts.get(&k).is_none_or(|d| d.text.is_empty()))
        {
            let now = ui.input(|i| i.time);
            ui.data_mut(|d| d.insert_temp(input::ctrl_c_id(), now));
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(2100));
        }

        for a in actions {
            self.perform(a);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "settings", &self.settings);
    }

    fn on_exit(&mut self) {
        self.kill_all();
    }
}

/// Rasterizes the 8-point star into a window icon (no external assets needed).
pub fn window_icon() -> egui::IconData {
    const N: u32 = 64;
    egui::IconData {
        rgba: crate::star_icon::rasterize(N),
        width: N,
        height: N,
    }
}

/// Narrowest width the side panels leave for the conversation.
pub const MIN_CHAT_WIDTH: f32 = 400.0;

/// Runs `add` inside a column that uses the full available width minus a
/// small side margin (transcript and input share it).
pub fn reading_column<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    const SIDE_MARGIN: f32 = 16.0;
    let avail = ui.available_width();
    let pad = SIDE_MARGIN.min(avail / 4.0);
    let w = (avail - 2.0 * pad).max(0.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(pad);
        ui.vertical(|ui| {
            ui.set_width(w);
            // Labels in horizontal rows (tool rows, status lines) must wrap too:
            // the chat has no horizontal scroll.
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.spacing_mut().item_spacing.x = 8.0;
            add(ui)
        })
        .inner
    })
    .inner
}

/// Draws a filled status dot and returns its response.
pub fn dot(ui: &mut egui::Ui, color: egui::Color32, radius: f32) -> egui::Response {
    let (r, resp) =
        ui.allocate_exact_size(egui::vec2(radius * 2.0 + 4.0, 16.0), egui::Sense::hover());
    ui.painter().circle_filled(r.center(), radius, color);
    resp
}

// ---------------------------------------------------------------------------
// Shared formatting helpers
// ---------------------------------------------------------------------------

/// Truncates to `max` chars, appending an ellipsis.
pub fn trunc(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

/// Last path component (or the whole string).
pub fn short_dir(p: &str) -> String {
    let t = p.trim_end_matches(['\\', '/']);
    t.rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(t)
        .to_owned()
}

/// "850 ms", "12 s", "1 min 5 s".
pub fn fmt_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else {
        format!("{} min {} s", ms / 60_000, (ms % 60_000) / 1000)
    }
}

/// "950", "12,3 k", "1,2 M".
pub fn fmt_tokens(n: u64) -> String {
    if n < 10_000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.1} k", n as f64 / 1000.0).replace('.', ",")
    } else {
        format!("{:.2} M", n as f64 / 1e6).replace('.', ",")
    }
}

/// "$0,0564".
pub fn fmt_cost(c: f64) -> String {
    format!("${c:.4}").replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::{model_label, model_version};

    #[test]
    fn model_version_parses_ids() {
        let v = |id| model_version(id).map(|(f, v)| format!("{f} {v}"));
        assert_eq!(v("claude-opus-5-5").as_deref(), Some("opus 5.5"));
        assert_eq!(
            v("claude-sonnet-4-5-20250929").as_deref(),
            Some("sonnet 4.5")
        );
        assert_eq!(v("claude-opus-4-20250514").as_deref(), Some("opus 4"));
        assert_eq!(v("<synthetic>"), None);
    }

    #[test]
    fn model_label_prefers_seen_version() {
        assert_eq!(model_label("opus", []), "Opus 5.5");
        assert_eq!(model_label("fable", []), "Fable 5.2");
        assert_eq!(
            model_label("sonnet", ["claude-opus-5-5", "claude-sonnet-6-0"]),
            "Sonnet 6.0"
        );
        assert_eq!(model_label("other", []), "Other");
    }
}
