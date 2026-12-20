//! Process management for one `claude` CLI session.
//!
//! [`SessionHandle::spawn`] launches the CLI in headless stream-json mode and
//! starts tokio tasks (stdout reader, stderr reader, stdin writer, waiter) on a
//! private runtime. Everything is reported as [`SessionEvent`]s through a
//! `std::sync::mpsc` channel that the UI thread drains; after every event the
//! `notify` callback is invoked (the UI passes `ctx.request_repaint`).
//!
//! All `SessionHandle` methods are synchronous and non-blocking, so they can be
//! called directly from the UI thread.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::runtime::Runtime;
use tokio::sync::{mpsc as tmpsc, oneshot};

use crate::protocol::{
    Attachment, AttachmentSummary, ControlRequestBody, Incoming, PermissionDecision,
    PermissionMode, control_request_line, hook_response_line, permission_response_line,
    user_message_blocks_line, user_message_line,
};

/// Callback id of the in-process `PreToolUse` read guard hook.
const READ_GUARD_ID: &str = "read_guard";

/// `hooks` field of the `initialize` request: registers the read guard.
fn hooks_config() -> serde_json::Value {
    json!({"PreToolUse":[{"matcher":"Read|PowerShell|Bash","hookCallbackIds":[READ_GUARD_ID]}]})
}

/// Answers a `hook_callback` right away (the CLI blocks until it gets a reply)
/// and emits `ReadBlocked` on deny. Runs on a blocking thread because the
/// guard reads files.
fn answer_hook(
    request_id: String,
    callback_id: String,
    input: serde_json::Value,
    default_cwd: PathBuf,
    guard_on: bool,
    stdin_tx: tmpsc::UnboundedSender<String>,
    em: Emitter,
) {
    let mut denied = None;
    if guard_on && callback_id == READ_GUARD_ID {
        let tool = input
            .get("tool_name")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let cwd = input
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .unwrap_or(default_cwd);
        let tool_input = input.get("tool_input").cloned().unwrap_or_default();
        if let Some(reason) =
            crate::read_guard::check(&tool, &tool_input, &cwd, crate::read_guard::MAX_LINES)
        {
            denied = Some((tool, reason));
        }
    }
    let _ = stdin_tx.send(hook_response_line(
        &request_id,
        denied.as_ref().map(|(_, r)| r.as_str()),
    ));
    if let Some((tool, reason)) = denied {
        em.emit(SessionEventKind::ReadBlocked { tool, reason });
    }
}

/// Callback invoked after every emitted event (e.g. `ctx.request_repaint`).
pub type Notifier = Arc<dyn Fn() + Send + Sync>;

/// Errors of the session layer. Messages are user-visible (Spanish).
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("Claude Code executable (`claude`) not found. Install it or add it to the PATH.")]
    ClaudeNotFound,
    #[error("Could not start Claude Code: {0}")]
    Spawn(String),
    #[error("The session is no longer active.")]
    Closed,
    #[error("Error running Claude Code: {0}")]
    Command(String),
}

/// Stable local identity of a session (independent of the CLI `session_id`,
/// which only arrives with the first `system/init`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionKey(pub u64);

