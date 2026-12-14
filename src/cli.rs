//! CLI entrypoint for agyr.

use crate::config::{
    AppPaths, DEFAULT_TMUX_SESSION, DEFAULT_TMUX_SOCKET, UIStatePatch, load_app_config,
    load_ui_state, update_ui_state,
};
use crate::hooks::{install_hooks, is_hooks_installed, record_hook_event, uninstall_hooks};
use crate::readers::models_list::spawn_models_refresh;
use crate::readers::projects::{list_local_repos, load_projects};
use crate::tmux_manager::{NewConvRequest, TmuxBackend, TmuxManager};
use crate::ui::app::run_sidebar_tui;
use crate::ui::modals::{QuitChoice, run_help_popup, run_new_conversation_popup, run_quit_popup};
use crate::ui::theme::format_ram_mb;
use crate::updater::{
    CURRENT_VERSION, SkipReason, UpdateOptions, UpdateOutcome, cached_available_update,
    check_and_update_default, env_disables_update, spawn_background_update_check_if_stale,
};
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Parser)]
#[command(
    name = "agyr",
    version,
    about = "Terminal dashboard over isolated tmux for managing multiple Antigravity CLI conversations in parallel."
)]
pub struct Cli {
    /// Dedicated tmux socket name (default: agyr)
    #[arg(long, default_value = DEFAULT_TMUX_SOCKET)]
    pub socket: String,

    /// Tmux session name (default: main)
    #[arg(long, default_value = DEFAULT_TMUX_SESSION)]
    pub session: String,

    /// Skip update checks and auto-updates on startup
    #[arg(long)]
    pub no_update: bool,

    /// Reload active tmux session after an automatic update
    #[arg(long, hide = true)]
    pub post_update_reload: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Run the left sidebar TUI (internal, invoked by tmux)
    Sidebar,
    /// Right-pane initial welcome screen (internal, invoked by tmux)
    Placeholder,
    /// Toggle sidebar visibility
    ToggleSidebar,
    /// Reload tmux configuration and sidebar without closing open sessions
    Reload,
    /// Check for and install the latest GitHub Release
    Update,
    /// Adjust sidebar width by a relative percentage delta
    ResizeSidebar {
        /// Relative percentage change (e.g. -5 or 5)
        #[arg(allow_hyphen_values = true)]
        delta: i32,
    },
    /// Open the centered new-conversation picker (internal)
    NewModal {
        /// Project ID to preselect
        #[arg(long)]
        preselect_project: Option<String>,
    },
    /// Open the shortcuts & help modal (internal)
    HelpModal,
    /// Open the quit popup for the active client (internal, invoked by tmux)
    QuitPopup {
        /// Target tmux client tty
        #[arg(long)]
        client: Option<String>,
    },
    /// Open the quit dialog (internal)
    QuitModal {
        /// Target tmux client tty to detach if requested
        #[arg(long)]
        client: Option<String>,
    },
    /// Print formatted summary for the tmux bottom status bar
    StatusBar,
    /// Install optional Antigravity hooks in ~/.gemini/config/hooks.json
    InstallHooks,
    /// Remove optional agyr hooks from ~/.gemini/config/hooks.json
    UninstallHooks,
    /// Check whether optional agyr hooks are installed
    HooksStatus,
    /// Record an incoming event emitted by Antigravity hooks
    HookEvent {
        #[arg(value_parser = ["session_start", "question", "running", "stop"])]
        event_type: String,
    },
}

fn is_stderr_tty() -> bool {
    unsafe { libc::isatty(libc::STDERR_FILENO) != 0 }
}

fn clear_stderr_line() {
    let mut err = io::stderr().lock();
    let _ = err.write_all(b"\r\x1b[2K");
    let _ = err.flush();
}

fn reexec_updated_binary(installed_path: &Path, socket: &str, session: &str) -> io::Error {
    let mut cmd = Command::new(installed_path);
    cmd.arg("--no-update").arg("--post-update-reload");
    if socket != DEFAULT_TMUX_SOCKET {
        cmd.arg("--socket").arg(socket);
    }
    if session != DEFAULT_TMUX_SESSION {
        cmd.arg("--session").arg(session);
    }
    cmd.exec()
}

