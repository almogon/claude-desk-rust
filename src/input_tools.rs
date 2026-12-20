//! Pure helpers behind the prompt box: mode cycling, prompt history, `@file`
//! completion, the `!` shell mode and the `#` memory mode. No egui here.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

// -- permission mode (Shift+Tab) ------------------------------------------------

/// Next permission mode in the CLI order: default, accept edits, plan, bypass.
pub fn next_mode(current: &str) -> &'static str {
    match current {
        "default" => "acceptEdits",
        "acceptEdits" => "plan",
        "plan" => "bypassPermissions",
        _ => "default",
    }
}

// -- prompt history ---------------------------------------------------------------

/// Previously sent prompts (oldest first) with Up/Down navigation state.
#[derive(Debug, Default, Clone)]
pub struct PromptHistory {
    entries: Vec<String>,
    pos: Option<usize>,
    /// What was in the box before navigating.
    draft: String,
}

impl PromptHistory {
    /// Drops empty prompts, wrappers (`<...`) and consecutive duplicates.
    pub fn clean(entries: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in entries {
            let t = e.trim();
            if t.is_empty() || t.starts_with('<') {
                continue;
            }
            if out.last().is_some_and(|l| l == t) {
                continue;
            }
            out.push(t.to_owned());
        }
        out
    }

    /// Replaces the entries (ignored while navigating, so indexes stay valid).
    pub fn set_entries(&mut self, entries: Vec<String>) {
        if self.pos.is_none() {
            self.entries = Self::clean(entries);
        }
    }

    pub fn is_navigating(&self) -> bool {
        self.pos.is_some()
    }

    pub fn reset(&mut self) {
        self.pos = None;
        self.draft.clear();
    }

    /// Up: the previous prompt. `current` is remembered when navigation starts.
    pub fn older(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let idx = match self.pos {
            None => {
                self.draft = current.to_owned();
                self.entries.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.pos = Some(idx);
        Some(self.entries[idx].clone())
    }

    /// Down: the next prompt, or the saved draft after the newest one.
    pub fn newer(&mut self) -> Option<String> {
        let i = self.pos?;
        if i + 1 < self.entries.len() {
            self.pos = Some(i + 1);
            Some(self.entries[i + 1].clone())
        } else {
            self.pos = None;
            Some(std::mem::take(&mut self.draft))
        }
    }

    /// Case-insensitive substring search, newest first, without duplicates.
    pub fn search(&self, query: &str, max: usize) -> Vec<String> {
        let q = query.to_lowercase();
        let mut out: Vec<String> = Vec::new();
        for e in self.entries.iter().rev() {
            if e.to_lowercase().contains(&q) && !out.contains(e) {
                out.push(e.clone());
                if out.len() >= max {
                    break;
                }
            }
        }
        out
    }
}

// -- @file completion -------------------------------------------------------------

/// The `@token` being typed at `cursor` (a char index): `(start, query)`.
/// The `@` must start the text or follow whitespace; no whitespace in between.
pub fn mention_query(text: &str, cursor: usize) -> Option<(usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    let mut i = cursor;
    while i > 0 {
        let c = chars[i - 1];
        if c == '@' {
            let start = i - 1;
            if start == 0 || chars[start - 1].is_whitespace() {
                return Some((start, chars[i..cursor].iter().collect()));
            }
            return None;
        }
        if c.is_whitespace() {
            return None;
        }
        i -= 1;
    }
    None
}

/// Replaces the mention `start..cursor` with `@path ` (quoted if the path has
/// spaces). Returns the new text and the new cursor (char index).
pub fn apply_mention(text: &str, start: usize, cursor: usize, path: &str) -> (String, usize) {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    let start = start.min(cursor);
    let insert = if path.contains(char::is_whitespace) {
        format!("@\"{path}\" ")
    } else {
        format!("@{path} ")
    };
    let mut out: String = chars[..start].iter().collect();
    out.push_str(&insert);
    let new_cursor = out.chars().count();
    out.extend(chars[cursor..].iter());
    (out, new_cursor)
}

/// Fuzzy score of `path` for `query` (higher is better): a case-insensitive
/// subsequence match, with bonuses for the file name and prefixes.
pub fn fuzzy_score(query: &str, path: &str) -> Option<i32> {
    let q: Vec<char> = query.to_lowercase().chars().collect();
    let p = path.to_lowercase();
    let len_penalty = (p.chars().count() / 4) as i32;
    if q.is_empty() {
        return Some(-len_penalty);
    }
    let pc: Vec<char> = p.chars().collect();
    let mut qi = 0;
    let mut score = 0;
    let mut last: Option<usize> = None;
    for (i, c) in pc.iter().enumerate() {
        if qi < q.len() && *c == q[qi] {
            score += 10;
            if last == Some(i.wrapping_sub(1)) {
                score += 15;
            }
            last = Some(i);
            qi += 1;
        }
    }
    if qi < q.len() {
        return None;
    }
    let qs: String = q.iter().collect();
    let name = p.rsplit('/').next().unwrap_or(&p);
    if name.starts_with(&qs) {
        score += 100;
    } else if name.contains(&qs) {
        score += 60;
    } else if is_subsequence(&q, name) {
        score += 20;
    }
    if p.starts_with(&qs) {
        score += 30;
    }
    Some(score - len_penalty)
}

fn is_subsequence(q: &[char], s: &str) -> bool {
    let mut qi = 0;
    for c in s.chars() {
        if qi < q.len() && c == q[qi] {
            qi += 1;
        }
    }
    qi == q.len()
}

/// Best `max` paths for `query`, best first.
pub fn rank_files<'a>(index: &'a [String], query: &str, max: usize) -> Vec<&'a str> {
    let mut scored: Vec<(i32, &str)> = index
        .iter()
        .filter_map(|p| fuzzy_score(query, p).map(|s| (s, p.as_str())))
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.len().cmp(&b.1.len()))
            .then(a.1.cmp(b.1))
    });
    scored.into_iter().take(max).map(|(_, p)| p).collect()
}

