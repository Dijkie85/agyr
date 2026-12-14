//! Isolated tmux server manager for agyr (resizable sidebar + non-stopping background panes).

use crate::config::{
    AppPaths, DEFAULT_TMUX_SESSION, DEFAULT_TMUX_SOCKET, OUTSIDE_PROJECT_ID, SIDEBAR_HIDDEN_WINDOW,
    SIDEBAR_RESIZE_STEP_PERCENT, UIStatePatch, WORKSPACE_WINDOW, clamp_sidebar_width,
    record_pending_meta, resolve_sidebar_width, update_ui_state,
};
use crate::hooks::find_in_path;
use crate::models::{AttentionReason, TmuxPaneInfo};
use regex::Regex;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use uuid::Uuid;

fn approval_patterns() -> &'static [Regex] {
    static PATS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATS.get_or_init(|| {
        vec![
            Regex::new(r"(?i)\b(allow|approve|proceed|permitir|aprobar)\b.*\b(deny|reject|cancel|rechazar)\b").unwrap(),
            Regex::new(r"(?i)\b(run command|execute command|permission required|requires approval|solicita permiso)\b").unwrap(),
            Regex::new(r"(?i)\b(always allow|allow once|allow for this session)\b").unwrap(),
            Regex::new(r"(?i)\[\s*y\s*/\s*n\s*\]").unwrap(),
        ]
    })
}

fn question_patterns() -> &'static [Regex] {
    static PATS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATS.get_or_init(|| {
        vec![
            Regex::new(r"(?i)\b(enter to select|↑/↓.*navigate|space to toggle|select an option)\b")
                .unwrap(),
            Regex::new(r"(?i)(recommended\)|escribí tu respuesta|type your answer)").unwrap(),
        ]
    })
}

fn ansi_escape_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").unwrap())
}

pub fn strip_ansi(text: &str) -> String {
    ansi_escape_re().replace_all(text, "").into_owned()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Inspect visible tail of a managed `agy` pane for approval or question prompts.
pub fn detect_pane_attention(captured_text: &str) -> (AttentionReason, String) {
    if captured_text.is_empty() {
        return (AttentionReason::None, String::new());
    }
    let clean = strip_ansi(captured_text);
    let lines: Vec<&str> = clean
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return (AttentionReason::None, String::new());
    }

    let start = lines.len().saturating_sub(14);
    let tail_lines = &lines[start..];
    let tail_block = tail_lines.join("\n");

    for pat in approval_patterns() {
        if pat.is_match(&tail_block) {
            let s_start = tail_lines.len().saturating_sub(3);
            let snippet = truncate_chars(&tail_lines[s_start..].join(" · "), 180);
            return (AttentionReason::Approval, snippet);
        }
    }

    for pat in question_patterns() {
        if pat.is_match(&tail_block) {
            let question_line = tail_lines
                .iter()
                .rev()
                .copied()
                .find(|ln| ln.contains('?'))
                .unwrap_or_else(|| tail_lines[tail_lines.len() - 1]);
            return (
                AttentionReason::Question,
                truncate_chars(question_line, 180),
            );
        }
    }

    (AttentionReason::None, String::new())
}

/// POSIX shell-quote a single argument (matching Python's shlex.quote).
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
            )
    });
    if safe {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

pub fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Resolve the executable path for invoking `agyr` subcommands from tmux.
pub fn resolve_self_command() -> String {
    if let Ok(exe) = env::current_exe()
        && exe
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "agyr")
    {
        return shell_quote(&exe.to_string_lossy());
    }
    if let Some(exe) = find_in_path("agyr") {
        return shell_quote(&exe.to_string_lossy());
    }
    "agyr".to_string()
}