impl SessionKey {
    /// Allocates a new process-unique key.
    pub fn new() -> SessionKey {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        SessionKey(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl Default for SessionKey {
    fn default() -> Self {
        SessionKey::new()
    }
}

/// An event produced by (or about) a session. Feed it to
/// [`crate::state::AppState::apply`].
#[derive(Debug, Clone)]
pub struct SessionEvent {
    pub session_key: SessionKey,
    pub kind: SessionEventKind,
}

/// What happened.
#[derive(Debug, Clone)]
pub enum SessionEventKind {
    /// The process was spawned.
    Spawned { pid: Option<u32> },
    /// The client sent a user message (emitted by `send_user_message`).
    UserSent {
        text: String,
        attachments: Vec<AttachmentSummary>,
    },
    /// The client answered a permission request.
    PermissionResolved { request_id: String, allowed: bool },
    /// The client asked to interrupt the current turn.
    InterruptRequested,
    /// The client sent the `initialize` control request (to get slash commands).
    InitializeRequested { request_id: String },
    /// The client asked for the context usage breakdown (`get_context_usage`).
    ContextRequested { request_id: String },
    /// The read guard denied a tool call (answered in-process, never shown as
    /// a permission request).
    ReadBlocked { tool: String, reason: String },
    /// A parsed stdout message from the CLI.
    Incoming(Box<Incoming>),
    /// A stdout line that is not valid JSON.
    ParseError { line: String, error: String },
    /// A line written by the CLI to stderr.
    Stderr(String),
    /// The process ended. `error` is `Some` when it ended abnormally (and was
    /// not killed by the client). `notice` is `Some` whenever the process
    /// ended on its own (exit code and last stderr lines, even for code 0), so
    /// the user can tell why a conversation closed.
    /// `background` is true when the CLI refused to resume a session that is
    /// running as a background session (see [`is_background_error`]); then
    /// `error` and `notice` are `None`.
    Exited {
        error: Option<String>,
        notice: Option<String>,
        background: bool,
    },
    /// New lines of the session's `.jsonl` written by another client (for
    /// example the interactive CLI in a terminal). See [`crate::terminal_sync`].
    External(Vec<serde_json::Value>),
}

/// Creates the event channel (sender goes to [`SessionHandle::spawn`], the
/// receiver stays with the UI).
pub fn event_channel() -> (Sender<SessionEvent>, Receiver<SessionEvent>) {
    channel()
}

/// How to launch a session.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// Working directory of the CLI process.
    pub cwd: PathBuf,
    /// `--permission-mode` (always passed explicitly).
    pub permission_mode: PermissionMode,
    /// Optional `--model` (alias or full id).
    pub model: Option<String>,
    /// Optional `--resume <session_id>`.
    pub resume: Option<String>,
    /// Override of the `claude` executable (defaults to [`resolve_claude`]).
    pub claude_path: Option<PathBuf>,
    /// Extra folders the CLI may access (`--add-dir`).
    pub extra_dirs: Vec<PathBuf>,
    /// Optional `--effort` level.
    pub effort: Option<String>,
    /// With `resume`: fork the session at this message uuid (`--fork-session
    /// --resume-session-at`), so the conversation continues from that point.
    pub fork_at: Option<String>,
    /// With `resume` and no `fork_at`: branch off a copy (`--fork-session`).
    pub fork: bool,
}

impl SessionConfig {
    /// Config with defaults: `default` permission mode, no model, no resume.
    pub fn new(cwd: impl Into<PathBuf>) -> SessionConfig {
        SessionConfig {
            cwd: cwd.into(),
            permission_mode: PermissionMode::Default,
            model: None,
            resume: None,
            claude_path: None,
            extra_dirs: Vec::new(),
            effort: None,
            fork_at: None,
            fork: false,
        }
    }

    /// The CLI arguments (without the executable).
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--permission-mode",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        a.push(self.permission_mode.as_str().to_owned());
        if let Some(m) = &self.model {
            a.push("--model".into());
            a.push(m.clone());
        }
        if let Some(r) = &self.resume {
            a.push("--resume".into());
            a.push(r.clone());
        }
        if self.resume.is_some()
            && let Some(u) = &self.fork_at
        {
            a.push("--fork-session".into());
            a.push("--resume-session-at".into());
            a.push(u.clone());
        } else if self.resume.is_some() && self.fork {
            a.push("--fork-session".into());
        }
        for d in &self.extra_dirs {
            a.push("--add-dir".into());
            a.push(d.display().to_string());
        }
        if let Some(e) = &self.effort {
            a.push("--effort".into());
            a.push(e.clone());
        }
        // Enables the task-list tools. `None` = no cache yet or CLI updated:
        // spawn without `--tools` so `system/init` teaches us the built-in set.
        if let Some(tools) = crate::tools::tools_arg() {
            a.push("--tools".into());
            a.push(tools);
        }
        a
    }
}

/// Text of the note added when the CLI process ends without being killed by
/// the client: the exit code plus the last stderr lines.
pub fn exit_notice(code: Option<i32>, stderr_tail: &[String]) -> String {
    let code = code.map_or_else(|| "unknown".to_owned(), |c| c.to_string());
    let mut msg = format!("Claude Code exited (code {code})");
    if !stderr_tail.is_empty() {
        msg.push_str(". Last stderr lines: ");
        msg.push_str(&stderr_tail.join(" | "));
    }
    msg
}

/// True if the CLI's stderr says the session to resume is running as a
/// background session (`claude --bg`), which cannot be resumed from here.
pub fn is_background_error(stderr: &[String]) -> bool {
    stderr
        .iter()
        .any(|l| l.contains("running in the background"))
}

/// Runs `claude stop <first 8 chars of the id>`, which ends a background
/// session but keeps its conversation. Blocks up to 30 s: call it from a
/// worker thread. On failure returns the CLI's stderr.
pub fn stop_background_session(session_id: &str) -> Result<(), String> {
    let exe = resolve_claude().map_err(|e| e.to_string())?;
    let short: String = session_id.chars().take(8).collect();
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("stop")
        .arg(&short)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut err = String::new();
                if let Some(mut s) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut s, &mut err);
                }
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("claude stop {short} failed: {}", err.trim()))
                };
            }
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                return Err(format!("claude stop {short} timed out after 30 s"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Locates the `claude` executable: PATH first (via `which`), then
/// `~/.local/bin/claude[.exe]`.
pub fn resolve_claude() -> Result<PathBuf, SessionError> {
    if let Ok(p) = which::which("claude") {
        return Ok(p);
    }
    if let Some(home) = dirs::home_dir() {
        let name = if cfg!(windows) {
            "claude.exe"
        } else {
            "claude"
        };
        let p = home.join(".local").join("bin").join(name);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(SessionError::ClaudeNotFound)
}

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("claude-deck-io")
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

#[derive(Clone)]
struct Emitter {
    key: SessionKey,
    tx: Sender<SessionEvent>,
    notify: Notifier,
}

impl Emitter {
    fn emit(&self, kind: SessionEventKind) {
        // A closed receiver just means the UI is gone.
        let _ = self.tx.send(SessionEvent {
            session_key: self.key,
            kind,
        });
        (self.notify)();
    }
}

/// Handle to a running CLI process. Dropping it closes stdin, which makes the
/// CLI exit cleanly after the current turn; use [`SessionHandle::kill`] to stop
/// it immediately.
pub struct SessionHandle {
    key: SessionKey,
    pid: Option<u32>,
    emitter: Emitter,
    stdin_tx: tmpsc::UnboundedSender<String>,
    kill_tx: Mutex<Option<oneshot::Sender<()>>>,
    killed: Arc<AtomicBool>,
    read_guard: Arc<AtomicBool>,
}

impl SessionHandle {
    /// Spawns the CLI. Emits `Spawned` and then the stream of events.
    ///
    /// `key` is the local identity the caller already registered in
    /// [`crate::state::AppState`]. `events` receives every [`SessionEvent`];
    /// `notify` is called after each one.
    pub fn spawn(
        key: SessionKey,
        config: &SessionConfig,
        events: Sender<SessionEvent>,
        notify: Notifier,
    ) -> Result<SessionHandle, SessionError> {
        let exe = match &config.claude_path {
            Some(p) => p.clone(),
            None => resolve_claude()?,
        };
        let emitter = Emitter {
            key,
            tx: events,
            notify,
        };

        let _guard = runtime().enter();
        let mut cmd = Command::new(&exe);
        let args = config.args();
        let learning_tools = !args.iter().any(|a| a == "--tools");
        cmd.args(args)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let mut child = cmd
            .spawn()
            .map_err(|e| SessionError::Spawn(format!("{e} ({})", exe.display())))?;
        let pid = child.id();
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        tracing::info!(?pid, cwd = %config.cwd.display(), "claude spawned");

        let killed = Arc::new(AtomicBool::new(false));
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        // stdin writer
        let (stdin_tx, mut stdin_rx) = tmpsc::unbounded_channel::<String>();
        runtime().spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = stdin_rx.recv().await {
                let mut buf = line.into_bytes();
                buf.push(b'\n');
                if stdin.write_all(&buf).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
            // Dropping stdin closes it: the CLI finishes the current turn and exits.
        });

        // stdout reader
        let em = emitter.clone();
        let read_guard = Arc::new(AtomicBool::new(true));
        let guard_r = read_guard.clone();
        let hook_tx = stdin_tx.clone();
        let default_cwd = config.cwd.clone();
        let reader = runtime().spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        match Incoming::parse_line(line) {
                            Ok(inc) => {
                                if let Incoming::Init(i) = &inc {
                                    crate::tools::on_init(
                                        learning_tools,
                                        i.claude_code_version.as_deref(),
                                        &i.tools,
                                    );
                                }
                                if let Incoming::ControlRequest(cr) = &inc
                                    && let ControlRequestBody::HookCallback {
                                        callback_id,
                                        input,
                                        ..
                                    } = &cr.body
                                {
                                    let (rid, cid, inp) =
                                        (cr.request_id.clone(), callback_id.clone(), input.clone());
                                    let (cwd, on) =
                                        (default_cwd.clone(), guard_r.load(Ordering::SeqCst));
                                    let (tx, em2) = (hook_tx.clone(), em.clone());
                                    tokio::task::spawn_blocking(move || {
                                        answer_hook(rid, cid, inp, cwd, on, tx, em2)
                                    });
                                    continue;
                                }
                                em.emit(SessionEventKind::Incoming(Box::new(inc)));
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "unparsable stdout line");
                                em.emit(SessionEventKind::ParseError {
                                    line: line.chars().take(300).collect(),
                                    error: e.to_string(),
                                });
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        tracing::warn!(error = %e, "stdout read error");
                        break;
                    }
                }
            }
        });

        // stderr reader
        let em = emitter.clone();
        let tail = stderr_tail.clone();
        let err_task = runtime().spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                tracing::warn!(target: "claude_stderr", "{line}");
                {
                    let mut t = tail.lock().unwrap();
                    t.push_back(line.clone());
                    if t.len() > 5 {
                        t.pop_front();
                    }
                }
                em.emit(SessionEventKind::Stderr(line));
            }
        });

        // waiter: owns the child
        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let em = emitter.clone();
        let killed_w = killed.clone();
        runtime().spawn(async move {
            let kill = async {
                if kill_rx.await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            let status = tokio::select! {
                s = child.wait() => s,
                _ = kill => {
                    let _ = child.kill().await;
                    child.wait().await
                }
            };
            let _ = reader.await;
            let _ = err_task.await;
            let (error, notice) = if killed_w.load(Ordering::SeqCst) {
                (None, None)
            } else {
                match status {
                    Ok(s) => {
                        let tail: Vec<String> =
                            stderr_tail.lock().unwrap().iter().cloned().collect();
                        if !s.success() && is_background_error(&tail) {
                            em.emit(SessionEventKind::Exited {
                                error: None,
                                notice: None,
                                background: true,
                            });
                            return;
                        }
                        let notice = exit_notice(s.code(), &tail);
                        let error = (!s.success()).then(|| {
                            let code = s
                                .code()
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "unknown".into());
                            let mut msg = format!("Claude Code exited with code {code}.");
                            if !tail.is_empty() {
                                msg.push(' ');
                                msg.push_str(&tail.join(" | "));
                            }
                            msg
                        });
                        (error, Some(notice))
                    }
                    Err(e) => (
                        Some(format!("Error waiting for the Claude Code process: {e}")),
                        None,
                    ),
                }
            };
            em.emit(SessionEventKind::Exited {
                error,
                notice,
                background: false,
            });
        });

        emitter.emit(SessionEventKind::Spawned { pid });
        let handle = SessionHandle {
            key,
            pid,
            emitter,
            stdin_tx,
            kill_tx: Mutex::new(Some(kill_tx)),
            killed,
            read_guard,
        };
        // Ask for the slash command list (autocomplete) and register the hooks.
        // Failure is harmless.
        if let Ok(request_id) =
            handle.send_control(json!({"subtype":"initialize","hooks":hooks_config()}))
        {
            handle
                .emitter
                .emit(SessionEventKind::InitializeRequested { request_id });
        }
        Ok(handle)
    }

    /// Local key of this session.
    pub fn key(&self) -> SessionKey {
        self.key
    }

    /// Turns the read guard (blocks reading whole big files) on or off.
    pub fn set_read_guard(&self, on: bool) {
        self.read_guard.store(on, Ordering::SeqCst);
    }

    /// Whether the read guard is on (default: on).
    pub fn read_guard_enabled(&self) -> bool {
        self.read_guard.load(Ordering::SeqCst)
    }

    /// OS process id, if known.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    fn send_line(&self, line: String) -> Result<(), SessionError> {
        self.stdin_tx.send(line).map_err(|_| SessionError::Closed)
    }

    /// Sends a user message (or a slash command such as `/usage`). Messages
    /// sent while a turn is running are queued by the CLI.
    pub fn send_user_message(&self, text: &str) -> Result<(), SessionError> {
        self.send_line(user_message_line(text))?;
        self.emitter.emit(SessionEventKind::UserSent {
            text: text.to_owned(),
            attachments: Vec::new(),
        });
        Ok(())
    }

    /// Like the two methods above, but `prefix` (e.g. `!` command output) is sent
    /// to the CLI in front of `text` without being shown in the transcript.
    pub fn send_user_message_prefixed(
        &self,
        prefix: &str,
        text: &str,
        attachments: &[Attachment],
    ) -> Result<(), SessionError> {
        let wire = format!("{prefix}{text}");
        let line = if attachments.is_empty() {
            user_message_line(&wire)
        } else {
            user_message_blocks_line(&wire, attachments)
        };
        self.send_line(line)?;
        self.emitter.emit(SessionEventKind::UserSent {
            text: text.to_owned(),
            attachments: attachments.iter().map(Attachment::summary).collect(),
        });
        Ok(())
    }

    /// Sends a user message whose content is an array of blocks (images,
    /// pasted texts, then the user's text).
    pub fn send_user_message_blocks(
        &self,
        text: &str,
        attachments: &[Attachment],
    ) -> Result<(), SessionError> {
        self.send_line(user_message_blocks_line(text, attachments))?;
        self.emitter.emit(SessionEventKind::UserSent {
            text: text.to_owned(),
            attachments: attachments.iter().map(Attachment::summary).collect(),
        });
        Ok(())
    }

    /// Answers a `can_use_tool` request identified by `request_id`.
    pub fn respond_permission(
        &self,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), SessionError> {
        self.send_line(permission_response_line(request_id, &decision))?;
        self.emitter.emit(SessionEventKind::PermissionResolved {
            request_id: request_id.to_owned(),
            allowed: matches!(decision, PermissionDecision::Allow { .. }),
        });
        Ok(())
    }

    /// Interrupts the running turn. The process stays alive; the CLI then
    /// emits a `result` with `error_during_execution`.
    pub fn interrupt(&self) -> Result<(), SessionError> {
        self.send_control(json!({"subtype":"interrupt"}))?;
        self.emitter.emit(SessionEventKind::InterruptRequested);
        Ok(())
    }

    /// Changes the model for following turns (alias or full id). The resolved
    /// id arrives in a `control_response`, which `AppState` applies.
    pub fn set_model(&self, model: &str) -> Result<(), SessionError> {
        self.send_control(json!({"subtype":"set_model","model":model}))
            .map(|_| ())
    }

    /// Asks the CLI for its context usage breakdown; the answer arrives as a
    /// `control_response` matching the id of the emitted `ContextRequested`.
    pub fn request_context_usage(&self) -> Result<(), SessionError> {
        let request_id = self.send_control(json!({"subtype":"get_context_usage"}))?;
        self.emitter
            .emit(SessionEventKind::ContextRequested { request_id });
        Ok(())
    }

    /// Changes the permission mode (takes effect immediately).
    pub fn set_permission_mode(&self, mode: PermissionMode) -> Result<(), SessionError> {
        self.send_control(json!({"subtype":"set_permission_mode","mode":mode.as_str()}))
            .map(|_| ())
    }

    /// Sends a control request and returns its request id.
    fn send_control(&self, request: serde_json::Value) -> Result<String, SessionError> {
        let id = uuid::Uuid::new_v4().to_string();
        self.send_line(control_request_line(&id, request))?;
        Ok(id)
    }

    /// Kills the process immediately. A later `Exited` event has `error: None`.
    pub fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        if let Some(tx) = self.kill_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
    }
}

