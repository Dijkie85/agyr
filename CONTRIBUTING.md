# Contributing to agyr

Thank you for your interest in contributing to **agyr**!

## Development setup

Requirements:

- Rust toolchain (`1.88+`, edition 2024)
- `tmux` (for running the isolated tmux integration test)
- Antigravity CLI (`agy`) for manual interactive testing

Clone and run the full verification suite:

```bash
git clone https://github.com/Dijkie85/agyr.git
cd agyr
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Architecture overview

- `src/readers/` — Read-only local readers for Antigravity data (`conversation_summaries.db`, `projects/*.json`, `annotations/*.pbtxt`, `transcript.jsonl`, `agy models`, and Linux `/proc` / macOS `ps`+`lsof` process scanners).
- `src/state.rs` — Merges all local sources and tmux pane state into a `DashboardSnapshot` with mtime/size caching.
- `src/tmux_manager.rs` — Controls the dedicated `tmux -L agyr` server (resizable sidebar, background conversation panes, popups).
- `src/ui/` — Ratatui sidebar (`app.rs`), modals (`modals.rs`), GitHub Dark theme (`theme.rs`), and terminal bell/OSC 9 notifications (`notifications.rs`).
- `src/updater.rs` — GitHub Releases self-updater with SHA-256 verification and atomic install.
- `src/hooks.rs` — Optional Antigravity `hooks.json` integration.

## Guidelines

- **Read-only toward Antigravity**: never mutate Antigravity's SQLite DB, annotations, or transcripts. Any `agyr`-specific state (local views, unpins, UI state, caches) belongs in `~/.cache/agyr/`.
- **Cross-platform safety**: keep Linux and macOS compiling cleanly with zero warnings.
- **Tests**: add or update unit/UI tests in `tests/` for behavioral changes.
- **Formatting**: run `cargo fmt` before opening a pull request.
