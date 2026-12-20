//! Runs the user's `statusLine` command and keeps its last output per session.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::DeckApp;
use crate::input_tools::run_shell_with_stdin;
use crate::session::SessionKey;
use crate::state::{Item, context_window};
use crate::status_line::{self, Span, StatusInput};

/// Minimum time between two runs of the command.
const THROTTLE: Duration = Duration::from_millis(300);
/// The command is killed after this long.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Last output of the status line command for one session.
#[derive(Default, Clone)]
pub struct StatusRun {
    busy: bool,
    last_start: Option<Instant>,
    /// Signature of the session state the last run was started for.
    sig: Option<u64>,
    pub spans: Vec<Span>,
    /// Padding (spaces) from the settings.
    pub padding: u32,
}

/// `C:\work\demo` -> `C--work-demo` (how the CLI names a project folder).
fn project_folder_name(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

impl DeckApp {
    /// Receives finished status line runs.
    pub(super) fn drain_status_lines(&mut self) {
        while let Ok((k, out)) = self.status_chan.rx.try_recv() {
            let run = self.status_runs.entry(k).or_default();
            run.busy = false;
            run.spans = out
                .map(|t| status_line::parse_ansi_line(&t))
                .unwrap_or_default();
        }
    }

    /// Starts the status line command for the active session when its state
    /// changed (at most one process per session, every 300 ms at most).
    pub(super) fn tick_status_line(&mut self) {
        let Some(k) = self.active_key() else {
            return;
        };
        if !self.is_alive(k) {
            return;
        }
        let Some(s) = self.state.session(k) else {
            return;
        };
        let cwd = s.cwd.clone();
        let cfg = self
            .status_cfg
            .entry(cwd.clone())
            .or_insert_with(|| {
                status_line::load_status_line(Path::new(&cwd), dirs::home_dir().as_deref())
            })
            .clone();
        let Some(cfg) = cfg else {
            return;
        };

        let mut h = DefaultHasher::new();
        s.transcript.len().hash(&mut h);
        format!("{:?}", s.status).hash(&mut h);
        s.model.hash(&mut h);
        s.usage.cost_usd.to_bits().hash(&mut h);
        s.last_context_tokens.hash(&mut h);
        let sig = h.finish();

        let run = self.status_runs.entry(k).or_default();
        run.padding = cfg.padding;
        if run.busy || run.sig == Some(sig) {
            return;
        }
        if let Some(t) = run.last_start
            && t.elapsed() < THROTTLE
        {
            self.ctx.request_repaint_after(THROTTLE - t.elapsed());
            return;
        }
        run.busy = true;
        run.sig = Some(sig);
        run.last_start = Some(Instant::now());

        let duration_ms: u64 = s
            .transcript
            .iter()
            .map(|i| match i {
                Item::TurnSummary(t) => t.duration_ms,
                _ => 0,
            })
            .sum();
        let window = context_window(s.model.as_deref());
        let transcript_path = s.session_id.as_deref().and_then(|id| {
            dirs::home_dir().map(|h| {
                h.join(".claude")
                    .join("projects")
                    .join(project_folder_name(&s.cwd))
                    .join(format!("{id}.jsonl"))
                    .display()
                    .to_string()
            })
        });
        let model_name = s.model.as_deref().map(|m| match super::model_version(m) {
            Some((family, version)) => {
                let mut c = family.chars();
                let head = c
                    .next()
                    .map(|f| f.to_uppercase().to_string())
                    .unwrap_or_default();
                format!("{head}{} {version}", c.as_str())
            }
            None => m.to_owned(),
        });
        let input = status_line::status_input_json(&StatusInput {
            session_id: s.session_id.as_deref(),
            transcript_path,
            cwd: &s.cwd,
            model_id: s.model.as_deref(),
            model_name: model_name.as_deref(),
            version: s.cli_version.as_deref(),
            cost_usd: s.usage.cost_usd,
            duration_ms,
            context_window: window,
            context_used_pct: s.last_context_tokens as f64 / window as f64 * 100.0,
        });
        let (tx, ctx) = (self.status_chan.tx.clone(), self.ctx.clone());
        let cwd = PathBuf::from(&s.cwd);
        std::thread::spawn(move || {
            let out = run_shell_with_stdin(&cwd, &cfg.command, Some(&input), TIMEOUT);
            let line = (!out.timed_out && !out.stdout.trim().is_empty())
                .then(|| out.stdout.lines().next().unwrap_or("").to_owned());
            let _ = tx.send((k, line));
            ctx.request_repaint();
        });
    }

    /// Forgets the cached settings of a folder (called when a session opens there).
    pub(super) fn forget_status_cfg(&mut self, cwd: &str) {
        self.status_cfg.remove(cwd);
    }

    pub(super) fn drop_status_run(&mut self, k: SessionKey) {
        self.status_runs.remove(&k);
    }
}