/// Resolve the `agy` binary path.
pub fn resolve_agy_binary() -> String {
    if let Some(exe) = find_in_path("agy") {
        return exe.to_string_lossy().into_owned();
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/".to_string());
    PathBuf::from(home)
        .join(".local")
        .join("bin")
        .join("agy")
        .to_string_lossy()
        .into_owned()
}

fn format_self_subcommand(
    self_cmd: &str,
    subcommand: &str,
    socket_name: &str,
    session_name: &str,
) -> String {
    let mut flags = Vec::new();
    if socket_name != DEFAULT_TMUX_SOCKET {
        flags.push("--socket".to_string());
        flags.push(shell_quote(socket_name));
    }
    if session_name != DEFAULT_TMUX_SESSION {
        flags.push("--session".to_string());
        flags.push(shell_quote(session_name));
    }
    if flags.is_empty() {
        format!("{} {}", self_cmd, subcommand)
    } else {
        format!("{} {} {}", self_cmd, flags.join(" "), subcommand)
    }
}

/// Generate the isolated tmux configuration file for `tmux -L agyr`.
pub fn render_tmux_config(self_cmd: &str, socket_name: &str, session_name: &str) -> String {
    let toggle_cmd = format_self_subcommand(self_cmd, "toggle-sidebar", socket_name, session_name);
    let shrink_cmd = format_self_subcommand(
        self_cmd,
        &format!("resize-sidebar -{}", SIDEBAR_RESIZE_STEP_PERCENT),
        socket_name,
        session_name,
    );
    let grow_cmd = format_self_subcommand(
        self_cmd,
        &format!("resize-sidebar {}", SIDEBAR_RESIZE_STEP_PERCENT),
        socket_name,
        session_name,
    );
    let apply_width_cmd =
        format_self_subcommand(self_cmd, "resize-sidebar 0", socket_name, session_name);
    let quit_popup_cmd = format_self_subcommand(self_cmd, "quit-popup", socket_name, session_name);
    let status_cmd = format!("{} status-bar", self_cmd);
    let default_lang = if cfg!(target_os = "macos") {
        "en_US.UTF-8"
    } else {
        "C.UTF-8"
    };
    format!(
        r##"# Isolated agyr tmux configuration (does not modify ~/.tmux.conf)
set-environment -g LANG {default_lang}
set -g mouse on
set -g focus-follows-mouse on
set -g focus-events on
set -g escape-time 10
set -g remain-on-exit off
set -g default-terminal "tmux-256color"
set -as terminal-features ",xterm-kitty:hyperlinks,xterm-kitty:RGB,xterm-256color:RGB"

# Status bar with attention alerts and open session metrics
set -g status on
set -g status-position bottom
set -g status-interval 2
set -g status-style "bg=#161b22,fg=#c9d1d9"
set -g status-left-length 30
set -g status-right-length 125
set -g status-left " #[bold,fg=#58a6ff]Antigravity#[default] │ "
set -g status-right "#({status_cmd}) "
set -g window-status-format ""
set -g window-status-current-format ""
set -g pane-border-style "fg=#30363d"
set -g pane-active-border-style "fg=#58a6ff"

# Switch focus between sidebar and agy pane without prefix (standard Ctrl+b also works)
bind-key -n M-Left select-pane -L
bind-key -n M-Right select-pane -R
bind-key -n M-h select-pane -L
bind-key -n M-l select-pane -R

# Toggle sidebar visibility and adjust width
bind-key -n M-b run-shell "{toggle_cmd}"
bind-key -n M-[ run-shell "{shrink_cmd}"
bind-key -n M-] run-shell "{grow_cmd}"

# Open quit dialog from any pane (detach or close all sessions)
bind-key -n C-q run-shell -b "{quit_popup_cmd} --client '#{{client_tty}}'"

# Keep configured sidebar percentage on attach or terminal resize
set-hook -g client-attached 'run-shell "{apply_width_cmd}"'
set-hook -g client-resized 'run-shell "{apply_width_cmd}"'
"##
    )
}

#[derive(Debug, Clone)]
pub struct NewConvRequest {
    pub cwd: PathBuf,
    pub project: Option<String>,
    pub project_name: Option<String>,
    pub new_project: bool,
    pub model: Option<String>,
    pub mode: Option<String>,
}

/// Abstract tmux backend to enable deterministic unit tests without spawning tmux.
pub trait TmuxBackend: Send + Sync {
    fn list_panes(&self) -> Vec<TmuxPaneInfo>;
    fn capture_pane_tail(&self, pane_id: &str, lines: usize) -> String;
    fn update_pane_conv_id(&self, pane_id: &str, real_conv_id: &str);
    fn open_or_switch_conversation(
        &self,
        conv_id: &str,
        cwd: Option<&Path>,
    ) -> Result<String, String>;
    fn start_new_conversation(&self, req: &NewConvRequest) -> Result<(String, String), String>;
    fn close_conversation_pane(&self, conv_id: &str) -> bool;
    fn close_all_conversation_panes(&self) -> usize;
    fn get_client_ttys(&self) -> Vec<String>;
    fn open_new_conversation_popup(&self, preselect_project_id: Option<&str>) -> bool;
    fn open_help_popup(&self) -> bool;
    fn open_quit_popup(&self) -> bool {
        false
    }
    fn detach_client(&self) -> bool {
        false
    }
    fn kill_session(&self) -> bool {
        false
    }
    fn supports_popups(&self) -> bool {
        true
    }
}

/// Controller for the dedicated `agyr` tmux server.
#[derive(Debug, Clone)]
pub struct TmuxManager {
    pub paths: AppPaths,
    pub socket_name: String,
    pub session_name: String,
}

impl TmuxManager {
    pub fn new(paths: AppPaths, socket_name: String, session_name: String) -> Self {
        Self {
            paths,
            socket_name,
            session_name,
        }
    }

    pub fn run(&self, args: &[&str]) -> Option<Output> {
        Command::new("tmux")
            .arg("-L")
            .arg(&self.socket_name)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .ok()
    }

    pub fn run_owned(&self, args: &[String]) -> Option<Output> {
        Command::new("tmux")
            .arg("-L")
            .arg(&self.socket_name)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .ok()
    }

    pub fn ensure_tmux_config(&self) -> Result<PathBuf, String> {
        fs::create_dir_all(&self.paths.cache_dir)
            .map_err(|e| format!("Failed to create cache directory: {}", e))?;
        let conf_path = self.paths.tmux_conf_path();
        let content = render_tmux_config(
            &resolve_self_command(),
            &self.socket_name,
            &self.session_name,
        );
        fs::write(&conf_path, content).map_err(|e| format!("Failed to write tmux.conf: {}", e))?;
        Ok(conf_path)
    }

    pub fn has_session(&self) -> bool {
        self.run(&["has-session", "-t", &self.session_name])
            .is_some_and(|out| out.status.success())
    }

    pub fn recreate_sidebar_pane_with_cmd(&self, sidebar_cmd: &str) -> bool {
        let panes = self.list_panes();
        let sidebar_pct = format!("{}%", resolve_sidebar_width(&self.paths, None));
        let target_win = format!("{}:{}", self.session_name, WORKSPACE_WINDOW);
        let home_str = self.paths.home.to_string_lossy().into_owned();
        let target_pane = Self::find_workspace_right_pane(&panes)
            .map(|p| p.pane_id.clone())
            .unwrap_or(target_win);

        let Some(out) = self.run(&[
            "split-window",
            "-h",
            "-b",
            "-l",
            &sidebar_pct,
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &target_pane,
            "-c",
            &home_str,
            sidebar_cmd,
        ]) else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let sidebar_id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if sidebar_id.is_empty() {
            return false;
        }
        let _ = self.run(&[
            "set-option",
            "-p",
            "-t",
            &sidebar_id,
            "@agy_role",
            "sidebar",
        ]);
        let _ = self.run(&["select-pane", "-t", &sidebar_id]);
        true
    }

    fn recreate_sidebar_pane(&self) -> bool {
        let sidebar_cmd = format_self_subcommand(
            &resolve_self_command(),
            "sidebar",
            &self.socket_name,
            &self.session_name,
        );
        self.recreate_sidebar_pane_with_cmd(&sidebar_cmd)
    }

    pub fn ensure_session(&self) -> Result<(), String> {
        let conf_path = self.ensure_tmux_config()?;
        let conf_str = conf_path.to_string_lossy().into_owned();
        if self.has_session() {
            let _ = self.run(&["source-file", &conf_str]);
            let panes = self.list_panes();
            if Self::find_sidebar_pane(&panes).is_none() {
                let _ = self.recreate_sidebar_pane();
            }
            let _ = self.resize_sidebar(0);
            return Ok(());
        }

        let self_cmd = resolve_self_command();
        let sidebar_cmd =
            format_self_subcommand(&self_cmd, "sidebar", &self.socket_name, &self.session_name);
        let placeholder_cmd = format!("{} placeholder", self_cmd);
        let home_str = self.paths.home.to_string_lossy().into_owned();
        let (term_cols, term_rows) = crossterm::terminal::size().unwrap_or((160, 48));
        let cols_str = term_cols.max(80).to_string();
        let rows_str = term_rows.max(24).to_string();

        let out = self
            .run(&[
                "-f",
                &conf_str,
                "new-session",
                "-d",
                "-x",
                &cols_str,
                "-y",
                &rows_str,
                "-s",
                &self.session_name,
                "-n",
                WORKSPACE_WINDOW,
                "-c",
                &home_str,
                &sidebar_cmd,
            ])
            .ok_or_else(|| "Failed to run tmux (is tmux installed?)".to_string())?;
        if !out.status.success() {
            return Err(format!(
                "Failed to start tmux: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }

        let target_pane0 = format!("{}:{}.0", self.session_name, WORKSPACE_WINDOW);
        let sidebar_id = self
            .run(&["display-message", "-p", "-t", &target_pane0, "#{pane_id}"])
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();

        if !sidebar_id.is_empty() {
            let _ = self.run(&[
                "set-option",
                "-p",
                "-t",
                &sidebar_id,
                "@agy_role",
                "sidebar",
            ]);
        }

        let sidebar_pct = resolve_sidebar_width(&self.paths, None);
        let right_pct = format!("{}%", 100 - sidebar_pct);
        let target_win = format!("{}:{}", self.session_name, WORKSPACE_WINDOW);
        let right_id = self
            .run(&[
                "split-window",
                "-h",
                "-l",
                &right_pct,
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &target_win,
                "-c",
                &home_str,
                &placeholder_cmd,
            ])
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();

        if !right_id.is_empty() {
            let _ = self.run(&[
                "set-option",
                "-p",
                "-t",
                &right_id,
                "@agy_role",
                "placeholder",
            ]);
        }

        if !sidebar_id.is_empty() {
            let width_arg = format!("{}%", sidebar_pct);
            let _ = self.run(&["resize-pane", "-t", &sidebar_id, "-x", &width_arg]);
            let _ = self.run(&["select-pane", "-t", &sidebar_id]);
        }
        Ok(())
    }

    pub fn attach_session(&self) -> i32 {
        if let Err(err) = self.ensure_session() {
            eprintln!("{}", err);
            return 1;
        }
        let status = Command::new("tmux")
            .env_remove("TMUX")
            .args([
                "-L",
                &self.socket_name,
                "attach-session",
                "-t",
                &self.session_name,
            ])
            .status();
        match status {
            Ok(s) => s.code().unwrap_or(1),
            Err(e) => {
                eprintln!("Failed to attach to tmux: {}", e);
                1
            }
        }
    }

    pub fn reload_session(&self) -> bool {
        let Ok(conf_path) = self.ensure_tmux_config() else {
            return false;
        };
        if !self.has_session() {
            return false;
        }
        let conf_str = conf_path.to_string_lossy().into_owned();
        let _ = self.run(&["source-file", &conf_str]);
        let panes = self.list_panes();
        let Some(sidebar) = Self::find_sidebar_pane(&panes) else {
            return self.recreate_sidebar_pane();
        };
        let sidebar_cmd = format_self_subcommand(
            &resolve_self_command(),
            "sidebar",
            &self.socket_name,
            &self.session_name,
        );
        let ok = self
            .run(&["respawn-pane", "-k", "-t", &sidebar.pane_id, &sidebar_cmd])
            .is_some_and(|o| o.status.success());
        if ok {
            let _ = self.resize_sidebar(0);
        }
        ok
    }

    pub fn find_workspace_right_pane(panes: &[TmuxPaneInfo]) -> Option<&TmuxPaneInfo> {
        panes
            .iter()
            .find(|p| p.active_in_workspace && p.role != "sidebar")
    }

    pub fn find_sidebar_pane(panes: &[TmuxPaneInfo]) -> Option<&TmuxPaneInfo> {
        panes.iter().find(|p| p.role == "sidebar")
    }

    pub fn find_placeholder_pane(panes: &[TmuxPaneInfo]) -> Option<&TmuxPaneInfo> {
        panes.iter().find(|p| p.role == "placeholder")
    }

    pub fn spawn_hidden_window(
        &self,
        window_name: &str,
        cwd: &Path,
        command: &str,
    ) -> Result<String, String> {
        let target_cwd = if cwd.is_dir() { cwd } else { &self.paths.home };
        let cwd_str = target_cwd.to_string_lossy().into_owned();
        let out = self
            .run(&[
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &self.session_name,
                "-n",
                window_name,
                "-c",
                &cwd_str,
                command,
            ])
            .ok_or_else(|| "Failed to run tmux new-window".to_string())?;
        let pane_id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || pane_id.is_empty() {
            return Err(format!(
                "Failed to open tmux window: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(pane_id)
    }

    pub fn swap_into_right_slot(&self, target_pane_id: &str, panes: &[TmuxPaneInfo]) {
        if let Some(right_pane) = Self::find_workspace_right_pane(panes) {
            if right_pane.pane_id != target_pane_id {
                let _ = self.run(&[
                    "swap-pane",
                    "-d",
                    "-s",
                    target_pane_id,
                    "-t",
                    &right_pane.pane_id,
                ]);
            }
        } else {
            let right_pct = format!("{}%", 100 - resolve_sidebar_width(&self.paths, None));
            let target_win = format!("{}:{}", self.session_name, WORKSPACE_WINDOW);
            let _ = self.run(&[
                "join-pane",
                "-h",
                "-l",
                &right_pct,
                "-s",
                target_pane_id,
                "-t",
                &target_win,
            ]);
        }
        let _ = self.run(&["select-pane", "-t", target_pane_id]);
    }

    pub fn resize_sidebar(&self, delta_percent: i32) -> i32 {
        let current = resolve_sidebar_width(&self.paths, None);
        let new_width = clamp_sidebar_width(current + delta_percent);
        if delta_percent != 0 {
            update_ui_state(
                &self.paths.ui_state_path(),
                UIStatePatch {
                    sidebar_width_percent: Some(Some(new_width)),
                    ..Default::default()
                },
            );
        }

        let panes = self.list_panes();
        let sidebar = Self::find_sidebar_pane(&panes);
        let right_pane = Self::find_workspace_right_pane(&panes);
        if let (Some(sb), Some(_)) = (sidebar, right_pane)
            && sb.active_in_workspace
        {
            let width_arg = format!("{}%", new_width);
            let _ = self.run(&["resize-pane", "-t", &sb.pane_id, "-x", &width_arg]);
        }
        new_width
    }

    pub fn toggle_sidebar(&self) -> bool {
        let panes = self.list_panes();
        let Some(sidebar) = Self::find_sidebar_pane(&panes) else {
            return self.recreate_sidebar_pane();
        };

        if sidebar.active_in_workspace {
            let Some(right_pane) = Self::find_workspace_right_pane(&panes) else {
                return false;
            };
            let _ = self.run(&[
                "break-pane",
                "-d",
                "-s",
                &sidebar.pane_id,
                "-n",
                SIDEBAR_HIDDEN_WINDOW,
            ]);
            let _ = self.run(&["select-pane", "-t", &right_pane.pane_id]);
            return true;
        }

        let sidebar_pct = format!("{}%", resolve_sidebar_width(&self.paths, None));
        let target_win = format!("{}:{}", self.session_name, WORKSPACE_WINDOW);
        let _ = self.run(&[
            "join-pane",
            "-h",
            "-b",
            "-l",
            &sidebar_pct,
            "-s",
            &sidebar.pane_id,
            "-t",
            &target_win,
        ]);
        let _ = self.run(&["select-pane", "-t", &sidebar.pane_id]);
        true
    }

    fn run_popup_for_client(
        &self,
        client: &str,
        command: &str,
        width: &str,
        height: &str,
        title: &str,
        styled: bool,
    ) -> Option<Output> {
        let mut args = vec![
            "display-popup".to_string(),
            "-E".to_string(),
            "-c".to_string(),
            client.to_string(),
            "-w".to_string(),
            width.to_string(),
            "-h".to_string(),
            height.to_string(),
        ];
        if styled {
            args.push("-b".to_string());
            args.push("rounded".to_string());
            args.push("-S".to_string());
            args.push("fg=#58a6ff".to_string());
            if !title.is_empty() {
                args.push("-T".to_string());
                args.push(format!(" {} ", title));
            }
        }
        args.push(command.to_string());
        self.run_owned(&args)
    }

    pub fn open_popup(&self, command: &str, width: &str, height: &str, title: &str) -> bool {
        let clients = self.get_client_ttys();
        let Some(first_client) = clients.first() else {
            return false;
        };
        self.run_popup_for_client(first_client, command, width, height, title, true)
            .is_some_and(|o| o.status.success())
    }

    pub fn open_quit_popup_for(&self, client: Option<&str>) -> bool {
        let target_client = client
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.get_client_ttys().into_iter().next());
        let Some(target_client) = target_client else {
            return false;
        };
        let self_cmd = resolve_self_command();
        let sub = format!("quit-modal --client {}", shell_quote(&target_client));
        let cmd = format_self_subcommand(&self_cmd, &sub, &self.socket_name, &self.session_name);

        let popup_opened = |out: Option<Output>| -> bool {
            match out {
                Some(o) if o.status.success() => true,
                // If the popup opened and the user chose Detach or Quit, tmux tears down the
                // popup immediately without writing a popup-launch error to stderr.
                Some(o) => String::from_utf8_lossy(&o.stderr).trim().is_empty(),
                None => false,
            }
        };

        if popup_opened(self.run_popup_for_client(
            &target_client,
            &cmd,
            "56",
            "15",
            "Quit agyr",
            true,
        )) {
            return true;
        }
        // Fallback for tmux 3.2 (display-popup without -b/-S/-T styling flags).
        popup_opened(self.run_popup_for_client(&target_client, &cmd, "56", "15", "", false))
    }

    pub fn detach_client_target(&self, client: Option<&str>) -> bool {
        if let Some(target) = client.map(str::trim).filter(|s| !s.is_empty()) {
            return self
                .run(&["detach-client", "-t", target])
                .is_some_and(|o| o.status.success());
        }
        let clients = self.get_client_ttys();
        if let Some(first_client) = clients.first() {
            return self
                .run(&["detach-client", "-t", first_client])
                .is_some_and(|o| o.status.success());
        }
        self.run(&["detach-client", "-s", &self.session_name])
            .is_some_and(|o| o.status.success())
    }

    pub fn display_message(&self, client: Option<&str>, message: &str) {
        if let Some(target) = client.map(str::trim).filter(|s| !s.is_empty()) {
            let _ = self.run(&["display-message", "-c", target, message]);
        } else {
            let _ = self.run(&["display-message", "-t", &self.session_name, message]);
        }
    }

    pub fn focus_sidebar(&self) {
        let panes = self.list_panes();
        if let Some(sidebar) = Self::find_sidebar_pane(&panes)
            && sidebar.active_in_workspace
        {
            let _ = self.run(&["select-pane", "-t", &sidebar.pane_id]);
        }
    }
}

impl TmuxBackend for TmuxManager {
    fn list_panes(&self) -> Vec<TmuxPaneInfo> {
        let fmt = "#{pane_id}\t#{window_id}\t#{window_name}\t#{pane_pid}\t#{@agy_role}\t#{@agy_conv_id}\t#{pane_dead}";
        let Some(out) = self.run(&["list-panes", "-s", "-t", &self.session_name, "-F", fmt]) else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut panes = Vec::new();
        for line in stdout.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 7 {
                continue;
            }
            let pane_pid = parts[3].trim().parse::<i32>().unwrap_or(0);
            panes.push(TmuxPaneInfo {
                pane_id: parts[0].to_string(),
                window_id: parts[1].to_string(),
                window_name: parts[2].to_string(),
                pane_pid,
                role: parts[4].trim().to_string(),
                conv_id: parts[5].trim().to_string(),
                active_in_workspace: parts[2] == WORKSPACE_WINDOW,
                pane_dead: parts[6].trim() == "1",
            });
        }
        panes
    }

    fn capture_pane_tail(&self, pane_id: &str, lines: usize) -> String {
        let start = format!("-{}", lines);
        let Some(out) = self.run(&["capture-pane", "-p", "-t", pane_id, "-S", &start]) else {
            return String::new();
        };
        if !out.status.success() {
            return String::new();
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn update_pane_conv_id(&self, pane_id: &str, real_conv_id: &str) {
        let _ = self.run(&[
            "set-option",
            "-p",
            "-t",
            pane_id,
            "@agy_conv_id",
            real_conv_id,
        ]);
    }

    fn open_or_switch_conversation(
        &self,
        conv_id: &str,
        cwd: Option<&Path>,
    ) -> Result<String, String> {
        let panes = self.list_panes();
        if let Some(existing) = panes
            .iter()
            .find(|p| p.role == "conv" && p.conv_id == conv_id && !p.pane_dead)
        {
            if existing.active_in_workspace {
                let _ = self.run(&["select-pane", "-t", &existing.pane_id]);
                return Ok(existing.pane_id.clone());
            }
            self.swap_into_right_slot(&existing.pane_id, &panes);
            return Ok(existing.pane_id.clone());
        }

        let agy_bin = resolve_agy_binary();
        let cmd = shell_join(&[agy_bin, "-r".to_string(), conv_id.to_string()]);
        let short_id: String = conv_id.chars().take(8).collect();
        let pane_id = self.spawn_hidden_window(
            &format!("bg-{}", short_id),
            cwd.unwrap_or(&self.paths.home),
            &cmd,
        )?;
        let _ = self.run(&["set-option", "-p", "-t", &pane_id, "@agy_role", "conv"]);
        let _ = self.run(&["set-option", "-p", "-t", &pane_id, "@agy_conv_id", conv_id]);
        self.swap_into_right_slot(&pane_id, &panes);
        Ok(pane_id)
    }

    fn start_new_conversation(&self, req: &NewConvRequest) -> Result<(String, String), String> {
        let agy_bin = resolve_agy_binary();
        let mut argv = vec![agy_bin];
        if let Some(ref proj) = req.project {
            argv.push("--project".to_string());
            argv.push(proj.clone());
        } else if req.new_project {
            argv.push("--new-project".to_string());
        }
        if let Some(ref model) = req.model {
            argv.push("--model".to_string());
            argv.push(model.clone());
        }
        if let Some(ref mode) = req.mode {
            argv.push("--mode".to_string());
            argv.push(mode.clone());
        }

        let hex = Uuid::new_v4().simple().to_string();
        let pending_id = format!("pending:{}", &hex[..10]);
        let panes = self.list_panes();
        let pane_id = self.spawn_hidden_window(
            &format!("new-{}", &pending_id[pending_id.len() - 6..]),
            &req.cwd,
            &shell_join(&argv),
        )?;
        let _ = self.run(&["set-option", "-p", "-t", &pane_id, "@agy_role", "conv"]);
        let _ = self.run(&[
            "set-option",
            "-p",
            "-t",
            &pane_id,
            "@agy_conv_id",
            &pending_id,
        ]);

        let canon_repos = fs::canonicalize(&self.paths.repos_dir)
            .unwrap_or_else(|_| self.paths.repos_dir.clone());
        let in_repos = req.cwd.parent().is_some_and(|parent| {
            parent == self.paths.repos_dir
                || fs::canonicalize(parent).is_ok_and(|cp| cp == canon_repos)
        });
        let cwd_name = req
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let resolved_proj_id = req.project.clone().unwrap_or_else(|| {
            if in_repos {
                format!("folder:{}", cwd_name)
            } else {
                OUTSIDE_PROJECT_ID.to_string()
            }
        });
        let resolved_proj_name = req.project_name.clone().unwrap_or_else(|| {
            if in_repos {
                cwd_name
            } else {
                "No project".to_string()
            }
        });

        record_pending_meta(
            &self.paths.pending_meta_path(),
            &pending_id,
            &resolved_proj_id,
            &resolved_proj_name,
            &req.cwd,
        );

        self.swap_into_right_slot(&pane_id, &panes);
        Ok((pane_id, pending_id))
    }

    fn close_conversation_pane(&self, conv_id: &str) -> bool {
        let panes = self.list_panes();
        let Some(target) = panes
            .iter()
            .find(|p| p.role == "conv" && p.conv_id == conv_id)
        else {
            return false;
        };

        if target.active_in_workspace {
            let replacement = panes
                .iter()
                .find(|p| p.role == "conv" && p.pane_id != target.pane_id && !p.pane_dead)
                .or_else(|| Self::find_placeholder_pane(&panes));

            if let Some(rep) = replacement {
                let _ = self.run(&["swap-pane", "-d", "-s", &rep.pane_id, "-t", &target.pane_id]);
            } else if let Ok(ph_id) = self.spawn_hidden_window(
                "_placeholder",
                &self.paths.home,
                &format!("{} placeholder", resolve_self_command()),
            ) {
                let _ = self.run(&["set-option", "-p", "-t", &ph_id, "@agy_role", "placeholder"]);
                let _ = self.run(&["swap-pane", "-d", "-s", &ph_id, "-t", &target.pane_id]);
            }
        }

        let ok = self
            .run(&["kill-pane", "-t", &target.pane_id])
            .is_some_and(|o| o.status.success());

        let after_panes = self.list_panes();
        if let Some(sidebar) = Self::find_sidebar_pane(&after_panes)
            && sidebar.active_in_workspace
        {
            let _ = self.run(&["select-pane", "-t", &sidebar.pane_id]);
        }
        ok
    }

    fn close_all_conversation_panes(&self) -> usize {
        let panes = self.list_panes();
        let targets: Vec<&TmuxPaneInfo> = panes.iter().filter(|p| p.role == "conv").collect();
        if targets.is_empty() {
            return 0;
        }

        if let Some(active_conv) = targets.iter().find(|p| p.active_in_workspace) {
            if let Some(placeholder) = Self::find_placeholder_pane(&panes) {
                let _ = self.run(&[
                    "swap-pane",
                    "-d",
                    "-s",
                    &placeholder.pane_id,
                    "-t",
                    &active_conv.pane_id,
                ]);
            } else if let Ok(ph_id) = self.spawn_hidden_window(
                "_placeholder",
                &self.paths.home,
                &format!("{} placeholder", resolve_self_command()),
            ) {
                let _ = self.run(&["set-option", "-p", "-t", &ph_id, "@agy_role", "placeholder"]);
                let _ = self.run(&["swap-pane", "-d", "-s", &ph_id, "-t", &active_conv.pane_id]);
            }
        }

        let mut closed = 0;
        for target in &targets {
            if self
                .run(&["kill-pane", "-t", &target.pane_id])
                .is_some_and(|o| o.status.success())
            {
                closed += 1;
            }
        }

        let after_panes = self.list_panes();
        if let Some(sidebar) = Self::find_sidebar_pane(&after_panes)
            && sidebar.active_in_workspace
        {
            let _ = self.run(&["select-pane", "-t", &sidebar.pane_id]);
        }
        closed
    }

    fn get_client_ttys(&self) -> Vec<String> {
        let Some(out) = self.run(&[
            "list-clients",
            "-t",
            &self.session_name,
            "-F",
            "#{client_activity}\t#{client_tty}",
        ]) else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut clients: Vec<(i64, String)> = Vec::new();
        for ln in stdout.lines() {
            let trimmed = ln.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parts: Vec<&str> = trimmed.split('\t').collect();
            if parts.len() == 2 && !parts[1].is_empty() {
                let activity = parts[0].parse::<i64>().unwrap_or(0);
                clients.push((activity, parts[1].to_string()));
            } else if !parts[0].is_empty() {
                clients.push((0, parts[0].to_string()));
            }
        }
        clients.sort_by_key(|b| std::cmp::Reverse(b.0));
        clients.into_iter().map(|(_, tty)| tty).collect()
    }

    fn open_new_conversation_popup(&self, preselect_project_id: Option<&str>) -> bool {
        let self_cmd = resolve_self_command();
        let mut sub = "new-modal".to_string();
        if let Some(pid) = preselect_project_id
            && !pid.is_empty()
        {
            sub.push_str(&format!(" --preselect-project {}", shell_quote(pid)));
        }
        let cmd = format_self_subcommand(&self_cmd, &sub, &self.socket_name, &self.session_name);
        self.open_popup(&cmd, "68%", "76%", "New conversation")
    }

    fn open_help_popup(&self) -> bool {
        let self_cmd = resolve_self_command();
        let cmd = format_self_subcommand(
            &self_cmd,
            "help-modal",
            &self.socket_name,
            &self.session_name,
        );
        self.open_popup(&cmd, "66%", "78%", "Shortcuts & help")
    }

    fn open_quit_popup(&self) -> bool {
        self.open_quit_popup_for(None)
    }

    fn detach_client(&self) -> bool {
        self.detach_client_target(None)
    }

    fn kill_session(&self) -> bool {
        self.run(&["kill-session", "-t", &self.session_name])
            .is_some_and(|o| o.status.success())
    }
}
