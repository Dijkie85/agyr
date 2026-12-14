# agyr

[![CI](https://github.com/Dijkie85/agyr/actions/workflows/ci.yml/badge.svg)](https://github.com/Dijkie85/agyr/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Dijkie85/agyr)](https://github.com/Dijkie85/agyr/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

A fast, low-memory terminal dashboard written in Rust (`ratatui` + `crossterm` + `rusqlite`) over an isolated `tmux` server (`tmux -L agyr`) for running and switching between multiple **Antigravity CLI (`agy`)** conversations in parallel without stopping them.

> **Note:** `agyr` is an independent, unofficial community tool and is not affiliated with or endorsed by Google.

![agyr screenshot](assets/screenshot.png)

## Features

- **Switch instantly without stopping agents**: every open conversation stays alive in its own hidden background pane inside an isolated `tmux -L agyr` server (your personal `~/.tmux.conf` is never modified).
- **Local, read-only & ToS-compliant**: simply runs the official `agy` CLI inside `tmux` and reads local files (`conversation_summaries.db`, `projects/*.json`, `annotations/*.pbtxt`, `presence/*.lock`, `transcript.jsonl`) plus OS process info — no private APIs, no OAuth token reuse or scraping, and never mutates Antigravity conversation state, keeping it fully compliant with Antigravity's Terms and Conditions (optional official hooks via `agyr install-hooks` and daily GitHub Release checks are configurable and can be disabled).
- **Linux & macOS support**: uses `/proc` on Linux and `ps` + `lsof` on macOS for live process tracking, RAM metrics, and presence-lock detection.
- **Adaptive sidebar (20% default, resizable with `Alt+[` / `Alt+]`)**:
  - Toggle grouping between **Projects** and **Status** (`Needs attention`, `Running`, `Unread`, `Idle`).
  - Live spinner and subtle title shimmer for running conversations, with background polling that avoids flicker or scroll jumps.
  - Right-pinned badges (`▪` open, `ext` external, `★` pinned) and relative timestamps that stay visible even on long titles.
  - Instant title/project search (`/`) with a toggle (`Ctrl+f`) to debounced SQLite FTS5 full-text search across transcripts.
  - Adaptive read-only quick preview of the latest message, pending question, or group summary.
  - Fast new-conversation workflow: press `n` on a project or conversation to start a new session in that project immediately, or `N` to open the centered picker with live model discovery via `agy models` (cached locally, with optional `config.toml` override).
- **Attention alerts**: sidebar badges, bottom `tmux` status bar counters, and terminal bell / OSC 9 desktop notifications (Kitty, iTerm2, Ghostty, WezTerm).
- **Optional official hooks**: run `agyr install-hooks` for instant question/completion updates via `~/.gemini/config/hooks.json`.
- **Verified self-updates**: `agyr update` fetches the latest GitHub Release, verifies its SHA-256 checksum, and replaces the binary atomically without closing open sessions.

## Requirements

- **Linux** (`x86_64` / `aarch64`) or **macOS** (`arm64` / `x86_64`)
- [`tmux`](https://github.com/tmux/tmux) installed in `PATH`
- Antigravity CLI (`agy`) installed

## Installation

### Quick install (Linux & macOS)

Downloads the latest prebuilt binary from GitHub Releases, verifies its SHA-256 checksum, and installs to `~/.local/bin/agyr`:

```bash
curl -fsSL https://raw.githubusercontent.com/Dijkie85/agyr/main/install.sh | sh
```

You can customize the install directory or version:

```bash
curl -fsSL https://raw.githubusercontent.com/Dijkie85/agyr/main/install.sh | AGYR_INSTALL_DIR=/usr/local/bin AGYR_VERSION=v0.1.0 sh
```

### Build from source

Requires Rust `1.88+` (edition 2024):

```bash
cargo install --git https://github.com/Dijkie85/agyr
```

Or clone and build manually:

```bash
git clone https://github.com/Dijkie85/agyr.git
cd agyr
cargo build --release
mkdir -p ~/.local/bin
install -m 755 target/release/agyr ~/.local/bin/agyr
```

## Usage

```bash
agyr                  # Start or re-attach the isolated tmux workspace
agyr --no-update      # Skip update notice / auto-update check on startup
agyr update           # Download, verify, and install the latest GitHub Release
agyr reload           # Reload tmux config and sidebar without closing open sessions
agyr install-hooks    # (Optional) Enable instant updates via Antigravity hooks.json
agyr uninstall-hooks  # Remove optional agyr hooks
agyr hooks-status     # Show whether optional hooks are installed
```

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `Enter` | Open / bring conversation to the right pane and focus it |
| `↑` / `↓` or `j` / `k` | Navigate the conversation list |
| `Space` or `←` / `→` | Collapse or expand the selected group |
| `Alt+←` / `Alt+→` (or `Alt+h` / `Alt+l`, or hover mouse) | Switch focus between sidebar and `agy` pane |
| `Alt+b` | Hide / show the sidebar |
| `Alt+[` / `Alt+]` | Shrink / widen the sidebar (15%–45%) |
| `Ctrl+q` | Open quit dialog from any pane (detach keeping sessions running, or quit & close all) |
| `n` | Start a new conversation in the current project (or open picker if none) |
| `N` | Open the centered project, model, and mode picker |
| `?` | Open shortcuts & help modal |
| `g` | Toggle grouping: Project ↔ Status |
| `/` | Focus search (`Ctrl+f` toggles title / full-text FTS5 search) |
| `!` | Jump to the next conversation needing attention |
| `p` | Show / hide the quick preview panel |
| `f` | Show / hide the top Pinned section (keeps pinned items inside their projects) |
| `u` / `U` | Unpin one or all conversations locally in this sidebar |
| `x` / `X` | Close the selected background session (or all open sessions, with confirmation) |
| `s` | Show / hide subagent conversations |
| `r` | Refresh immediately |
| `q` | Open quit dialog from the sidebar |

## Configuration

Optional configuration lives at `~/.config/agyr/config.toml` (all keys are optional):

```toml
poll_interval_seconds = 1.5
sidebar_width_percent = 20
animations_enabled = true
animation_fps = 10
notifications_enabled = true
repos_dir = "~/repos"

# Check for newer GitHub Releases once per day (non-blocking notice on startup)
check_updates = true

# Automatically download, verify, and apply updates on startup (opt-in)
auto_update = false

# Optional: override the dynamic `agy models` list in the new-conversation picker
# (use model IDs reported by `agy models`)
# models = [
#   "your-model-id",
#   { label = "Fast model", value = "your-fast-model-id" },
# ]
```

View preferences (grouping mode, collapsed groups, preview visibility, sidebar width, last selected model/mode) are persisted automatically in `~/.cache/agyr/ui_state.json`.

### Environment variables

| Variable | Description |
| --- | --- |
| `AGYR_NO_UPDATE=1` | Disable startup update checks and auto-updates |
| `AGYR_REPOS_DIR` | Override the local repositories folder scanned by the picker (default: `~/repos`) |
| `AGYR_USER_CONFIG_DIR` | Override config directory (default: `$XDG_CONFIG_HOME/agyr` or `~/.config/agyr`) |
| `AGYR_CACHE_DIR` | Override cache directory (default: `~/.cache/agyr`) |
| `AGYR_CLI_DIR` | Override Antigravity CLI data directory (default: `~/.gemini/antigravity-cli`) |
| `AGYR_CONFIG_DIR` | Override Antigravity config directory (default: `~/.gemini/config`) |

## Contributing

Contributions are welcome! See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup and architecture notes.

## License

MIT — see [LICENSE](LICENSE).
