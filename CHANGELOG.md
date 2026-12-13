# Changelog

All notable changes to `agyr` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-12

### Added

- Initial open-source release of `agyr` in Rust (`ratatui` + `crossterm` + `rusqlite`).
- Isolated two-pane `tmux -L agyr` workspace keeping open Antigravity CLI (`agy`) conversations alive in background panes when switching.
- Resizable left sidebar (20% default, `Alt+[` / `Alt+]`, `Alt+b` to toggle, `Alt+←/→` or mouse focus-follows-mouse).
- Project and Status grouping (`Needs attention`, `Running`, `Unread`, `Idle`) with live spinner and title shimmer animation.
- Instant title/project search and debounced SQLite FTS5 full-text search (`/` and `Ctrl+f`).
- Adaptive read-only preview panel for latest messages, pending questions, and group summaries.
- Direct new conversation launch on `n` for the highlighted project, plus centered picker (`N`) with live `agy models` discovery (cached locally with optional `config.toml` override).
- Cross-platform process, RAM, and presence-lock detection for Linux (`/proc`) and macOS (`ps` + `lsof`).
- Terminal bell and OSC 9 notifications for Kitty, iTerm2, Ghostty, and WezTerm.
- Optional official Antigravity hooks (`agyr install-hooks` / `agyr uninstall-hooks`).
- GitHub Releases binary self-updater (`agyr update`) with SHA-256 checksum verification and atomic binary replacement.