fn cmd_launch(
    paths: AppPaths,
    socket: String,
    session: String,
    no_update: bool,
    post_update_reload: bool,
) -> i32 {
    if !no_update && !env_disables_update() {
        let app_config = load_app_config(&paths);
        if app_config.auto_update {
            let opts = UpdateOptions::from_app(&paths, &app_config);
            let tty = is_stderr_tty();
            let mut showed_transient = false;
            if tty {
                let mut err = io::stderr().lock();
                let _ = err.write_all(b"Checking for updates...");
                let _ = err.flush();
                showed_transient = true;
            }

            let outcome = check_and_update_default(&opts, |new_tag| {
                if showed_transient {
                    clear_stderr_line();
                    showed_transient = false;
                }
                eprintln!("New version available ({}). Updating...", new_tag);
            });

            if showed_transient {
                clear_stderr_line();
            }

            match outcome {
                UpdateOutcome::Updated {
                    installed_path,
                    new_version,
                    ..
                } => {
                    eprintln!("Updated to {}. Launching new version...", new_version);
                    let err = reexec_updated_binary(&installed_path, &socket, &session);
                    eprintln!(
                        "Could not restart with the updated binary ({}). Starting current version.",
                        err
                    );
                }
                UpdateOutcome::Failed(err) => {
                    eprintln!("Auto-update failed ({}). Starting current version.", err);
                }
                UpdateOutcome::UpToDate | UpdateOutcome::Skipped(_) => {}
            }
        } else if app_config.check_updates {
            if let Some(latest_tag) = cached_available_update(&paths, CURRENT_VERSION) {
                eprintln!(
                    "Update available: {} (current: v{}). Run `agyr update` to upgrade.",
                    latest_tag, CURRENT_VERSION
                );
            }
            spawn_background_update_check_if_stale(&paths, &app_config);
        }
    }

    let tmux = TmuxManager::new(paths, socket, session);
    if post_update_reload && tmux.has_session() {
        let _ = tmux.reload_session();
    }
    tmux.attach_session()
}

fn cmd_update(paths: AppPaths, socket: String, session: String) -> i32 {
    let app_config = load_app_config(&paths);
    let opts = UpdateOptions::from_app(&paths, &app_config);
    println!("Checking for updates (current: v{})...", CURRENT_VERSION);

    let outcome = check_and_update_default(&opts, |new_tag| {
        println!("Downloading and verifying {}...", new_tag);
    });

    match outcome {
        UpdateOutcome::UpToDate => {
            println!(
                "You are already on the latest version (v{}).",
                CURRENT_VERSION
            );
            0
        }
        UpdateOutcome::Updated {
            installed_path,
            new_version,
            ..
        } => {
            let tmux = TmuxManager::new(paths, socket.clone(), session.clone());
            if tmux.has_session() {
                let mut cmd = Command::new(&installed_path);
                if socket != DEFAULT_TMUX_SOCKET {
                    cmd.arg("--socket").arg(&socket);
                }
                if session != DEFAULT_TMUX_SESSION {
                    cmd.arg("--session").arg(&session);
                }
                cmd.arg("reload");
                if cmd.status().is_ok_and(|s| s.success()) {
                    println!("Updated to {} and reloaded active sidebar.", new_version);
                    return 0;
                }
            }
            println!("Updated to {}.", new_version);
            0
        }
        UpdateOutcome::Skipped(SkipReason::AlreadyInProgress) => {
            println!("An update is already in progress.");
            0
        }
        UpdateOutcome::Skipped(SkipReason::UnsupportedPlatform) => {
            eprintln!("Prebuilt release binaries are not available for this platform.");
            1
        }
        UpdateOutcome::Skipped(SkipReason::NoReleaseAsset) => {
            eprintln!("No matching release archive or checksums.txt found in the latest release.");
            1
        }
        UpdateOutcome::Skipped(SkipReason::OfflineOrTimeout(reason)) => {
            eprintln!("Could not check for updates ({}).", reason);
            1
        }
        UpdateOutcome::Skipped(SkipReason::Disabled) => {
            println!("Updates are disabled.");
            0
        }
        UpdateOutcome::Failed(err) => {
            eprintln!("Update failed: {}", err);
            1
        }
    }
}

