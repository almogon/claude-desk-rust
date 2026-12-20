//! Native slash commands handled inside the app (the CLI's local commands do
//! not work in `-p` mode). Pure helpers: parsing, texts, export and the
//! `/context` grid. Execution lives in `DeckApp::run_native`.

use chrono::{DateTime, Local};

use super::chat::tool_arg;
use crate::protocol::SlashCommand;
use crate::state::{ContextInfo, Item, SessionUsage};

/// A command the app runs itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeCmd {
    Model(Option<String>),
    /// `/clear` and `/new`.
    Clear,
    Resume,
    Context,
    Cost,
    Export(Option<String>),
    AddDir(Option<String>),
    Effort(Option<String>),
    Help,
}

/// Valid `--effort` levels, lowest first.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub fn is_effort(level: &str) -> bool {
    EFFORT_LEVELS.contains(&level)
}

/// Parses a message such as `/model opus`. `None` if it is not a native command
/// (it is then sent to the CLI as usual, e.g. `/compact` or `/init`).
pub fn parse_native_command(text: &str) -> Option<NativeCmd> {
    let rest = text.trim().strip_prefix('/')?;
    let (name, arg) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim()),
        None => (rest, ""),
    };
    let arg = (!arg.is_empty()).then(|| arg.to_owned());
    Some(match name.to_lowercase().as_str() {
        "model" => NativeCmd::Model(arg),
        "clear" | "new" => NativeCmd::Clear,
        "resume" => NativeCmd::Resume,
        "context" => NativeCmd::Context,
        "cost" => NativeCmd::Cost,
        "export" => NativeCmd::Export(arg),
        "add-dir" => NativeCmd::AddDir(arg),
        "effort" => NativeCmd::Effort(arg.map(|a| a.to_lowercase())),
        "help" => NativeCmd::Help,
        _ => return None,
    })
}

fn cmd(name: &str, hint: &str, description: &str) -> SlashCommand {
    SlashCommand {
        name: name.to_owned(),
        description: description.to_owned(),
        argument_hint: hint.to_owned(),
        aliases: Vec::new(),
        builtin: true,
    }
}

/// The native commands, for the slash popup.
pub fn native_slash_commands() -> Vec<SlashCommand> {
    vec![
        cmd("model", "[name]", "Pick or set the model"),
        cmd("clear", "", "Start a new conversation in this folder"),
        cmd("new", "", "Start a new conversation in this folder"),
        cmd("resume", "", "Resume a previous conversation"),
        cmd("context", "", "Show how full the context window is"),
        cmd("cost", "", "Show the cost and token usage"),
        cmd("export", "[file]", "Export the conversation as markdown"),
        cmd("add-dir", "<path>", "Give Claude access to another folder"),
        cmd("effort", "[level]", "Set the effort level"),
        cmd("help", "", "Show shortcuts and commands"),
    ]
}

/// Native commands first; a CLI command with the same name is dropped.
pub fn merge_commands(native: &[SlashCommand], remote: &[SlashCommand]) -> Vec<SlashCommand> {
    let mut out = native.to_vec();
    out.extend(
        remote
            .iter()
            .filter(|r| !native.iter().any(|n| n.name == r.name))
            .cloned(),
    );
    out
}

/// Text of `/help`.
pub fn help_text() -> String {
    [
        "Shortcuts",
        "  Enter  send · Shift+Enter  new line",
        "  Shift+Tab  cycle permission mode",
        "  Up / Down  prompt history · Ctrl+R  search prompts",
        "  Ctrl+O  verbose transcript · Ctrl+T  show / hide tasks",
        "  Ctrl+L  clear the view · Ctrl+N  new conversation",
        "  Esc  stop the turn (or take back queued messages)",
        "  @  reference a file · !  run a shell command · #  save a memory note",
        "",
        "Commands",
        "  /model [name]   /clear   /new   /resume   /context   /cost",
        "  /export [file]   /add-dir <path>   /effort [low|medium|high|xhigh|max]",
        "  /compact [instructions]   /init   /help",
    ]
    .join("\n")
}

fn fmt_k(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        format!("{:.2}M", n as f64 / 1e6)
    }
}

fn fmt_duration(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    }
}

/// Text of `/cost`, in the CLI's layout.
pub fn format_cost(u: &SessionUsage, duration_ms: u64) -> String {
    format!(
        "Total cost:      ${:.4}\nTotal duration:  {}\nTotal turns:     {}\nUsage:           {} input, {} output, {} cache read, {} cache write",
        u.cost_usd,
        fmt_duration(duration_ms),
        u.turns,
        fmt_k(u.tokens.input),
        fmt_k(u.tokens.output),
        fmt_k(u.tokens.cache_read),
        fmt_k(u.tokens.cache_creation),
    )
}

