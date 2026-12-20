//! The user's `statusLine` (from the CLI's `settings.json`): lookup, the JSON
//! sent to the command and a parser for the ANSI colors of its output.

use std::path::Path;

use serde_json::{Value, json};

/// A configured `statusLine` of type `command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusLineCfg {
    pub command: String,
    /// Horizontal padding (spaces) requested by the settings.
    pub padding: u32,
}

/// Picks the `statusLine` with the CLI's precedence: local > project > user.
/// The first settings object that defines `statusLine` wins; if it is not a
/// valid `command` entry there is no status line.
pub fn resolve_status_line(
    user: Option<&Value>,
    project: Option<&Value>,
    local: Option<&Value>,
) -> Option<StatusLineCfg> {
    let sl = [local, project, user]
        .into_iter()
        .flatten()
        .find_map(|v| v.get("statusLine"))?;
    if sl.get("type").and_then(Value::as_str) != Some("command") {
        return None;
    }
    let command = sl.get("command")?.as_str()?.trim();
    if command.is_empty() {
        return None;
    }
    Some(StatusLineCfg {
        command: command.to_owned(),
        padding: sl.get("padding").and_then(Value::as_u64).unwrap_or(0) as u32,
    })
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Reads the three settings files and resolves the status line.
pub fn load_status_line(cwd: &Path, home: Option<&Path>) -> Option<StatusLineCfg> {
    let user = home.and_then(|h| read_json(&h.join(".claude").join("settings.json")));
    let project = read_json(&cwd.join(".claude").join("settings.json"));
    let local = read_json(&cwd.join(".claude").join("settings.local.json"));
    resolve_status_line(user.as_ref(), project.as_ref(), local.as_ref())
}

/// What we know about a session, to build the JSON for the command.
pub struct StatusInput<'a> {
    pub session_id: Option<&'a str>,
    pub transcript_path: Option<String>,
    pub cwd: &'a str,
    pub model_id: Option<&'a str>,
    pub model_name: Option<&'a str>,
    pub version: Option<&'a str>,
    pub cost_usd: f64,
    pub duration_ms: u64,
    pub context_window: u64,
    pub context_used_pct: f64,
}

/// JSON written to the command's stdin (same shape as the CLI's).
pub fn status_input_json(i: &StatusInput) -> String {
    json!({
        "session_id": i.session_id,
        "transcript_path": i.transcript_path,
        "cwd": i.cwd,
        "model": {"id": i.model_id, "display_name": i.model_name},
        "workspace": {"current_dir": i.cwd, "project_dir": i.cwd},
        "version": i.version,
        "output_style": {"name": "default"},
        "cost": {
            "total_cost_usd": i.cost_usd,
            "total_duration_ms": i.duration_ms,
            "total_lines_added": 0,
            "total_lines_removed": 0,
        },
        "context_window": {
            "context_window_size": i.context_window,
            "used_percentage": i.context_used_pct,
        },
    })
    .to_string()
}

/// A run of text with one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub color: Option<(u8, u8, u8)>,
    pub bold: bool,
}

const NORMAL: [(u8, u8, u8); 8] = [
    (0, 0, 0),
    (205, 49, 49),
    (13, 188, 121),
    (229, 229, 16),
    (36, 114, 200),
    (188, 63, 188),
    (17, 168, 205),
    (229, 229, 229),
];
const BRIGHT: [(u8, u8, u8); 8] = [
    (102, 102, 102),
    (241, 76, 76),
    (35, 209, 139),
    (245, 245, 67),
    (59, 142, 234),
    (214, 112, 214),
    (41, 184, 219),
    (255, 255, 255),
];

/// Color of an xterm 256-color index.
fn color_256(n: u32) -> (u8, u8, u8) {
    match n {
        0..=7 => NORMAL[n as usize],
        8..=15 => BRIGHT[(n - 8) as usize],
        16..=231 => {
            let n = n - 16;
            let lvl = |v: u32| if v == 0 { 0 } else { (55 + v * 40) as u8 };
            (lvl(n / 36), lvl((n / 6) % 6), lvl(n % 6))
        }
        _ => {
            let g = (8 + (n.min(255) - 232) * 10) as u8;
            (g, g, g)
        }
    }
}