fn cmd_sidebar(paths: AppPaths, socket: String, session: String) -> i32 {
    let app_config = load_app_config(&paths);
    let tmux: Arc<dyn TmuxBackend> = Arc::new(TmuxManager::new(paths.clone(), socket, session));
    if let Err(err) = run_sidebar_tui(paths, Some(tmux), app_config) {
        eprintln!("Sidebar error: {}", err);
        return 1;
    }
    0
}

fn render_placeholder_screen() {
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    let cols = cols as usize;
    let rows = rows as usize;
    let lines: [(&str, &str); 7] = [
        ("\x1b[1;36mAntigravity\x1b[0m", "Antigravity"),
        ("", ""),
        (
            "Select a conversation on the left and press \x1b[1mEnter\x1b[0m.",
            "Select a conversation on the left and press Enter.",
        ),
        (
            "Press \x1b[1mn\x1b[0m to start a new conversation or \x1b[1m?\x1b[0m for shortcuts.",
            "Press n to start a new conversation or ? for shortcuts.",
        ),
        ("", ""),
        (
            "\x1b[2mAlt+←/→ switch pane · Alt+b sidebar · Alt+[/] width\x1b[0m",
            "Alt+←/→ switch pane · Alt+b sidebar · Alt+[/] width",
        ),
        (
            "\x1b[2mCtrl+q (any pane) or q (sidebar) to quit\x1b[0m",
            "Ctrl+q (any pane) or q (sidebar) to quit",
        ),
    ];

    let top_pad = (rows.saturating_sub(lines.len()) / 2).max(1);
    let mut out = String::with_capacity(512);
    out.push_str("\x1b[2J\x1b[H\x1b[?25l");
    for _ in 0..top_pad {
        out.push('\n');
    }
    for (styled, plain) in lines {
        let vis_len = plain.width();
        let left_pad = cols.saturating_sub(vis_len) / 2;
        for _ in 0..left_pad {
            out.push(' ');
        }
        out.push_str(styled);
        out.push('\n');
    }
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.flush();
}

extern "C" fn noop_sigwinch(_: libc::c_int) {}

fn cmd_placeholder() -> i32 {
    render_placeholder_screen();

    unsafe {
        // Install a no-op handler for SIGWINCH before blocking it so macOS/BSD kernels do not
        // discard SIGWINCH (whose default disposition is Ignore) before sigwait() can observe it.
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = noop_sigwinch as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGWINCH, &sa, std::ptr::null_mut());

        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGWINCH);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());

        let mut sig: libc::c_int = 0;
        loop {
            if libc::sigwait(&set, &mut sig) != 0 {
                break;
            }
            if sig == libc::SIGWINCH {
                render_placeholder_screen();
            } else {
                break;
            }
        }
    }

    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(b"\x1b[?25h");
    let _ = stdout.flush();
    0
}

fn cmd_toggle_sidebar(paths: AppPaths, socket: String, session: String) -> i32 {
    let tmux = TmuxManager::new(paths, socket, session);
    tmux.toggle_sidebar();
    0
}

fn cmd_reload(paths: AppPaths, socket: String, session: String) -> i32 {
    let tmux = TmuxManager::new(paths, socket, session);
    if tmux.reload_session() {
        println!("Reloaded agyr configuration and sidebar without closing conversations.");
        0
    } else {
        println!("No active agyr session found to reload.");
        1
    }
}

fn cmd_resize_sidebar(paths: AppPaths, socket: String, session: String, delta: i32) -> i32 {
    let tmux = TmuxManager::new(paths, socket, session);
    tmux.resize_sidebar(delta);
    0
}

