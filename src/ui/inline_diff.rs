//! Pure diff logic for the chat (Edit / MultiEdit / Write tool calls).

use serde_json::Value;
use similar::{ChangeTag, TextDiff};

/// Max lines shown for a `Write` call before the "… +N lines" marker.
pub const WRITE_MAX_LINES: usize = 40;
/// Unchanged lines kept around each change.
const CONTEXT: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Add,
    Remove,
    Context,
    /// Non-code row: separator between hunks or the "… +N lines" marker.
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    /// 1-based line number (new side for added/context lines, old side for removed ones).
    pub number: Option<usize>,
    pub text: String,
}

/// Line diff of `old` -> `new`, with a little context and `Note` gaps between hunks.
pub fn edit_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let diff = TextDiff::from_lines(old, new);
    let mut out = Vec::new();
    for (gi, group) in diff.grouped_ops(CONTEXT).iter().enumerate() {
        if gi > 0 {
            out.push(DiffLine {
                kind: DiffKind::Note,
                number: None,
                text: "…".into(),
            });
        }
        for op in group {
            for change in diff.iter_changes(op) {
                let (kind, idx) = match change.tag() {
                    ChangeTag::Insert => (DiffKind::Add, change.new_index()),
                    ChangeTag::Delete => (DiffKind::Remove, change.old_index()),
                    ChangeTag::Equal => (DiffKind::Context, change.new_index()),
                };
                out.push(DiffLine {
                    kind,
                    number: idx.map(|i| i + 1),
                    text: change.value().trim_end_matches(['\n', '\r']).to_owned(),
                });
            }
        }
    }
    out
}

/// `(additions, removals)` of a diff.
pub fn counts(lines: &[DiffLine]) -> (usize, usize) {
    let n = |k| lines.iter().filter(|l| l.kind == k).count();
    (n(DiffKind::Add), n(DiffKind::Remove))
}

/// Diff of an `Edit` / `MultiEdit` / `Write` call, or `None` for other tools.
pub fn tool_diff(name: &str, input: &Value) -> Option<Vec<DiffLine>> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    match name {
        "Edit" => Some(edit_diff(&s(input, "old_string"), &s(input, "new_string"))),
        "MultiEdit" => {
            let edits = input.get("edits")?.as_array()?;
            let mut out = Vec::new();
            for (i, e) in edits.iter().enumerate() {
                if i > 0 {
                    out.push(DiffLine {
                        kind: DiffKind::Note,
                        number: None,
                        text: "…".into(),
                    });
                }
                out.extend(edit_diff(&s(e, "old_string"), &s(e, "new_string")));
            }
            Some(out)
        }
        "Write" => {
            let content = s(input, "content");
            let total = content.lines().count();
            let mut out: Vec<DiffLine> = content
                .lines()
                .take(WRITE_MAX_LINES)
                .enumerate()
                .map(|(i, l)| DiffLine {
                    kind: DiffKind::Add,
                    number: Some(i + 1),
                    text: l.to_owned(),
                })
                .collect();
            if total > WRITE_MAX_LINES {
                out.push(DiffLine {
                    kind: DiffKind::Note,
                    number: None,
                    text: format!("… +{} lines", total - WRITE_MAX_LINES),
                });
            }
            Some(out)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn edit_counts_additions_and_removals() {
        let d = edit_diff("a\nb\nc\n", "a\nB\nB2\nc\n");
        assert_eq!(counts(&d), (2, 1));
        assert!(d.iter().any(|l| l.kind == DiffKind::Context));
    }

    #[test]
    fn identical_edit_has_no_changes() {
        assert_eq!(counts(&edit_diff("x\n", "x\n")), (0, 0));
    }

    #[test]
    fn multiedit_sums_every_edit() {
        let input = json!({"edits": [
            {"old_string": "a\n", "new_string": "b\n"},
            {"old_string": "c\nd\n", "new_string": "c\n"},
        ]});
        let d = tool_diff("MultiEdit", &input).unwrap();
        assert_eq!(counts(&d), (1, 2));
    }

    #[test]
    fn write_is_capped() {
        let content = (0..50)
            .map(|i| format!("l{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let d = tool_diff("Write", &json!({"content": content})).unwrap();
        assert_eq!(d.len(), WRITE_MAX_LINES + 1);
        assert_eq!(d.last().unwrap().text, "… +10 lines");
        assert!(tool_diff("Bash", &json!({})).is_none());
    }
}