/// Runs `claude -p "/usage"` one-shot in `cwd` and returns the report text.
///
/// Blocks the calling thread (up to 60 s), so call it from a worker thread.
pub fn run_usage_command(cwd: &Path) -> Result<String, SessionError> {
    let exe = resolve_claude()?;
    runtime().block_on(async {
        let mut cmd = Command::new(&exe);
        cmd.arg("-p")
            .arg("/usage")
            .current_dir(cwd)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
            .await
            .map_err(|_| SessionError::Command("timed out running /usage".into()))?
            .map_err(|e| SessionError::Spawn(e.to_string()))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(SessionError::Command(format!(
                "/usage exited with an error: {}",
                err.trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_the_background_session_error() {
        let err = "Error: That session is running in the background (abcd1234). Run `claude attach abcd1234` to open it.";
        assert!(is_background_error(&["x".into(), err.into()]));
        assert!(!is_background_error(&["Error: something else".into()]));
        assert!(!is_background_error(&[]));
    }

    #[test]
    fn fork_without_uuid_adds_only_fork_session() {
        let mut cfg = SessionConfig::new("C:\\work");
        cfg.resume = Some("abc".into());
        assert!(!cfg.args().contains(&"--fork-session".to_owned()));
        cfg.fork = true;
        let a = cfg.args();
        assert!(a.contains(&"--fork-session".to_owned()));
        assert!(!a.contains(&"--resume-session-at".to_owned()));
        cfg.fork_at = Some("u1".into());
        let a = cfg.args();
        assert_eq!(a.iter().filter(|x| *x == "--fork-session").count(), 1);
        assert!(a.contains(&"--resume-session-at".to_owned()));
        cfg.resume = None;
        assert!(!cfg.args().contains(&"--fork-session".to_owned()));
    }
}