fn cmd_new_modal(
    paths: AppPaths,
    socket: String,
    session: String,
    preselect_project: Option<String>,
) -> i32 {
    let app_config = load_app_config(&paths);
    let (model_options, models_rx) = spawn_models_refresh(&paths, &app_config);
    let projects_map = load_projects(&paths.projects_dir());
    let mut projects: Vec<_> = projects_map
        .into_values()
        .filter(|p| p.is_registered)
        .collect();
    projects.sort_by_key(|a| a.name.to_lowercase());
    let registered_paths: HashSet<PathBuf> = projects
        .iter()
        .filter_map(|p| p.folder_path.clone())
        .collect();
    let extra_repos = list_local_repos(&paths.repos_dir, &registered_paths);
    let ui_state = load_ui_state(&paths.ui_state_path());

    let initial_model = ui_state.last_model;
    let state = crate::ui::modals::NewConversationState::with_models(
        &projects,
        &extra_repos,
        &paths.home,
        preselect_project.as_deref(),
        &initial_model,
        &ui_state.last_mode,
        model_options,
    );
    let Some(choice) = run_new_conversation_popup(state, &initial_model, models_rx) else {
        return 0;
    };

    update_ui_state(
        &paths.ui_state_path(),
        UIStatePatch {
            last_model: Some(choice.model.clone().unwrap_or_default()),
            last_mode: Some(choice.mode.clone().unwrap_or_default()),
            ..Default::default()
        },
    );

    let tmux = TmuxManager::new(paths, socket, session);
    let req = NewConvRequest {
        cwd: choice.cwd,
        project: choice.project,
        project_name: (!choice.project_name.is_empty()).then_some(choice.project_name),
        new_project: choice.new_project,
        model: choice.model,
        mode: choice.mode,
    };
    if let Err(err) = tmux.start_new_conversation(&req) {
        eprintln!("{}", err);
        return 1;
    }
    0
}

fn cmd_help_modal(paths: AppPaths) -> i32 {
    run_help_popup(paths.config_file_path());
    0
}

pub fn read_managed_active_count(paths: &AppPaths) -> usize {
    let Ok(content) = fs::read_to_string(paths.status_snapshot_path()) else {
        return 0;
    };
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&content) else {
        return 0;
    };
    data.get("managed_active_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize
}

fn cmd_quit_popup(paths: AppPaths, socket: String, session: String, client: Option<String>) -> i32 {
    let tmux = TmuxManager::new(paths, socket, session);
    if tmux.open_quit_popup_for(client.as_deref()) {
        return 0;
    }
    // Graceful degradation on tmux < 3.2 (where display-popup is unavailable):
    // bring focus to the sidebar (unhiding it first if needed) and show a hint.
    let panes = tmux.list_panes();
    if let Some(sidebar) = TmuxManager::find_sidebar_pane(&panes) {
        if !sidebar.active_in_workspace {
            let _ = tmux.toggle_sidebar();
        } else {
            tmux.focus_sidebar();
        }
    }
    tmux.display_message(
        client.as_deref(),
        "Press q in the sidebar to quit, or Ctrl+b d to detach.",
    );
    0
}

fn cmd_quit_modal(paths: AppPaths, socket: String, session: String, client: Option<String>) -> i32 {
    let tmux = TmuxManager::new(paths.clone(), socket, session);
    let open_count = tmux
        .list_panes()
        .iter()
        .filter(|p| p.role == "conv" && !p.pane_dead)
        .count();
    let active_count = read_managed_active_count(&paths).min(open_count);

    let Some(choice) = run_quit_popup(open_count, active_count) else {
        return 0;
    };

    match choice {
        QuitChoice::Detach => {
            if tmux.detach_client_target(client.as_deref()) {
                0
            } else {
                tmux.display_message(client.as_deref(), "Could not detach session.");
                1
            }
        }
        QuitChoice::QuitAll => {
            if tmux.kill_session() {
                0
            } else {
                tmux.display_message(client.as_deref(), "Could not stop agyr session.");
                1
            }
        }
    }
}

