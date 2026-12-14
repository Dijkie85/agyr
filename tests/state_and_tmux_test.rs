//! Tests for optional hooks, state aggregation, config/state persistence, and tmux helpers.

use agyr::cli::{Cli, Commands, format_status_bar, read_managed_active_count};
use agyr::config::{
    AppPaths, DEFAULT_TMUX_SESSION, DEFAULT_TMUX_SOCKET, UIStatePatch, load_app_config,
    load_pending_meta, load_ui_state, record_pending_meta, resolve_sidebar_width, update_ui_state,
};
use agyr::hooks::{
    HOOK_KEY, install_hooks, is_hooks_installed, record_hook_event, uninstall_hooks,
};
use agyr::models::{AttentionReason, ConversationStatus, TmuxPaneInfo};
use agyr::state::StateCollector;
use agyr::tmux_manager::{
    NewConvRequest, TmuxBackend, TmuxManager, detect_pane_attention, render_tmux_config,
};
use clap::Parser;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::tempdir;

fn make_paths(tmp: &Path) -> AppPaths {
    let paths = AppPaths {
        home: tmp.to_path_buf(),
        antigravity_cli_dir: tmp.join("cli"),
        antigravity_config_dir: tmp.join("config"),
        cache_dir: tmp.join("cache"),
        repos_dir: tmp.join("repos"),
        user_config_dir: None,
    };
    for d in [
        paths.antigravity_cli_dir.clone(),
        paths.antigravity_config_dir.clone(),
        paths.projects_dir(),
        paths.annotations_dir(),
        paths.brain_dir(),
        paths.presence_dir(),
        paths.repos_dir.clone(),
    ] {
        fs::create_dir_all(d).unwrap();
    }
    paths
}

#[test]
fn test_install_and_uninstall_hooks_preserves_existing() {
    let tmp = tempdir().unwrap();
    let paths = make_paths(tmp.path());
    fs::write(
        paths.hooks_config_path(),
        json!({"my-custom-hook": {"enabled": true, "Stop": []}}).to_string(),
    )
    .unwrap();

    assert!(!is_hooks_installed(&paths));
    install_hooks(&paths).unwrap();
    assert!(is_hooks_installed(&paths));

    let data: Value =
        serde_json::from_str(&fs::read_to_string(paths.hooks_config_path()).unwrap()).unwrap();
    assert!(data.get("my-custom-hook").is_some());
    assert!(data.get(HOOK_KEY).is_some());

    assert!(uninstall_hooks(&paths));
    assert!(!is_hooks_installed(&paths));
    let remaining: Value =
        serde_json::from_str(&fs::read_to_string(paths.hooks_config_path()).unwrap()).unwrap();
    assert!(remaining.get("my-custom-hook").is_some());
    assert!(remaining.get(HOOK_KEY).is_none());
}

#[test]
fn test_install_hooks_refuses_to_overwrite_malformed_json() {
    let tmp = tempdir().unwrap();
    let paths = make_paths(tmp.path());
    let original = "{ /* user comment */ \"custom\": true, }";
    fs::write(paths.hooks_config_path(), original).unwrap();

    let err = install_hooks(&paths).expect_err("must refuse malformed hooks.json");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        fs::read_to_string(paths.hooks_config_path()).unwrap(),
        original
    );
}

#[test]
fn test_record_hook_event() {
    let tmp = tempdir().unwrap();
    let paths = make_paths(tmp.path());
    let payload = json!({
        "conversation_id": "conv-123",
        "tool_input": {"questions": [{"question": "Confirm deployment?"}]}
    })
    .to_string();
    assert!(record_hook_event("question", &payload, &paths));
    let event_file = paths.hook_events_dir().join("conv-123.json");
    assert!(event_file.is_file());
    let saved: Value = serde_json::from_str(&fs::read_to_string(event_file).unwrap()).unwrap();
    assert_eq!(saved["event"], "question");
    assert_eq!(saved["detail"], "Confirm deployment?");
}