/// First line of `text`, with SGR colors (30-37, 90-97, 38;5;n, 38;2;r;g;b),
/// bold (1 / 22) and reset (0 / 39) turned into spans. Other escape sequences
/// are dropped.
pub fn parse_ansi_line(text: &str) -> Vec<Span> {
    let line = text.lines().next().unwrap_or("");
    let mut spans: Vec<Span> = Vec::new();
    let mut color: Option<(u8, u8, u8)> = None;
    let mut bold = false;
    let mut buf = String::new();
    let flush = |buf: &mut String, spans: &mut Vec<Span>, color, bold| {
        if !buf.is_empty() {
            spans.push(Span {
                text: std::mem::take(buf),
                color,
                bold,
            });
        }
    };
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            buf.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                let mut params = String::new();
                let mut fin = '\0';
                for ch in chars.by_ref() {
                    if ch.is_ascii_digit() || ch == ';' || ch == ':' {
                        params.push(ch);
                    } else {
                        fin = ch;
                        break;
                    }
                }
                if fin != 'm' {
                    continue;
                }
                flush(&mut buf, &mut spans, color, bold);
                let nums: Vec<u32> = if params.is_empty() {
                    vec![0]
                } else {
                    params
                        .split([';', ':'])
                        .map(|p| p.parse().unwrap_or(0))
                        .collect()
                };
                let mut i = 0;
                while i < nums.len() {
                    match nums[i] {
                        0 => {
                            color = None;
                            bold = false;
                        }
                        1 => bold = true,
                        22 => bold = false,
                        39 => color = None,
                        n @ 30..=37 => color = Some(NORMAL[(n - 30) as usize]),
                        n @ 90..=97 => color = Some(BRIGHT[(n - 90) as usize]),
                        38 => match nums.get(i + 1) {
                            Some(5) => {
                                if let Some(n) = nums.get(i + 2) {
                                    color = Some(color_256(*n));
                                }
                                i += 2;
                            }
                            Some(2) => {
                                if let (Some(r), Some(g), Some(b)) =
                                    (nums.get(i + 2), nums.get(i + 3), nums.get(i + 4))
                                {
                                    color = Some((*r as u8, *g as u8, *b as u8));
                                }
                                i += 4;
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                    i += 1;
                }
            }
            Some(']') => {
                // OSC: skip to BEL or ST.
                chars.next();
                while let Some(ch) = chars.next() {
                    if ch == '\u{7}' || (ch == '\u{1b}' && chars.peek() == Some(&'\\')) {
                        if ch != '\u{7}' {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            _ => {
                chars.next();
            }
        }
    }
    flush(&mut buf, &mut spans, color, bold);
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_is_local_project_user() {
        let user = json!({"statusLine": {"type": "command", "command": "user.sh"}});
        let project =
            json!({"statusLine": {"type": "command", "command": "proj.sh", "padding": 2}});
        let local = json!({"statusLine": {"type": "command", "command": "local.sh"}});
        let get = |u, p, l| resolve_status_line(u, p, l).map(|c| c.command);
        assert_eq!(
            get(Some(&user), Some(&project), Some(&local)).as_deref(),
            Some("local.sh")
        );
        assert_eq!(
            get(Some(&user), Some(&project), None).as_deref(),
            Some("proj.sh")
        );
        assert_eq!(get(Some(&user), None, None).as_deref(), Some("user.sh"));
        assert_eq!(get(None, None, None), None);
        assert_eq!(
            resolve_status_line(None, Some(&project), None)
                .unwrap()
                .padding,
            2
        );
        // A defined but unusable entry disables the line.
        let bad = json!({"statusLine": {"type": "static"}});
        assert_eq!(get(Some(&user), None, Some(&bad)), None);
    }

    #[test]
    fn input_json_has_the_cli_fields() {
        let s = status_input_json(&StatusInput {
            session_id: Some("abc"),
            transcript_path: None,
            cwd: "C:\\work\\demo",
            model_id: Some("claude-opus-5-5"),
            model_name: Some("Opus 5.5"),
            version: Some("2.1.0"),
            cost_usd: 0.5,
            duration_ms: 1000,
            context_window: 200_000,
            context_used_pct: 12.5,
        });
        let v: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["session_id"], "abc");
        assert_eq!(v["model"]["display_name"], "Opus 5.5");
        assert_eq!(v["workspace"]["project_dir"], "C:\\work\\demo");
        assert_eq!(v["cost"]["total_cost_usd"], 0.5);
        assert_eq!(v["output_style"]["name"], "default");
    }

    #[test]
    fn ansi_basic_colors_and_reset() {
        let spans =
            parse_ansi_line("\u{1b}[31mred\u{1b}[0m plain \u{1b}[1;92mbold\u{1b}[0m\nsecond line");
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].text, "red");
        assert_eq!(spans[0].color, Some(NORMAL[1]));
        assert_eq!(spans[1].text, " plain ");
        assert_eq!(spans[1].color, None);
        assert!(!spans[1].bold);
        assert_eq!(spans[2].text, "bold");
        assert_eq!(spans[2].color, Some(BRIGHT[2]));
        assert!(spans[2].bold);
    }

    #[test]
    fn ansi_extended_colors() {
        let s = parse_ansi_line("\u{1b}[38;5;196mA\u{1b}[38;2;10;20;30mB\u{1b}[39mC");
        assert_eq!(s[0].color, Some((255, 0, 0)));
        assert_eq!(s[1].color, Some((10, 20, 30)));
        assert_eq!(s[2].color, None);
        assert_eq!(color_256(244), (128, 128, 128));
    }

    #[test]
    fn ansi_ignores_other_sequences() {
        let s = parse_ansi_line("a\u{1b}[2Kb\u{1b}]0;title\u{7}c");
        let text: String = s.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(text, "abc");
        assert!(parse_ansi_line("").is_empty());
    }
}