pub fn format_status_bar(paths: &AppPaths) -> String {
    let snap_path = paths.status_snapshot_path();
    let Ok(content) = fs::read_to_string(&snap_path) else {
        return "Ready".to_string();
    };
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&content) else {
        return "Ready".to_string();
    };

    let att = data
        .get("attention_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let running = data
        .get("running_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let opened = data
        .get("managed_open_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let rss_kb = data
        .get("managed_total_rss_kb")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let mut parts = Vec::with_capacity(4);
    if att > 0 {
        parts.push(format!(
            "#[bold,fg=#0d1117,bg=#f0883e] ▲ {} attention #[default]",
            att
        ));
    }
    if running > 0 {
        parts.push(format!("#[fg=#3fb950]● {} running#[default]", running));
    }
    parts.push(format!("Open: {} ({})", opened, format_ram_mb(rss_kb)));
    parts.push("#[fg=#8b949e]Alt+←/→ pane · Alt+b sidebar · Ctrl+q quit#[default]".to_string());
    parts.join(" │ ")
}

fn cmd_status_bar(paths: AppPaths) -> i32 {
    println!("{}", format_status_bar(&paths));
    0
}

fn cmd_install_hooks(paths: AppPaths) -> i32 {
    match install_hooks(&paths) {
        Ok(hooks_path) => {
            println!("Optional hooks installed in {}", hooks_path.display());
            0
        }
        Err(e) => {
            eprintln!("Failed to install hooks: {}", e);
            1
        }
    }
}

fn cmd_uninstall_hooks(paths: AppPaths) -> i32 {
    if uninstall_hooks(&paths) {
        println!("Optional agyr hooks removed.");
    } else {
        println!("No agyr hooks were installed.");
    }
    0
}

fn cmd_hooks_status(paths: AppPaths) -> i32 {
    if is_hooks_installed(&paths) {
        println!("Hooks installed: yes");
    } else {
        println!("Hooks installed: no (passive mode)");
    }
    0
}

fn cmd_hook_event(paths: AppPaths, event_type: &str) -> i32 {
    let is_tty = unsafe { libc::isatty(libc::STDIN_FILENO) != 0 };
    let mut stdin_text = String::new();
    if !is_tty {
        let _ = io::stdin().read_to_string(&mut stdin_text);
    }
    record_hook_event(event_type, &stdin_text, &paths);
    0
}

pub fn run_cli() -> i32 {
    let cli = Cli::parse();
    let paths = AppPaths::default_paths();

    match cli.command {
        None => cmd_launch(
            paths,
            cli.socket,
            cli.session,
            cli.no_update,
            cli.post_update_reload,
        ),
        Some(Commands::Sidebar) => cmd_sidebar(paths, cli.socket, cli.session),
        Some(Commands::Placeholder) => cmd_placeholder(),
        Some(Commands::ToggleSidebar) => cmd_toggle_sidebar(paths, cli.socket, cli.session),
        Some(Commands::Reload) => cmd_reload(paths, cli.socket, cli.session),
        Some(Commands::Update) => cmd_update(paths, cli.socket, cli.session),
        Some(Commands::ResizeSidebar { delta }) => {
            cmd_resize_sidebar(paths, cli.socket, cli.session, delta)
        }
        Some(Commands::NewModal { preselect_project }) => {
            cmd_new_modal(paths, cli.socket, cli.session, preselect_project)
        }
        Some(Commands::HelpModal) => cmd_help_modal(paths),
        Some(Commands::QuitPopup { client }) => {
            cmd_quit_popup(paths, cli.socket, cli.session, client)
        }
        Some(Commands::QuitModal { client }) => {
            cmd_quit_modal(paths, cli.socket, cli.session, client)
        }
        Some(Commands::StatusBar) => cmd_status_bar(paths),
        Some(Commands::InstallHooks) => cmd_install_hooks(paths),
        Some(Commands::UninstallHooks) => cmd_uninstall_hooks(paths),
        Some(Commands::HooksStatus) => cmd_hooks_status(paths),
        Some(Commands::HookEvent { event_type }) => cmd_hook_event(paths, &event_type),
    }
}