#[test]
fn test_detect_pane_attention() {
    let (reason, detail) = detect_pane_attention(
        "Running bash command...\nPermission required: Run command?\n[Allow]  [Deny]",
    );
    assert_eq!(reason, AttentionReason::Approval);
    assert!(detail.contains("Allow") || detail.contains("Permission"));

    let (q_reason, q_detail) = detect_pane_attention(
        "Which library do you prefer?\n> 1. Option A (Recommended)\nEnter to select · ↑/↓ to navigate",
    );
    assert_eq!(q_reason, AttentionReason::Question);
    assert!(q_detail.contains("Which library do you prefer?"));

    let (none_reason, _) = detect_pane_attention("Normal assistant markdown output\nDone.");
    assert_eq!(none_reason, AttentionReason::None);
}

#[test]
fn test_state_collector_statuses_and_unread_clear() {
    let tmp = tempdir().unwrap();
    let paths = make_paths(tmp.path());
    fs::write(
        paths.projects_dir().join("p1.json"),
        json!({
            "id": "p1",
            "name": "acme-api",
            "projectResources": {
                "resources": [{"gitFolder": {"folderUri": format!("file://{}/repos/acme-api", tmp.path().display())}}]
            }
        })
        .to_string(),
    )
    .unwrap();

    let conn = Connection::open(paths.db_path()).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE conversation_summaries (
            conversation_id text PRIMARY KEY,
            title text NOT NULL DEFAULT "",
            preview text NOT NULL DEFAULT "",
            step_count integer NOT NULL DEFAULT 0,
            last_modified_time datetime NOT NULL,
            workspace_uris text NOT NULL,
            status text NOT NULL DEFAULT "",
            source text NOT NULL DEFAULT "",
            project_id text NOT NULL DEFAULT "",
            agent_name text NOT NULL DEFAULT "",
            parent_conversation_id text NOT NULL DEFAULT "",
            nesting_depth integer NOT NULL DEFAULT 0,
            battle_id text NOT NULL DEFAULT "",
            winning_conversation_id text NOT NULL DEFAULT "",
            not_fully_idle numeric NOT NULL DEFAULT false,
            killed numeric NOT NULL DEFAULT false,
            last_user_input_time datetime NOT NULL,
            last_user_input_step_index integer NOT NULL DEFAULT -1,
            app_data_dir text NOT NULL DEFAULT "",
            raw_summary blob,
            group_id text NOT NULL DEFAULT ""
        );
        "#,
    )
    .unwrap();
    let rows = [
        (
            "c-run",
            "Running task",
            "Working...",
            5,
            "2026-12-09 18:00:00+00:00",
            r#"["file:///tmp/a"]"#,
            "CASCADE_RUN_STATUS_RUNNING",
            "p1",
            "",
            1,
            0,
            "2026-12-09 17:59:00+00:00",
        ),
        (
            "c-unread",
            "Finished unread",
            "Done",
            3,
            "2026-12-09 18:00:00+00:00",
            r#"["file:///tmp/a"]"#,
            "CASCADE_RUN_STATUS_IDLE",
            "p1",
            "",
            0,
            0,
            "2026-12-09 17:55:00+00:00",
        ),
        (
            "c-sub",
            "Subagent",
            "Child",
            2,
            "2026-12-09 18:01:00+00:00",
            r#"["file:///tmp/a"]"#,
            "CASCADE_RUN_STATUS_IDLE",
            "p1",
            "c-run",
            0,
            0,
            "2026-12-09 18:00:00+00:00",
        ),
    ];
    for r in rows {
        conn.execute(
            "INSERT INTO conversation_summaries (
                conversation_id, title, preview, step_count, last_modified_time,
                workspace_uris, status, project_id, parent_conversation_id,
                not_fully_idle, killed, last_user_input_time
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            rusqlite::params![r.0, r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8, r.9, r.10, r.11],
        )
        .unwrap();
    }
    drop(conn);

    fs::write(
        paths.annotations_dir().join("c-unread.pbtxt"),
        r#"title:"Finished unread" last_user_view_time:{seconds:1700000000 nanos:0} pinned:true"#,
    )
    .unwrap();

    let collector = StateCollector::new(paths.clone(), None);
    let snap = collector.collect(None);
    let by_id: HashMap<_, _> = snap
        .conversations
        .iter()
        .map(|c| (c.conversation_id.as_str(), c))
        .collect();

    assert_eq!(by_id["c-run"].status, ConversationStatus::Running);
    assert_eq!(by_id["c-unread"].status, ConversationStatus::Unread);
    assert!(by_id["c-unread"].pinned);
    assert!(by_id["c-sub"].is_subagent);
    assert_eq!(snap.running_count, 1);

    // Status bar reflects snapshot
    let bar = format_status_bar(&paths);
    assert!(bar.contains("● 1 running"));
    assert!(bar.contains("Open: 0 (0 MB)"));
    assert!(bar.contains("Ctrl+q quit"));

    // Marking viewed clears unread immediately
    collector.mark_viewed("c-unread");
    let snap2 = collector.collect(None);
    let by_id2: HashMap<_, _> = snap2
        .conversations
        .iter()
        .map(|c| (c.conversation_id.as_str(), c))
        .collect();
    assert_eq!(by_id2["c-unread"].status, ConversationStatus::Idle);
}