/// Markdown of a conversation: user messages as quotes, assistant text as is,
/// each tool call on one line.
pub fn export_markdown(items: &[Item]) -> String {
    let mut blocks: Vec<String> = vec!["# Conversation".to_owned()];
    let mut last_was_tool = false;
    for it in items {
        let mut is_tool = false;
        match it {
            Item::UserText { text, .. } if !text.trim().is_empty() => {
                let quoted = text
                    .lines()
                    .map(|l| format!("> {l}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                blocks.push(quoted);
            }
            Item::AssistantText { text, .. } if !text.trim().is_empty() => {
                blocks.push(text.trim().to_owned());
            }
            Item::ToolUse {
                name,
                input,
                result,
                ..
            } => {
                is_tool = true;
                let arg = tool_arg(name, input);
                let mut line = format!("- **{name}**");
                if !arg.is_empty() {
                    line.push_str(&format!(" `{}`", arg.replace('`', "'")));
                }
                if matches!(result, Some((_, true))) {
                    line.push_str(" (error)");
                }
                match blocks.last_mut() {
                    Some(prev) if last_was_tool => {
                        prev.push('\n');
                        prev.push_str(&line);
                    }
                    _ => blocks.push(line),
                }
            }
            Item::Shell { command, .. } => blocks.push(format!("`! {command}`")),
            _ => continue,
        }
        last_was_tool = is_tool;
    }
    blocks.join("\n\n") + "\n"
}

/// "just now", "5m ago", "3h ago", "2d ago", or the date.
pub fn rel_time(now: DateTime<Local>, then: DateTime<Local>) -> String {
    let secs = now.signed_duration_since(then).num_seconds();
    match secs {
        s if s < 60 => "just now".to_owned(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s if s < 7 * 86_400 => format!("{}d ago", s / 86_400),
        _ => then.format("%Y-%m-%d").to_string(),
    }
}

/// One cell of the `/context` grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridCell {
    pub glyph: &'static str,
    /// Index into [`grid_categories`].
    pub category: usize,
}

/// Categories that take room in the window: used, buffer and free (deferred
/// ones are not counted by the CLI either). Without a breakdown: used + free.
pub fn grid_categories(info: &ContextInfo) -> Vec<(String, u64, String)> {
    let mut v: Vec<(String, u64, String)> = info
        .categories
        .iter()
        .filter(|c| c.kind != "deferred")
        .map(|c| (c.name.clone(), c.tokens, c.kind.clone()))
        .collect();
    if v.is_empty() {
        v.push(("Used".into(), info.total, "used".into()));
        v.push((
            "Free space".into(),
            info.max.saturating_sub(info.total),
            "free".into(),
        ));
    }
    v
}

/// 10x10 grid (row-major): each cell is `max / 100` tokens.
pub fn context_grid(info: &ContextInfo) -> Vec<GridCell> {
    let cats = grid_categories(info);
    let sum: u64 = cats.iter().map(|c| c.1).sum::<u64>().max(1);
    let per_cell = sum as f64 / 100.0;
    // Cumulative end of each category in tokens.
    let mut ends = Vec::with_capacity(cats.len());
    let mut acc = 0.0;
    for c in &cats {
        acc += c.1 as f64;
        ends.push(acc);
    }
    (0..100)
        .map(|i| {
            let (a, b) = (i as f64 * per_cell, (i + 1) as f64 * per_cell);
            // Category with the largest overlap with [a, b).
            let mut best = (0usize, -1.0f64);
            let mut start = 0.0;
            for (ci, end) in ends.iter().enumerate() {
                let overlap = (b.min(*end) - a.max(start)).max(0.0);
                if overlap > best.1 {
                    best = (ci, overlap);
                }
                start = *end;
            }
            let glyph = match cats[best.0].2.as_str() {
                "free" => "⛶",
                "buffer" => "⛝",
                _ if best.1 >= per_cell * 0.5 => "⛁",
                _ => "⛀",
            };
            GridCell {
                glyph,
                category: best.0,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ContextCategory, TokenTotals};
    use chrono::Duration;
    use serde_json::json;

    #[test]
    fn parses_native_commands() {
        assert_eq!(parse_native_command("/model"), Some(NativeCmd::Model(None)));
        assert_eq!(
            parse_native_command("  /model  opus "),
            Some(NativeCmd::Model(Some("opus".into())))
        );
        assert_eq!(parse_native_command("/new"), Some(NativeCmd::Clear));
        assert_eq!(parse_native_command("/CLEAR"), Some(NativeCmd::Clear));
        assert_eq!(
            parse_native_command("/export out.md"),
            Some(NativeCmd::Export(Some("out.md".into())))
        );
        assert_eq!(
            parse_native_command("/add-dir ../other repo"),
            Some(NativeCmd::AddDir(Some("../other repo".into())))
        );
        assert_eq!(
            parse_native_command("/effort HIGH"),
            Some(NativeCmd::Effort(Some("high".into())))
        );
        // Sent to the CLI as is.
        assert_eq!(parse_native_command("/compact keep tests"), None);
        assert_eq!(parse_native_command("/init"), None);
        assert_eq!(parse_native_command("hello /model"), None);
        assert_eq!(parse_native_command("/usr/bin/env"), None);
    }

    #[test]
    fn effort_levels_are_validated() {
        assert!(is_effort("xhigh"));
        assert!(!is_effort("extreme"));
    }

    #[test]
    fn native_commands_win_in_the_popup() {
        let remote = vec![
            cmd("model", "", "cli model"),
            cmd("compact", "", "cli compact"),
        ];
        let merged = merge_commands(&native_slash_commands(), &remote);
        let model: Vec<_> = merged.iter().filter(|c| c.name == "model").collect();
        assert_eq!(model.len(), 1);
        assert_eq!(model[0].description, "Pick or set the model");
        assert!(merged.iter().any(|c| c.name == "compact"));
    }

    #[test]
    fn export_is_markdown() {
        let now = Local::now();
        let items = vec![
            Item::UserText {
                text: "fix it\nplease".into(),
                at: now,
                attachments: Vec::new(),
                external: false,
            },
            Item::ToolUse {
                id: "1".into(),
                name: "Bash".into(),
                input: json!({"command": "cargo test"}),
                result: Some(("ok".into(), false)),
            },
            Item::ToolUse {
                id: "2".into(),
                name: "Read".into(),
                input: json!({"file_path": "src/a.rs"}),
                result: Some(("x".into(), true)),
            },
            Item::AssistantText {
                text: "Done.".into(),
                finalized: true,
            },
        ];
        let md = export_markdown(&items);
        assert_eq!(
            md,
            "# Conversation\n\n> fix it\n> please\n\n- **Bash** `cargo test`\n- **Read** `src/a.rs` (error)\n\nDone.\n"
        );
    }

    #[test]
    fn relative_times() {
        let now = Local::now();
        assert_eq!(rel_time(now, now - Duration::seconds(5)), "just now");
        assert_eq!(rel_time(now, now - Duration::minutes(5)), "5m ago");
        assert_eq!(rel_time(now, now - Duration::hours(3)), "3h ago");
        assert_eq!(rel_time(now, now - Duration::days(2)), "2d ago");
    }

    #[test]
    fn cost_text() {
        let u = SessionUsage {
            tokens: TokenTotals {
                input: 1500,
                output: 400,
                cache_read: 2_000_000,
                cache_creation: 10,
            },
            cost_usd: 0.0564,
            turns: 3,
        };
        let t = format_cost(&u, 72_000);
        assert!(t.contains("$0.0564"));
        assert!(t.contains("1m 12s"));
        assert!(t.contains("1.5k input"));
        assert!(t.contains("2.00M cache read"));
    }

    #[test]
    fn grid_has_100_cells() {
        let info = ContextInfo {
            model: None,
            total: 30_000,
            max: 1_000_000,
            categories: vec![
                ContextCategory {
                    name: "Messages".into(),
                    tokens: 30_000,
                    kind: "used".into(),
                },
                ContextCategory {
                    name: "Deferred".into(),
                    tokens: 500,
                    kind: "deferred".into(),
                },
                ContextCategory {
                    name: "Buffer".into(),
                    tokens: 33_000,
                    kind: "buffer".into(),
                },
                ContextCategory {
                    name: "Free space".into(),
                    tokens: 937_000,
                    kind: "free".into(),
                },
            ],
            auto_threshold: None,
        };
        let g = context_grid(&info);
        assert_eq!(g.len(), 100);
        assert!(g[0].glyph == "⛁");
        assert_eq!(g.iter().filter(|c| c.glyph == "⛝").count(), 3);
        assert_eq!(g[99].glyph, "⛶");
        // No breakdown: used + free only.
        let simple = crate::state::simple_context(None, 100_000);
        let g = context_grid(&simple);
        assert_eq!(g.iter().filter(|c| c.glyph == "⛁").count(), 50);
    }
}
