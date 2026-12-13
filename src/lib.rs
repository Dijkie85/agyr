//! agyr: Fast, low-memory Rust terminal dashboard over isolated tmux for Antigravity CLI.

pub mod cli;
pub mod config;
pub mod hooks;
pub mod models;
pub mod readers;
pub mod state;
pub mod tmux_manager;
pub mod ui;
pub mod updater;
