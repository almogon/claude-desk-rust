//! Live sync with other clients of the same session (the interactive CLI in a
//! terminal).
//!
//! The CLI appends every turn to `~/.claude/projects/<folder>/<session_id>.jsonl`
//! and tags each line with the `entrypoint` that wrote it: `sdk-cli` for the
//! headless mode this app uses, something else (`cli`) for the terminal. A
//! [`SessionWatcher`] polls that file, keeps only the lines written by another
//! client and sends them to the UI as [`SessionEventKind::External`]. The
//! deck's own lines are skipped: they already arrive through stdout.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::session::{Notifier, SessionEvent, SessionEventKind, SessionKey};

/// `entrypoint` written by the headless (`-p`) mode, i.e. by this app.
const OWN_ENTRYPOINT: &str = "sdk-cli";

/// How often the file is checked.
const POLL_EVERY: Duration = Duration::from_secs(1);

/// Path of `<session_id>.jsonl` under `projects_dir/*/`, if it exists.
pub fn find_session_file(projects_dir: &Path, session_id: &str) -> Option<PathBuf> {
    let name = format!("{session_id}.jsonl");
    std::fs::read_dir(projects_dir)
        .ok()?
        .flatten()
        .map(|e| e.path().join(&name))
        .find(|p| p.is_file())
}

/// True if the line was written by another client than this app: it has an
/// `entrypoint` and it is not `sdk-cli`.
pub fn is_external(line: &Value) -> bool {
    line.get("entrypoint")
        .and_then(Value::as_str)
        .is_some_and(|e| e != OWN_ENTRYPOINT)
}

/// Whether the process must be restarted with `--resume` before sending the
/// next message: only when it is idle, has a session id, and another client
/// wrote turns it has not seen.
pub fn needs_resync(idle: bool, external_pending: bool, has_session_id: bool) -> bool {
    idle && external_pending && has_session_id
}

/// Incremental reader of a growing `.jsonl`: each [`TailReader::poll`] returns
/// only the complete lines appended since the previous one, without lines whose
/// `uuid` was already returned.
#[derive(Debug)]
pub struct TailReader {
    path: PathBuf,
    /// Bytes of the file consumed so far (complete lines and `partial`).
    offset: u64,
    /// Bytes of a last line that has no newline yet.
    partial: Vec<u8>,
    seen: HashSet<String>,
    /// Size and mtime at the last read, to skip unchanged files cheaply.
    last: Option<(u64, SystemTime)>,
}

impl TailReader {
    /// Starts at the beginning of the file.
    pub fn from_start(path: impl Into<PathBuf>) -> TailReader {
        TailReader {
            path: path.into(),
            offset: 0,
            partial: Vec::new(),
            seen: HashSet::new(),
            last: None,
        }
    }

    /// Starts at the current end of the file: what is already there is known.
    pub fn from_end(path: impl Into<PathBuf>) -> TailReader {
        let mut r = TailReader::from_start(path);
        if let Ok(m) = std::fs::metadata(&r.path) {
            r.offset = m.len();
            r.last = m.modified().ok().map(|t| (m.len(), t));
        }
        r
    }

    /// Complete lines appended since the last call, parsed. Invalid JSON and
    /// uuids already seen are dropped.
    pub fn poll(&mut self) -> Vec<Value> {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return Vec::new();
        };
        let len = meta.len();
        let stamp = meta.modified().ok().map(|t| (len, t));
        if stamp.is_some() && stamp == self.last {
            return Vec::new();
        }
        self.last = stamp;
        if len < self.offset {
            // Truncated or replaced: start over.
            self.offset = 0;
            self.partial.clear();
        }
        if len > self.offset {
            let Ok(mut f) = File::open(&self.path) else {
                return Vec::new();
            };
            if f.seek(SeekFrom::Start(self.offset)).is_err() {
                return Vec::new();
            }
            let mut buf = Vec::new();
            if f.take(len - self.offset).read_to_end(&mut buf).is_err() {
                return Vec::new();
            }
            self.offset += buf.len() as u64;
            self.partial.extend_from_slice(&buf);
        }
        let Some(end) = self.partial.iter().rposition(|&b| b == b'\n') else {
            return Vec::new();
        };
        let complete: Vec<u8> = self.partial.drain(..=end).collect();
        let mut out = Vec::new();
        for raw in complete.split(|&b| b == b'\n') {
            let Ok(text) = std::str::from_utf8(raw) else {
                continue;
            };
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(text) else {
                continue;
            };
            if let Some(u) = v.get("uuid").and_then(Value::as_str)
                && !self.seen.insert(u.to_owned())
            {
                continue;
            }
            out.push(v);
        }
        out
    }
}

/// Background watcher of one session's file. Dropping it stops the thread.
pub struct SessionWatcher {
    stop: Arc<AtomicBool>,
}