/// Files under `cwd` (relative, `/`-separated), honoring `.gitignore` and
/// skipping hidden entries, up to `limit` entries.
pub fn build_file_index(cwd: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(cwd).require_git(false).build();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(cwd) else {
            continue;
        };
        out.push(rel.to_string_lossy().replace('\\', "/"));
        if out.len() >= limit {
            break;
        }
    }
    out
}

// -- ! shell mode -------------------------------------------------------------------

/// Max characters kept of each output stream.
const SHELL_MAX_CHARS: usize = 30_000;
/// Max bytes read from each stream.
const SHELL_MAX_BYTES: u64 = 1_000_000;

/// Result of a `!` command.
#[derive(Debug, Clone, Default)]
pub struct ShellOutput {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
    pub timed_out: bool,
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push_str("\n… (output truncated)");
        t
    }
}

/// Shell invocations to try, in order: `bash -c` if available, else `cmd /C` on Windows.
fn shell_commands(cmd: &str) -> Vec<Command> {
    let mut v = Vec::new();
    if cfg!(windows) {
        if which::which("bash").is_ok() {
            let mut c = Command::new("bash");
            c.arg("-c").arg(cmd);
            v.push(c);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let mut c = Command::new("cmd");
            c.arg("/C").raw_arg(cmd);
            v.push(c);
        }
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(cmd);
        v.push(c);
    }
    v
}

fn read_capped(mut r: impl Read) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = (&mut r).take(SHELL_MAX_BYTES).read_to_end(&mut buf);
    // Keep draining so the child never blocks on a full pipe.
    let _ = io::copy(&mut r, &mut io::sink());
    buf
}

/// Runs `cmd` in `cwd` with a timeout. Never panics; spawn errors go to `stderr`.
pub fn run_shell(cwd: &Path, cmd: &str, timeout: Duration) -> ShellOutput {
    let mut last_err = String::from("no shell available");
    for mut c in shell_commands(cmd) {
        c.current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        let (tx_o, rx_o) = channel();
        let (tx_e, rx_e) = channel();
        if let Some(o) = child.stdout.take() {
            std::thread::spawn(move || {
                let _ = tx_o.send(read_capped(o));
            });
        }
        if let Some(e) = child.stderr.take() {
            std::thread::spawn(move || {
                let _ = tx_e.send(read_capped(e));
            });
        }
        let start = Instant::now();
        let mut timed_out = false;
        let code = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.code(),
                Ok(None) => {
                    if start.elapsed() > timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        timed_out = true;
                        break None;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break None,
            }
        };
        let grab = |rx: std::sync::mpsc::Receiver<Vec<u8>>| {
            rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default()
        };
        let out = grab(rx_o);
        let err = grab(rx_e);
        return ShellOutput {
            stdout: clip(&String::from_utf8_lossy(&out), SHELL_MAX_CHARS),
            stderr: clip(&String::from_utf8_lossy(&err), SHELL_MAX_CHARS),
            code,
            timed_out,
        };
    }
    ShellOutput {
        stderr: last_err,
        ..ShellOutput::default()
    }
}

