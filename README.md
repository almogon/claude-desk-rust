# claude-deck

Personal desktop client for [Claude Code](https://claude.com/claude-code), written in Rust with egui/eframe. It wraps the installed `claude` CLI in headless `stream-json` mode, so it reuses your login, subscription, `CLAUDE.md` files, skills, agents and settings.

## Features

The goal is to look and behave like the Claude Code CLI in a native, fast desktop window.

- **Terminal look**: the Git Bash console font (Lucida Console, read from Windows; IBM Plex Mono as fallback), tool calls as `● Tool(arg)` with a `⎿` summary (click to expand), `>` user prompts, an animated `✻ Verb… (12s · ↓ tokens · esc to interrupt)` line, a bordered prompt box with the mode / context-left status line, and a welcome box. Session state is one colour across sidebar, header chip and chat.
- **Themes**: presets (Dark, Dark Soft, Light, Dark/Light daltonized) and an editor with a colour picker and hex field per token, applied live with a preview. Custom themes can be duplicated, renamed, deleted and reset; light themes switch code highlighting too.
- **Menu (`☰`)**: new conversation, open folder, resume, model, effort, context, cost, export, settings (Ctrl+,), theme, help, about and quit.
- **Settings** (like the CLI's `/config`): model, default permission mode, thinking, auto-compact, verbose, respect .gitignore, turn duration, notifications, language and output style, saved to `~/.claude/settings.json` (other keys and their order are kept; invalid JSON is never overwritten).
- **Conversation view**: streaming markdown with syntax highlighting, collapsible thinking, inline diffs for Edit/MultiEdit/Write, image thumbnails, a compaction separator, inline permission cards, `AskUserQuestion` forms and plan approval with a choice of the next mode. Ctrl+O toggles the detailed transcript.
- **Task list**: a collapsible strip above the input (Ctrl+T) shows Claude's task list. The CLI's task tools are off in headless mode, so claude-deck enables them through `--tools` (see `docs/protocol.md` section 14).
- **Prompt**: Shift+Tab cycles default → accept edits → plan; ↑/↓ prompt history and Ctrl+R search; `@` fuzzy file picker; `!` runs a shell command (Git Bash) and passes its output to the next message; `#` saves a line to project or user memory; messages sent while Claude works are queued visibly (Esc brings them back); Ctrl+L clears the view.
- **Native slash commands**: `/model`, `/clear` (`/new`), `/resume`, `/context`, `/cost`, `/export`, `/add-dir`, `/effort` and `/help`; other commands (`/compact`, `/init`, skills…) go to the CLI.
- **Rewind**: Esc Esc with an empty prompt picks an earlier message and forks the conversation from just before it.
- **Status line and notifications**: your `statusLine` command runs with the CLI's JSON input (ANSI colours supported); a Windows toast and a taskbar flash fire when a turn ends or needs permission while the window is unfocused.
- **Sidebar**: conversations grouped as *Running*, *Pending* and *Finished*, plus the Claude Code history from `~/.claude/projects` grouped by day, with search, folder filter, a toggle for test sessions and resume.
- **Diff panel**: the *Changes* button toggles a right-hand panel with the working-tree changes against `HEAD`, refreshed when a turn ends.
- **Worktree per conversation**: *Isolate in worktree* (when the folder is a git repo) starts each new conversation in its own `git worktree` under `.claude/worktrees/` on a `deck/...` branch.
- **Bottom tabs** (collapsible): *Subagents* (live subagents; click a row to see its transcript) and *Usage* (5-hour and 7-day plan limits, tokens/cost per session and per day, `/usage` on demand).
- **Attachments**: Ctrl+V pastes images and copied files, drag and drop attaches images or inserts `@path`, and long pasted text becomes a removable chip.
- **Windows integration**: the executable embeds the star icon, so pinned shortcuts and the Start menu show it.

Other shortcuts: Ctrl+N new conversation, Esc stop the active turn, Ctrl+F focus the history filter.

The UI is in English.

## Requirements

- Windows 11 (other platforms compile but are untested).
- Rust stable (MSVC toolchain) and Visual Studio C++ Build Tools.
- Claude Code CLI installed and logged in (`claude` on `PATH`, or `~/.local/bin/claude.exe`).

## Build and run

```powershell
cargo build --release
.\target\release\claude-deck.exe
```

Checks: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. The live CLI test is opt-in: `cargo test -- --ignored`.

## How it works

Each conversation is a long-lived `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --permission-prompt-tool stdio --permission-mode <mode>` process. Permission prompts arrive as `control_request`/`can_use_tool` and are answered from the UI; `interrupt`, `set_model` and `set_permission_mode` are sent as control requests. See [`docs/protocol.md`](docs/protocol.md) for the captured message formats.

## Limitations

- Parts of the stream-json protocol (control requests, `rate_limit_event`) are not officially documented and may change with CLI updates.
- Plan-limit percentages appear only after the CLI emits a `rate_limit_event`; use *Refresh /usage* otherwise.
- The day cost total lives in memory and undercounts the first turn of a resumed session.
- Rewind and `/context` rely on undocumented CLI features (`--resume-session-at`, the `get_context_usage` control request).

## License

MIT, see [`LICENSE`](LICENSE). The bundled IBM Plex fonts are under the SIL Open Font License ([`assets/fonts/LICENSE.txt`](assets/fonts/LICENSE.txt)).