impl SessionWatcher {
    /// Starts watching `session_id` under `projects_dir`. If the file exists
    /// now, only what is appended later is reported (the rest is already in
    /// the transcript); a file that appears later is read from the start.
    /// `all_lines` reports lines of every entrypoint (a background session has
    /// no process of ours), otherwise only those written by other clients.
    pub fn start(
        key: SessionKey,
        session_id: String,
        projects_dir: PathBuf,
        tx: Sender<SessionEvent>,
        notify: Notifier,
        all_lines: bool,
    ) -> SessionWatcher {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let spawned = std::thread::Builder::new()
            .name("claude-deck-sync".into())
            .spawn(move || {
                let mut reader: Option<TailReader> = None;
                let mut first = true;
                while !flag.load(Ordering::SeqCst) {
                    if reader.is_none()
                        && let Some(p) = find_session_file(&projects_dir, &session_id)
                    {
                        reader = Some(if first {
                            TailReader::from_end(p)
                        } else {
                            TailReader::from_start(p)
                        });
                    }
                    first = false;
                    if let Some(r) = &mut reader {
                        let lines: Vec<Value> = r
                            .poll()
                            .into_iter()
                            .filter(|l| all_lines || is_external(l))
                            .collect();
                        if !lines.is_empty() {
                            let ev = SessionEvent {
                                session_key: key,
                                kind: SessionEventKind::External(lines),
                            };
                            if tx.send(ev).is_err() {
                                break;
                            }
                            notify();
                        }
                    }
                    // Sleep in small steps so dropping the watcher is quick.
                    let mut waited = Duration::ZERO;
                    while waited < POLL_EVERY && !flag.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(100));
                        waited += Duration::from_millis(100);
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "could not start the session watcher");
        }
        SessionWatcher { stop }
    }
}

impl Drop for SessionWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;

    fn append(path: &Path, text: &str) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn reads_only_appended_lines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        append(&p, "{\"uuid\":\"a\"}\n");
        let mut r = TailReader::from_end(&p);
        assert!(r.poll().is_empty());
        append(&p, "{\"uuid\":\"b\"}\n{\"uuid\":\"c\"}\n");
        let got = r.poll();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0]["uuid"], "b");
        assert!(r.poll().is_empty());
        let mut all = TailReader::from_start(&p);
        assert_eq!(all.poll().len(), 3);
    }

    #[test]
    fn partial_last_line_waits_for_its_newline() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        append(&p, "{\"uuid\":\"a\"}\n{\"uuid\":\"b");
        let mut r = TailReader::from_start(&p);
        let got = r.poll();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["uuid"], "a");
        append(&p, "\"}\n");
        let got = r.poll();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["uuid"], "b");
    }

    #[test]
    fn duplicate_uuids_and_garbage_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        append(&p, "{\"uuid\":\"a\"}\nnot json\n{\"uuid\":\"a\"}\n");
        let mut r = TailReader::from_start(&p);
        assert_eq!(r.poll().len(), 1);
        append(&p, "{\"uuid\":\"a\"}\n{\"uuid\":\"b\"}\n{\"type\":\"x\"}\n");
        let got = r.poll();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0]["uuid"], "b");
    }

    #[test]
    fn truncated_file_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        append(&p, "{\"uuid\":\"a\"}\n{\"uuid\":\"b\"}\n");
        let mut r = TailReader::from_start(&p);
        assert_eq!(r.poll().len(), 2);
        std::fs::write(&p, "{\"uuid\":\"c\"}\n").unwrap();
        let got = r.poll();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["uuid"], "c");
    }

    #[test]
    fn missing_file_yields_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = TailReader::from_start(dir.path().join("nope.jsonl"));
        assert!(r.poll().is_empty());
    }

    #[test]
    fn entrypoint_filter() {
        assert!(is_external(&json!({"entrypoint": "cli"})));
        assert!(!is_external(&json!({"entrypoint": "sdk-cli"})));
        assert!(!is_external(&json!({"type": "user"})));
    }

    #[test]
    fn finds_file_under_any_project_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("proj-a")).unwrap();
        std::fs::create_dir(dir.path().join("proj-b")).unwrap();
        std::fs::write(dir.path().join("proj-b").join("abc.jsonl"), "").unwrap();
        let found = find_session_file(dir.path(), "abc").unwrap();
        assert!(found.ends_with("proj-b/abc.jsonl") || found.ends_with("proj-b\\abc.jsonl"));
        assert!(find_session_file(dir.path(), "zzz").is_none());
    }

    #[test]
    fn resync_decision() {
        assert!(needs_resync(true, true, true));
        assert!(!needs_resync(false, true, true), "busy sessions keep going");
        assert!(!needs_resync(true, false, true), "nothing external seen");
        assert!(!needs_resync(true, true, false), "no session id to resume");
    }
}