#[test]
fn test_tmux_config_contains_keybindings_and_kitty_hyperlinks() {
    assert_eq!(DEFAULT_TMUX_SOCKET, "agyr");
    let cfg = render_tmux_config(
        "/usr/local/bin/agyr",
        DEFAULT_TMUX_SOCKET,
        DEFAULT_TMUX_SESSION,
    );
    assert!(cfg.contains("set -g focus-follows-mouse on"));
    assert!(cfg.contains("M-Left select-pane -L"));
    assert!(cfg.contains("M-Right select-pane -R"));
    assert!(cfg.contains("set -g status-right-length 125"));
    assert!(cfg.contains(r#"M-b run-shell "/usr/local/bin/agyr toggle-sidebar""#));
    assert!(cfg.contains(r#"M-[ run-shell "/usr/local/bin/agyr resize-sidebar -5""#));
    assert!(cfg.contains(r#"M-] run-shell "/usr/local/bin/agyr resize-sidebar 5""#));
    assert!(cfg.contains(
        r##"C-q run-shell -b "/usr/local/bin/agyr quit-popup --client '#{client_tty}'""##
    ));
    assert!(cfg.contains(r#"client-attached 'run-shell "/usr/local/bin/agyr resize-sidebar 0"'"#));
    assert!(cfg.contains(r#"client-resized 'run-shell "/usr/local/bin/agyr resize-sidebar 0"'"#));
    assert!(cfg.contains("xterm-kitty:hyperlinks"));
}

#[test]
fn test_cli_parses_quit_commands_and_reads_managed_active_count() {
    let cli = Cli::try_parse_from([
        "agyr",
        "--socket",
        "custom",
        "--session",
        "dev",
        "quit-modal",
        "--client",
        "/dev/pts/3",
    ])
    .unwrap();
    assert_eq!(cli.socket, "custom");
    assert_eq!(cli.session, "dev");
    assert!(matches!(
        cli.command,
        Some(Commands::QuitModal {
            client: Some(ref c)
        }) if c == "/dev/pts/3"
    ));

    let cli_popup = Cli::try_parse_from([
        "agyr",
        "--socket",
        "custom",
        "--session",
        "dev",
        "quit-popup",
        "--client",
        "/dev/pts/7",
    ])
    .unwrap();
    assert!(matches!(
        cli_popup.command,
        Some(Commands::QuitPopup {
            client: Some(ref c)
        }) if c == "/dev/pts/7"
    ));

    let tmp = tempdir().unwrap();
    let paths = make_paths(tmp.path());
    assert_eq!(read_managed_active_count(&paths), 0);

    fs::create_dir_all(paths.status_snapshot_path().parent().unwrap()).unwrap();
    fs::write(paths.status_snapshot_path(), "not json").unwrap();
    assert_eq!(read_managed_active_count(&paths), 0);

    fs::write(
        paths.status_snapshot_path(),
        r#"{"managed_open_count":3,"managed_active_count":2}"#,
    )
    .unwrap();
    assert_eq!(read_managed_active_count(&paths), 2);
}

#[test]
fn test_cli_parses_negative_resize_and_flags() {
    let cli = Cli::try_parse_from([
        "agyr",
        "--socket",
        "custom",
        "--session",
        "dev",
        "resize-sidebar",
        "-5",
    ])
    .unwrap();
    assert_eq!(cli.socket, "custom");
    assert_eq!(cli.session, "dev");
    assert!(matches!(
        cli.command,
        Some(Commands::ResizeSidebar { delta: -5 })
    ));
}

#[test]
fn test_app_config_toml_loading_and_clamping() {
    let tmp = tempdir().unwrap();
    let paths = make_paths(tmp.path());
    let cfg_path = paths.config_file_path();
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        &cfg_path,
        "poll_interval_seconds = 0.05\nsidebar_width_percent = 90\nanimations_enabled = false\nanimation_fps = 99\nnotifications_enabled = false\nrepos_dir = \"~/custom-repos\"\n",
    )
    .unwrap();

    let cfg = load_app_config(&paths);
    assert_eq!(cfg.poll_interval_seconds, 0.3);
    assert_eq!(cfg.sidebar_width_percent, 45);
    assert!(!cfg.animations_enabled);
    assert_eq!(cfg.animation_fps, 20.0);
    assert!(!cfg.notifications_enabled);
    assert_eq!(cfg.repos_dir, Some(tmp.path().join("custom-repos")));

    // Malformed TOML safely falls back to defaults
    fs::write(&cfg_path, "not valid = [toml").unwrap();
    let fallback = load_app_config(&paths);
    assert_eq!(fallback.sidebar_width_percent, 20);
    assert!(fallback.animations_enabled);
}

#[test]
fn test_ui_state_persistence_and_partial_update() {
    let tmp = tempdir().unwrap();
    let paths = make_paths(tmp.path());
    update_ui_state(
        &paths.ui_state_path(),
        UIStatePatch {
            sidebar_width_percent: Some(Some(25)),
            group_mode: Some("status".to_string()),
            ..Default::default()
        },
    );
    update_ui_state(
        &paths.ui_state_path(),
        UIStatePatch {
            show_preview: Some(false),
            last_model: Some("pro".to_string()),
            ..Default::default()
        },
    );

    let loaded = load_ui_state(&paths.ui_state_path());
    assert_eq!(loaded.sidebar_width_percent, Some(25));
    assert_eq!(loaded.group_mode, "status");
    assert!(!loaded.show_preview);
    assert_eq!(loaded.last_model, "pro");
    assert_eq!(resolve_sidebar_width(&paths, None), 25);
}

struct PendingFakeTmux;

impl TmuxBackend for PendingFakeTmux {
    fn list_panes(&self) -> Vec<TmuxPaneInfo> {
        vec![TmuxPaneInfo {
            pane_id: "%9".to_string(),
            window_id: "@1".to_string(),
            window_name: "workspace".to_string(),
            pane_pid: 0,
            role: "conv".to_string(),
            conv_id: "pending:abc123".to_string(),
            active_in_workspace: true,
            pane_dead: false,
        }]
    }
    fn capture_pane_tail(&self, _pane_id: &str, _lines: usize) -> String {
        String::new()
    }
    fn update_pane_conv_id(&self, _pane_id: &str, _real_conv_id: &str) {}
    fn open_or_switch_conversation(&self, _c: &str, _cwd: Option<&Path>) -> Result<String, String> {
        Ok(String::new())
    }
    fn start_new_conversation(&self, _req: &NewConvRequest) -> Result<(String, String), String> {
        Ok((String::new(), String::new()))
    }
    fn close_conversation_pane(&self, _c: &str) -> bool {
        false
    }
    fn close_all_conversation_panes(&self) -> usize {
        0
    }
    fn get_client_ttys(&self) -> Vec<String> {
        Vec::new()
    }
    fn open_new_conversation_popup(&self, _p: Option<&str>) -> bool {
        false
    }
    fn open_help_popup(&self) -> bool {
        false
    }
    fn supports_popups(&self) -> bool {
        false
    }
}

#[test]
fn test_state_collector_caches_and_prunes_and_pending_meta() {
    let tmp = tempdir().unwrap();
    let paths = make_paths(tmp.path());
    fs::write(
        paths.projects_dir().join("p1.json"),
        json!({"id": "p1", "name": "acme-api"}).to_string(),
    )
    .unwrap();
    let ann_file = paths.annotations_dir().join("c1.pbtxt");
    fs::write(&ann_file, r#"title:"First" pinned:true"#).unwrap();

    record_pending_meta(
        &paths.pending_meta_path(),
        "pending:abc123",
        "p1",
        "acme-api",
        &tmp.path().join("repos").join("acme-api"),
    );
    record_pending_meta(
        &paths.pending_meta_path(),
        "pending:stale999",
        "p1",
        "acme-api",
        tmp.path(),
    );

    let collector = StateCollector::new(paths.clone(), Some(Arc::new(PendingFakeTmux)));
    let snap1 = collector.collect(None);
    assert_eq!(snap1.conversations.len(), 1);
    assert_eq!(snap1.conversations[0].project_name, "acme-api");
    assert_eq!(snap1.conversations[0].project_id, "p1");
    let meta = load_pending_meta(&paths.pending_meta_path());
    assert_eq!(meta.len(), 1);
    assert!(meta.contains_key("pending:abc123"));

    assert_eq!(collector.annotations_cache_len(), 1);
    fs::remove_file(&ann_file).unwrap();
    collector.collect(None);
    assert_eq!(collector.annotations_cache_len(), 0);
}

#[test]
fn test_live_isolated_tmux_swap_and_toggle() {
    let tmp = tempdir().unwrap();
    let paths = make_paths(tmp.path());
    let suffix = tmp
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .replace('.', "-");
    let socket = format!("agyr-rs-test-{}", suffix);
    let tmux = TmuxManager::new(paths.clone(), socket, "test".to_string());

    struct KillOnDrop<'a>(&'a TmuxManager);
    impl Drop for KillOnDrop<'_> {
        fn drop(&mut self) {
            let _ = self.0.run(&["kill-server"]);
        }
    }
    let _cleanup = KillOnDrop(&tmux);

    let conf = tmux.ensure_tmux_config().unwrap();
    let conf_str = conf.to_string_lossy().into_owned();
    let res = tmux
        .run(&[
            "-f",
            &conf_str,
            "new-session",
            "-d",
            "-x",
            "200",
            "-y",
            "40",
            "-s",
            "test",
            "-n",
            "workspace",
            "sleep 60",
        ])
        .unwrap();
    assert!(res.status.success());

    let sidebar_id = String::from_utf8_lossy(
        &tmux
            .run(&[
                "display-message",
                "-p",
                "-t",
                "test:workspace.0",
                "#{pane_id}",
            ])
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    tmux.run(&[
        "set-option",
        "-p",
        "-t",
        &sidebar_id,
        "@agy_role",
        "sidebar",
    ]);

    let ph_id = String::from_utf8_lossy(
        &tmux
            .run(&[
                "split-window",
                "-h",
                "-l",
                "70%",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                "test:workspace",
                "sleep 60",
            ])
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    tmux.run(&["set-option", "-p", "-t", &ph_id, "@agy_role", "placeholder"]);

    // Spawn two background panes and swap atomically
    let p1 = tmux
        .spawn_hidden_window("bg-1", tmp.path(), "sleep 60")
        .unwrap();
    tmux.run(&["set-option", "-p", "-t", &p1, "@agy_role", "conv"]);
    tmux.run(&["set-option", "-p", "-t", &p1, "@agy_conv_id", "conv-1"]);
    tmux.swap_into_right_slot(&p1, &tmux.list_panes());

    let p2 = tmux
        .spawn_hidden_window("bg-2", tmp.path(), "sleep 60")
        .unwrap();
    tmux.run(&["set-option", "-p", "-t", &p2, "@agy_role", "conv"]);
    tmux.run(&["set-option", "-p", "-t", &p2, "@agy_conv_id", "conv-2"]);
    tmux.swap_into_right_slot(&p2, &tmux.list_panes());

    let panes = tmux.list_panes();
    let by_cid: HashMap<_, _> = panes
        .iter()
        .filter(|p| p.role == "conv")
        .map(|p| (p.conv_id.as_str(), p))
        .collect();
    assert!(by_cid["conv-2"].active_in_workspace);
    assert!(!by_cid["conv-1"].active_in_workspace);

    // Toggle sidebar off and back on
    assert!(tmux.toggle_sidebar());
    let panes_hidden = tmux.list_panes();
    let sidebar_hidden = panes_hidden.iter().find(|p| p.role == "sidebar").unwrap();
    assert!(!sidebar_hidden.active_in_workspace);

    assert!(tmux.toggle_sidebar());
    let panes_shown = tmux.list_panes();
    let sidebar_shown = panes_shown.iter().find(|p| p.role == "sidebar").unwrap();
    assert!(sidebar_shown.active_in_workspace);

    // resize_sidebar(0) enforces default 20% (40 cols of 200) without clobbering ui_state
    assert_eq!(tmux.resize_sidebar(0), 20);
    assert_eq!(
        load_ui_state(&paths.ui_state_path()).sidebar_width_percent,
        None
    );
    let sb_width: i32 = String::from_utf8_lossy(
        &tmux
            .run(&["display-message", "-p", "-t", &sidebar_id, "#{pane_width}"])
            .unwrap()
            .stdout,
    )
    .trim()
    .parse()
    .unwrap();
    assert_eq!(sb_width, 40);

    // Resize sidebar persists and clamps to [15, 45]
    assert_eq!(tmux.resize_sidebar(10), 30);
    assert_eq!(
        load_ui_state(&paths.ui_state_path()).sidebar_width_percent,
        Some(30)
    );
    assert_eq!(tmux.resize_sidebar(-50), 15);
    assert_eq!(
        load_ui_state(&paths.ui_state_path()).sidebar_width_percent,
        Some(15)
    );

    // Reloading config on existing session succeeds
    tmux.ensure_session().unwrap();
    assert!(tmux.has_session());

    // Close active conv-2 -> conv-1 takes right slot
    assert!(tmux.close_conversation_pane("conv-2"));
    let panes_after = tmux.list_panes();
    let remaining: Vec<_> = panes_after.iter().filter(|p| p.role == "conv").collect();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].conv_id, "conv-1");
    assert!(remaining[0].active_in_workspace);

    // Spawn another conversation and test close_all_conversation_panes
    let p3 = tmux
        .spawn_hidden_window("bg-3", tmp.path(), "sleep 60")
        .unwrap();
    tmux.run(&["set-option", "-p", "-t", &p3, "@agy_role", "conv"]);
    tmux.run(&["set-option", "-p", "-t", &p3, "@agy_conv_id", "conv-3"]);
    tmux.swap_into_right_slot(&p3, &tmux.list_panes());

    let closed_count = tmux.close_all_conversation_panes();
    assert_eq!(closed_count, 2);
    let panes_final = tmux.list_panes();
    assert!(panes_final.iter().all(|p| p.role != "conv"));
    let ph_final = panes_final
        .iter()
        .find(|p| p.role == "placeholder")
        .unwrap();
    assert!(ph_final.active_in_workspace);

    // Killing the sidebar pane directly and calling recreate_sidebar_pane_with_cmd recreates it hermetically
    let sb = panes_final.iter().find(|p| p.role == "sidebar").unwrap();
    tmux.run(&["kill-pane", "-t", &sb.pane_id]);
    assert!(tmux.list_panes().iter().all(|p| p.role != "sidebar"));
    assert!(tmux.recreate_sidebar_pane_with_cmd("sleep 60"));
    let panes_recovered = tmux.list_panes();
    let sb_recovered = panes_recovered.iter().find(|p| p.role == "sidebar");
    assert!(sb_recovered.is_some());
    assert!(sb_recovered.unwrap().active_in_workspace);

    // kill_session cleanly tears down the isolated agyr session
    assert!(tmux.kill_session());
    assert!(!tmux.has_session());
}