/// Block prepended to the next user message, the way the CLI does it.
pub fn bash_input_block(cmd: &str, stdout: &str, stderr: &str) -> String {
    format!(
        "<bash-input>{cmd}</bash-input>\n<bash-stdout>{stdout}</bash-stdout><bash-stderr>{stderr}</bash-stderr>\n\n"
    )
}

// -- # memory mode --------------------------------------------------------------------

/// `CLAUDE.md` path for the project (`cwd`) or the user (`~/.claude`).
pub fn memory_path(project: bool, cwd: &str) -> Option<PathBuf> {
    if project {
        Some(Path::new(cwd).join("CLAUDE.md"))
    } else {
        dirs::home_dir().map(|h| h.join(".claude").join("CLAUDE.md"))
    }
}

/// Appends `- <text>` to the file, creating it (and its folder) if needed.
pub fn append_memory(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut content = std::fs::read_to_string(path).unwrap_or_default();
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(&format!("- {}\n", text.trim()));
    std::fs::write(path, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn mode_cycle_follows_cli_order() {
        assert_eq!(next_mode("default"), "acceptEdits");
        assert_eq!(next_mode("acceptEdits"), "plan");
        assert_eq!(next_mode("plan"), "bypassPermissions");
        assert_eq!(next_mode("bypassPermissions"), "default");
        assert_eq!(next_mode("whatever"), "default");
    }

    #[test]
    fn history_navigates_and_restores_draft() {
        let mut h = PromptHistory::default();
        h.set_entries(v(&["one", "one", "<cmd>", "two", ""]));
        assert_eq!(h.older("draft").as_deref(), Some("two"));
        assert_eq!(h.older("x").as_deref(), Some("one"));
        assert_eq!(h.older("x").as_deref(), Some("one"));
        assert_eq!(h.newer().as_deref(), Some("two"));
        assert_eq!(h.newer().as_deref(), Some("draft"));
        assert!(!h.is_navigating());
        assert_eq!(h.newer(), None);
    }

    #[test]
    fn history_search_is_case_insensitive_newest_first() {
        let mut h = PromptHistory::default();
        h.set_entries(v(&["Fix bug", "write docs", "fix typo"]));
        assert_eq!(h.search("FIX", 8), v(&["fix typo", "Fix bug"]));
        assert!(h.search("zzz", 8).is_empty());
    }

    #[test]
    fn mention_detection_and_insert() {
        assert_eq!(mention_query("see @src/ma", 11), Some((4, "src/ma".into())));
        assert_eq!(mention_query("a@b", 3), None);
        assert_eq!(mention_query("@x y", 4), None);
        let (t, c) = apply_mention("see @sr tail", 4, 7, "src/main.rs");
        assert_eq!(t, "see @src/main.rs  tail");
        assert_eq!(c, 17);
    }

    #[test]
    fn fuzzy_prefers_file_name_matches() {
        let idx = v(&[
            "src/ui/chat.rs",
            "docs/chat-notes/readme.md",
            "src/state.rs",
        ]);
        let r = rank_files(&idx, "chat", 8);
        assert_eq!(r[0], "src/ui/chat.rs");
        assert!(fuzzy_score("stt", "src/state.rs").is_some());
        assert!(fuzzy_score("xyz", "src/state.rs").is_none());
        assert_eq!(rank_files(&idx, "", 2).len(), 2);
    }

    #[test]
    fn bash_block_format() {
        assert_eq!(
            bash_input_block("ls", "a\n", ""),
            "<bash-input>ls</bash-input>\n<bash-stdout>a\n</bash-stdout><bash-stderr></bash-stderr>\n\n"
        );
    }

    #[test]
    fn shell_runs_echo() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_shell(dir.path(), "echo hi", Duration::from_secs(20));
        assert!(out.stdout.contains("hi"), "{out:?}");
        assert!(!out.timed_out);
    }

    #[test]
    fn memory_is_appended_and_created() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub").join("CLAUDE.md");
        append_memory(&p, "first").unwrap();
        append_memory(&p, " second ").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "- first\n- second\n");
        std::fs::write(&p, "no newline").unwrap();
        append_memory(&p, "x").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "no newline\n- x\n");
    }
}
