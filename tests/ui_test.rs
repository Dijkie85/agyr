//! Ratatui TestBackend UI tests for SidebarApp, modals, visual colors, and feature parity.

use agyr::config::{
    AppConfig, AppPaths, ModelOption, UIStatePatch, load_ui_state, update_ui_state,
};
use agyr::models::{DashboardSnapshot, GroupMode, ProjectInfo, TmuxPaneInfo};
use agyr::tmux_manager::{NewConvRequest, TmuxBackend};
use agyr::ui::app::{ActiveModal, ListRow, SidebarApp};
use agyr::ui::modals::{HelpState, ModalAction, NewConversationState, fuzzy_score};
use agyr::ui::theme::{
    BG_ATT_HL_FOCUSED, BG_ATT_HL_UNFOCUSED, BG_HL_FOCUSED, BG_HL_UNFOCUSED, BG_HOVER,
    FG_BLUE_LIGHT, FG_ORANGE_LIGHT, render_shimmer_title,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use rusqlite::Connection;
use serde_json::json;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl_key(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn seed_fixture(tmp: &Path) -> AppPaths {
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
    fs::create_dir_all(paths.repos_dir.join("extra-repo")).unwrap();
    fs::create_dir_all(paths.repos_dir.join("acme-api")).unwrap();

    fs::write(
        paths.projects_dir().join("p1.json"),
        json!({
            "id": "p1",
            "name": "acme-api",
            "projectResources": {
                "resources": [{"gitFolder": {"folderUri": format!("file://{}/acme-api", paths.repos_dir.display())}}]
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
        CREATE VIRTUAL TABLE conversations_fts USING fts5(
            conversation_id UNINDEXED, title, user_body, agent_body
        );
        "#,
    )
    .unwrap();

    let ws = format!(r#"["file://{}/acme-api"]"#, paths.repos_dir.display());
    let rows = [
        (
            "c-att",
            "Deploy to production",
            "Confirm deploy",
            4,
            "2026-12-09 18:10:00+00:00",
            ws.as_str(),
            "CASCADE_RUN_STATUS_RUNNING",
            "p1",
            "",
            1,
            0,
            "2026-12-09 18:09:00+00:00",
        ),
        (
            "c-idle",
            "Refactor CSS styles",
            "CSS updates",
            2,
            "2026-12-09 17:00:00+00:00",
            ws.as_str(),
            "CASCADE_RUN_STATUS_IDLE",
            "p1",
            "",
            0,
            0,
            "2026-12-09 16:59:00+00:00",
        ),
        (
            "c-sub",
            "Internal research",
            "Subagent",
            1,
            "2026-12-09 17:05:00+00:00",
            ws.as_str(),
            "CASCADE_RUN_STATUS_IDLE",
            "p1",
            "c-idle",
            0,
            0,
            "2026-12-09 17:04:00+00:00",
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
    conn.execute(
        "INSERT INTO conversations_fts (conversation_id, title, user_body, agent_body) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params!["c-idle", "Refactor CSS styles", "secret_fts_keyword", "ok"],
    )
    .unwrap();
    drop(conn);

    // Pending ask_question on c-att
    let tdir = paths
        .brain_dir()
        .join("c-att")
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&tdir).unwrap();
    fs::write(
        tdir.join("transcript.jsonl"),
        json!({
            "step_index": 2,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-12-09T18:10:00Z",
            "content": "Needs confirmation",
            "tool_calls": [{
                "name": "ask_question",
                "args": {"questions": json!([{"question": "Approve deployment?"}]).to_string()}
            }]
        })
        .to_string()
            + "\n",
    )
    .unwrap();

    paths
}

fn render_to_buffer(app: &mut SidebarApp, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    terminal.backend().buffer().clone()
}

fn buffer_row_text(buf: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buf.area.width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<Vec<_>>()
        .join("")
}

#[test]
fn test_fuzzy_score_ranking() {
    assert!(fuzzy_score("acm", "acme-api").is_some());
    assert!(fuzzy_score("acme", "acme-api").unwrap() > fuzzy_score("api", "acme-api").unwrap());
    assert!(fuzzy_score("xyz", "acme-api").is_none());
}

#[test]
fn test_sidebar_grouping_search_and_modals() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let mut app = SidebarApp::new(paths, None, None, Some(60.0), Some(false), 0.0);
    app.refresh_state_sync(true);

    let conv_ids: Vec<&str> = app
        .rows
        .iter()
        .filter_map(|r| match r {
            ListRow::Conversation { item, .. } => Some(item.conversation_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(conv_ids, vec!["c-att", "c-idle"]);
    assert_eq!(app.snapshot.attention_count, 1);

    // Toggle grouping Project -> Status
    app.handle_key(key(KeyCode::Char('g')));
    assert_eq!(app.group_mode, GroupMode::Status);
    let first_header = app.rows.iter().find_map(|r| match r {
        ListRow::GroupHeader { group_key, .. } => Some(group_key.as_str()),
        _ => None,
    });
    assert_eq!(first_header, Some("status:attention"));

    // Toggle subagents on
    app.handle_key(key(KeyCode::Char('s')));
    let conv_count = app
        .rows
        .iter()
        .filter(|r| matches!(r, ListRow::Conversation { .. }))
        .count();
    assert_eq!(conv_count, 3);

    // Toggle full-text search and search for FTS-only keyword
    app.handle_key(ctrl_key('f'));
    app.handle_key(key(KeyCode::Char('/')));
    for ch in "secret_fts_keyword".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    let filtered_ids: Vec<&str> = app
        .rows
        .iter()
        .filter_map(|r| match r {
            ListRow::Conversation { item, .. } => Some(item.conversation_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(filtered_ids, vec!["c-idle"]);

    // Clear search with Escape and open New Conversation modal with Shift+N
    // (because cursor is on a project conversation, lowercase 'n' launches directly in that project)
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::Char('N')));
    assert!(matches!(
        app.active_modal,
        Some(ActiveModal::NewConversation(_))
    ));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.active_modal.is_none());
}

struct RecordingNewConvTmux {
    started: Mutex<Vec<NewConvRequest>>,
}

impl TmuxBackend for RecordingNewConvTmux {
    fn list_panes(&self) -> Vec<TmuxPaneInfo> {
        Vec::new()
    }
    fn capture_pane_tail(&self, _pane_id: &str, _lines: usize) -> String {
        String::new()
    }
    fn update_pane_conv_id(&self, _pane_id: &str, _real_conv_id: &str) {}
    fn open_or_switch_conversation(&self, _c: &str, _cwd: Option<&Path>) -> Result<String, String> {
        Ok(String::new())
    }
    fn start_new_conversation(&self, req: &NewConvRequest) -> Result<(String, String), String> {
        self.started.lock().unwrap().push(req.clone());
        Ok(("%42".to_string(), "pending:1234567890".to_string()))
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
fn test_new_conversation_direct_on_project_and_modal_outside_project() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());

    // Add an outside-of-project conversation
    let conn = Connection::open(paths.db_path()).unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries (
            conversation_id, title, preview, step_count, last_modified_time,
            workspace_uris, status, project_id, parent_conversation_id,
            not_fully_idle, killed, last_user_input_time
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        rusqlite::params![
            "c-outside",
            "Ad-hoc chat",
            "No project",
            1,
            "2026-12-09 16:00:00+00:00",
            "[]",
            "CASCADE_RUN_STATUS_IDLE",
            "outside-of-project",
            "",
            0,
            0,
            "2026-12-09 15:59:00+00:00"
        ],
    )
    .unwrap();
    drop(conn);

    let recorder = Arc::new(RecordingNewConvTmux {
        started: Mutex::new(Vec::new()),
    });
    let mut app = SidebarApp::new(
        paths.clone(),
        Some(recorder.clone()),
        None,
        Some(60.0),
        Some(false),
        0.0,
    );
    app.refresh_state_sync(true);

    // 1. Cursor on a project conversation (c-idle in p1/acme-api) -> 'n' opens directly with defaults
    let idle_idx = app
        .rows
        .iter()
        .position(
            |r| matches!(r, ListRow::Conversation { item, .. } if item.conversation_id == "c-idle"),
        )
        .unwrap();
    app.set_cursor_index(idle_idx);
    app.handle_key(key(KeyCode::Char('n')));
    assert!(app.active_modal.is_none());
    {
        let calls = recorder.started.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].project.as_deref(), Some("p1"));
        assert_eq!(calls[0].project_name.as_deref(), Some("acme-api"));
        assert_eq!(calls[0].cwd, paths.repos_dir.join("acme-api"));
        assert_eq!(calls[0].model, None);
        assert_eq!(calls[0].mode, None);
    }

    // 2. Cursor on project group header (proj:p1) -> 'n' opens directly too
    let proj_hdr_idx = app
        .rows
        .iter()
        .position(|r| matches!(r, ListRow::GroupHeader { group_key, .. } if group_key == "proj:p1"))
        .unwrap();
    app.set_cursor_index(proj_hdr_idx);
    app.handle_key(key(KeyCode::Char('n')));
    assert!(app.active_modal.is_none());
    assert_eq!(recorder.started.lock().unwrap().len(), 2);

    // 3. Cursor on outside-of-project conversation -> 'n' opens modal selector
    let out_idx = app
        .rows
        .iter()
        .position(|r| matches!(r, ListRow::Conversation { item, .. } if item.conversation_id == "c-outside"))
        .unwrap();
    app.set_cursor_index(out_idx);
    app.handle_key(key(KeyCode::Char('n')));
    assert!(matches!(
        app.active_modal,
        Some(ActiveModal::NewConversation(_))
    ));
    assert_eq!(recorder.started.lock().unwrap().len(), 2);
    app.handle_key(key(KeyCode::Esc));
    assert!(app.active_modal.is_none());

    // 4. Cursor on top:attention header (non-project group) -> 'n' opens modal selector
    let att_hdr_idx = app
        .rows
        .iter()
        .position(
            |r| matches!(r, ListRow::GroupHeader { group_key, .. } if group_key == "top:attention"),
        )
        .unwrap();
    app.set_cursor_index(att_hdr_idx);
    app.handle_key(key(KeyCode::Char('n')));
    assert!(matches!(
        app.active_modal,
        Some(ActiveModal::NewConversation(_))
    ));
    app.handle_key(key(KeyCode::Esc));

    // 5. Cursor on project conversation -> Shift+N still opens modal selector
    app.set_cursor_index(idle_idx);
    app.handle_key(key(KeyCode::Char('N')));
    assert!(matches!(
        app.active_modal,
        Some(ActiveModal::NewConversation(_))
    ));
}

#[test]
fn test_unpin_all_and_toggle_pinned_section() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    fs::write(
        paths.annotations_dir().join("c-idle.pbtxt"),
        r#"title:"Refactor CSS styles" pinned:true"#,
    )
    .unwrap();

    let mut app = SidebarApp::new(paths, None, None, Some(60.0), Some(false), 0.0);
    app.refresh_state_sync(true);

    let header_keys = |a: &SidebarApp| -> Vec<String> {
        a.rows
            .iter()
            .filter_map(|r| match r {
                ListRow::GroupHeader { group_key, .. } => Some(group_key.clone()),
                _ => None,
            })
            .collect()
    };

    assert!(header_keys(&app).contains(&"top:pinned".to_string()));

    // Toggle pinned section off with 'f' -> moves back under project
    app.handle_key(key(KeyCode::Char('f')));
    let hdrs = header_keys(&app);
    assert!(!hdrs.contains(&"top:pinned".to_string()));
    assert!(hdrs.contains(&"proj:p1".to_string()));

    // Toggle back on and unpin all with Shift+U -> confirm modal -> Tab to confirm -> Enter
    app.handle_key(key(KeyCode::Char('f')));
    app.handle_key(key(KeyCode::Char('U')));
    assert!(matches!(app.active_modal, Some(ActiveModal::Confirm(_))));
    app.handle_key(key(KeyCode::Tab)); // Focus Confirm
    app.handle_key(key(KeyCode::Enter));
    assert!(app.active_modal.is_none());
    assert!(!header_keys(&app).contains(&"top:pinned".to_string()));
    assert!(app.snapshot.conversations.iter().all(|c| !c.pinned));
}

struct FakeOpenTmux {
    panes: Mutex<Vec<TmuxPaneInfo>>,
    closed_all_called: Mutex<bool>,
}

impl TmuxBackend for FakeOpenTmux {
    fn list_panes(&self) -> Vec<TmuxPaneInfo> {
        self.panes.lock().unwrap().clone()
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
        *self.closed_all_called.lock().unwrap() = true;
        let mut p = self.panes.lock().unwrap();
        let n = p.len();
        p.clear();
        n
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
fn test_close_all_open_shortcut_triggers_confirmation() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let fake_tmux = Arc::new(FakeOpenTmux {
        panes: Mutex::new(vec![
            TmuxPaneInfo {
                pane_id: "%2".to_string(),
                window_id: "@1".to_string(),
                window_name: "workspace".to_string(),
                pane_pid: 0,
                role: "conv".to_string(),
                conv_id: "c-idle".to_string(),
                active_in_workspace: true,
                pane_dead: false,
            },
            TmuxPaneInfo {
                pane_id: "%3".to_string(),
                window_id: "@2".to_string(),
                window_name: "bg-att".to_string(),
                pane_pid: 0,
                role: "conv".to_string(),
                conv_id: "c-att".to_string(),
                active_in_workspace: false,
                pane_dead: false,
            },
        ]),
        closed_all_called: Mutex::new(false),
    });

    let mut app = SidebarApp::new(
        paths,
        Some(fake_tmux.clone()),
        None,
        Some(60.0),
        Some(false),
        0.0,
    );
    app.refresh_state_sync(true);
    assert_eq!(app.snapshot.managed_open_count, 2);

    app.handle_key(key(KeyCode::Char('X')));
    assert!(matches!(app.active_modal, Some(ActiveModal::Confirm(_))));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Enter));
    assert!(*fake_tmux.closed_all_called.lock().unwrap());
    assert_eq!(app.snapshot.managed_open_count, 0);
}

#[test]
fn test_render_shimmer_title_handles_brackets_across_all_frames() {
    let tricky_titles = [
        "Review endpoint [/admin] new",
        "[P0] Fix arr[0] & [link](url)",
        "[/][/][",
    ];
    for title in tricky_titles {
        let mut distinct_styles = HashSet::new();
        for f in 0..(title.chars().count() * 2 + 20) {
            let spans = render_shimmer_title(title, f, false);
            let joined: String = spans.iter().map(|s| s.content.as_ref()).collect();
            assert_eq!(joined, title);
            let sig: Vec<_> = spans
                .iter()
                .map(|s| (s.content.len(), format!("{:?}", s.style)))
                .collect();
            distinct_styles.insert(sig);
        }
        assert!(distinct_styles.len() > 1);
    }
}

#[test]
fn test_running_animation_with_brackets_and_right_pinned_badges() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let conn = Connection::open(paths.db_path()).unwrap();
    let ws = format!(r#"["file://{}/acme-api"]"#, paths.repos_dir.display());
    conn.execute(
        "INSERT INTO conversation_summaries (
            conversation_id, title, preview, step_count, last_modified_time,
            workspace_uris, status, project_id, parent_conversation_id,
            not_fully_idle, killed, last_user_input_time
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        rusqlite::params![
            "c-run",
            "Review endpoint [/admin] and [P0] long database migration",
            "Running steps...",
            7,
            "2026-12-09 18:12:00+00:00",
            ws,
            "CASCADE_RUN_STATUS_RUNNING",
            "p1",
            "",
            1,
            0,
            "2026-12-09 18:11:00+00:00"
        ],
    )
    .unwrap();
    drop(conn);
    fs::write(paths.annotations_dir().join("c-run.pbtxt"), "pinned:true").unwrap();

    let cfg = AppConfig {
        animations_enabled: true,
        animation_fps: 10.0,
        ..Default::default()
    };
    let mut app = SidebarApp::new(paths, None, Some(cfg), Some(60.0), Some(false), 0.0);
    app.refresh_state_sync(true);

    let buf = render_to_buffer(&mut app, 36, 30);
    // Right-pinned ★ badge must be visible even on a 36-col sidebar with a very long title
    let all_text: String = (0..30).map(|y| buffer_row_text(&buf, y)).collect();
    assert!(all_text.contains('★'));

    // Tick animation across full shimmer sweep without crashing
    for _ in 0..45 {
        app.tick_animation();
        let _ = render_to_buffer(&mut app, 36, 30);
    }
    assert!(app.spinner_frame == 45);
}

#[test]
fn test_sidebar_view_changes_preserve_popup_model_and_stale_snapshots_ignored() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let mut app = SidebarApp::new(paths.clone(), None, None, Some(60.0), Some(false), 0.0);
    app.refresh_state_sync(true);

    // Simulate external popup saving last_model / last_mode
    update_ui_state(
        &paths.ui_state_path(),
        UIStatePatch {
            last_model: Some("pro".to_string()),
            last_mode: Some("plan".to_string()),
            ..Default::default()
        },
    );

    // Toggle sidebar controls -> must NOT overwrite popup's last_model / last_mode
    app.handle_key(key(KeyCode::Char('g')));
    app.handle_key(key(KeyCode::Char('p')));
    app.handle_key(key(KeyCode::Char('f')));

    let persisted = load_ui_state(&paths.ui_state_path());
    assert_eq!(persisted.last_model, "pro");
    assert_eq!(persisted.last_mode, "plan");

    // Stale out-of-order snapshot (<= applied_seq) must be discarded
    let current_count = app.snapshot.conversations.len();
    let applied = app.applied_seq;
    app.apply_collected_snapshot(applied, DashboardSnapshot::default(), None, "", false);
    app.apply_collected_snapshot(applied - 1, DashboardSnapshot::default(), None, "", false);
    assert_eq!(app.snapshot.conversations.len(), current_count);

    // Slower in-flight snapshot still applies even if a newer poll seq was emitted later
    let slow_seq = app.snapshot_seq + 1;
    app.snapshot_seq = slow_seq + 1;
    app.apply_collected_snapshot(slow_seq, DashboardSnapshot::default(), None, "", false);
    assert_eq!(app.applied_seq, slow_seq);
    assert_eq!(app.snapshot.conversations.len(), 0);
}

#[test]
fn test_ui_state_persisted_and_restored_on_restart() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    {
        let mut app1 = SidebarApp::new(paths.clone(), None, None, Some(60.0), Some(false), 0.0);
        app1.refresh_state_sync(true);
        app1.handle_key(key(KeyCode::Char('g')));
        app1.handle_key(key(KeyCode::Char('p')));
        app1.handle_key(key(KeyCode::Char('f')));
        app1.handle_key(key(KeyCode::Char('s')));
    }

    let mut app2 = SidebarApp::new(paths, None, None, Some(60.0), Some(false), 0.0);
    app2.refresh_state_sync(true);
    assert_eq!(app2.group_mode, GroupMode::Status);
    assert!(!app2.show_preview);
    assert!(!app2.show_pinned_section);
    assert!(app2.show_subagents);
}

#[test]
fn test_preview_header_summary_adaptive_height_vim_and_help() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let mut app = SidebarApp::new(paths, None, None, Some(60.0), Some(false), 0.0);
    app.refresh_state_sync(true);

    // Adaptive preview height
    assert_eq!(SidebarApp::adaptive_preview_height(20), 4);
    assert_eq!(SidebarApp::adaptive_preview_height(28), 6);
    assert_eq!(SidebarApp::adaptive_preview_height(40), 8);

    // Move up to first GroupHeader with vim 'k'
    app.set_cursor_index(1);
    app.handle_key(key(KeyCode::Char('k')));
    assert_eq!(app.cursor_index, 0);
    assert!(matches!(app.rows[0], ListRow::GroupHeader { .. }));

    let buf = render_to_buffer(&mut app, 40, 20);
    let rendered: String = (0..20).map(|y| buffer_row_text(&buf, y)).collect();
    assert!(rendered.contains("conversation") || rendered.contains("conversations"));

    // Move down with vim 'j'
    app.handle_key(key(KeyCode::Char('j')));
    assert_eq!(app.cursor_index, 1);

    // Open HelpModal with '?' and close with Escape
    app.handle_key(key(KeyCode::Char('?')));
    assert!(matches!(app.active_modal, Some(ActiveModal::Help(_))));
    let _ = render_to_buffer(&mut app, 40, 20);
    app.handle_key(key(KeyCode::Esc));
    assert!(app.active_modal.is_none());
}

#[test]
fn test_popup_states_for_new_conversation_and_help() {
    let tmp = tempdir().unwrap();
    let projects = vec![ProjectInfo {
        id: "p1".to_string(),
        name: "acme-api".to_string(),
        folder_path: Some(tmp.path().join("acme-api")),
        is_registered: true,
    }];
    let custom_models: Vec<ModelOption> = (0..18)
        .map(|i| ModelOption {
            label: format!("Model {}", i),
            value: format!("model-{}", i),
        })
        .collect();
    let mut new_st = NewConversationState::with_models(
        &projects,
        &[],
        tmp.path(),
        Some("p1"),
        "model-12",
        "plan",
        custom_models,
    );
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| new_st.render_popup(f, f.area())).unwrap();

    let action = new_st.handle_key(key(KeyCode::Enter), false);
    let ModalAction::Dismiss(Some(choice)) = action else {
        panic!("expected confirmed choice");
    };
    assert_eq!(choice.project.as_deref(), Some("p1"));
    assert_eq!(choice.project_name, "acme-api");
    assert_eq!(choice.model.as_deref(), Some("model-12"));
    assert_eq!(choice.mode.as_deref(), Some("plan"));

    let mut help_st = HelpState::new(tmp.path().join("config.toml"));
    terminal
        .draw(|f| help_st.render_popup(f, f.area()))
        .unwrap();
    assert!(matches!(
        help_st.handle_key(key(KeyCode::Esc)),
        ModalAction::Dismiss(None)
    ));
}

#[test]
fn test_cursor_highlight_applies_full_row_background_color_and_hover() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let mut app = SidebarApp::new(paths, None, None, Some(60.0), Some(false), 0.0);
    app.refresh_state_sync(true);

    // 1. Highlight normal conversation row (c-idle) with focus -> #1d4ed8 across full row + ▌ #93c5fd
    let idle_idx = app
        .rows
        .iter()
        .position(
            |r| matches!(r, ListRow::Conversation { item, .. } if item.conversation_id == "c-idle"),
        )
        .unwrap();
    app.set_cursor_index(idle_idx);
    let buf = render_to_buffer(&mut app, 42, 28);
    let idle_y = (0..28)
        .find(|&y| buffer_row_text(&buf, y).contains("Refactor CSS styles"))
        .unwrap();
    assert_eq!(buf[(0, idle_y)].symbol(), "▌");
    assert_eq!(buf[(0, idle_y)].fg, FG_BLUE_LIGHT);
    assert_eq!(buf[(0, idle_y)].bg, BG_HL_FOCUSED);
    assert_eq!(buf[(10, idle_y)].bg, BG_HL_FOCUSED);
    assert_eq!(buf[(41, idle_y)].bg, BG_HL_FOCUSED);

    // Unfocused terminal -> #1a3a6c
    app.terminal_focused = false;
    let buf_unfocused = render_to_buffer(&mut app, 42, 28);
    assert_eq!(buf_unfocused[(10, idle_y)].bg, BG_HL_UNFOCUSED);
    app.terminal_focused = true;

    // 2. Highlight attention conversation row (c-att) -> #9a3412 + ▌ #fdba74
    let att_idx = app
        .rows
        .iter()
        .position(
            |r| matches!(r, ListRow::Conversation { item, .. } if item.conversation_id == "c-att"),
        )
        .unwrap();
    app.set_cursor_index(att_idx);
    let buf_att = render_to_buffer(&mut app, 42, 28);
    let att_y = (0..28)
        .find(|&y| buffer_row_text(&buf_att, y).contains("Deploy to production"))
        .unwrap();
    assert_eq!(buf_att[(0, att_y)].symbol(), "▌");
    assert_eq!(buf_att[(0, att_y)].fg, FG_ORANGE_LIGHT);
    assert_eq!(buf_att[(10, att_y)].bg, BG_ATT_HL_FOCUSED);
    assert_eq!(buf_att[(41, att_y)].bg, BG_ATT_HL_FOCUSED);

    // Unfocused attention -> #6e3112
    app.terminal_focused = false;
    let buf_att_unf = render_to_buffer(&mut app, 42, 28);
    assert_eq!(buf_att_unf[(10, att_y)].bg, BG_ATT_HL_UNFOCUSED);
    app.terminal_focused = true;

    // 3. Highlight normal project header -> #1d4ed8
    let proj_idx = app
        .rows
        .iter()
        .position(|r| matches!(r, ListRow::GroupHeader { group_key, .. } if group_key.starts_with("proj:")))
        .unwrap();
    app.set_cursor_index(proj_idx);
    let buf_proj = render_to_buffer(&mut app, 42, 28);
    let proj_y = (0..28)
        .find(|&y| buffer_row_text(&buf_proj, y).contains("▾ acme-api"))
        .unwrap();
    assert_eq!(buf_proj[(10, proj_y)].bg, BG_HL_FOCUSED);

    // 4. Mouse hover on non-highlighted row -> #162235
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: 10,
        row: idle_y,
        modifiers: KeyModifiers::NONE,
    });
    let buf_hover = render_to_buffer(&mut app, 42, 28);
    assert_eq!(buf_hover[(10, idle_y)].bg, BG_HOVER);

    // 5. Mouse click on scope button toggles fulltext
    assert!(!app.fulltext_search);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 38,
        row: 1,
        modifiers: KeyModifiers::NONE,
    });
    assert!(app.fulltext_search);
}

#[test]
fn test_ctrl_c_and_modified_keys_ignored_in_sidebar_list() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let mut app = SidebarApp::new(paths, None, None, Some(60.0), Some(false), 0.0);
    app.refresh_state_sync(true);

    // Ctrl+C must NOT emit SideEffect::Quit
    app.handle_key(ctrl_key('c'));
    assert!(app.pending_effects.is_empty());

    // Ctrl+N, Alt+N, Ctrl+G must NOT open modal or toggle grouping
    let initial_mode = app.group_mode;
    app.handle_key(ctrl_key('n'));
    app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::ALT));
    app.handle_key(ctrl_key('g'));
    app.handle_key(ctrl_key('x'));
    assert!(app.active_modal.is_none());
    assert_eq!(app.group_mode, initial_mode);
}

#[test]
fn test_small_terminal_sizes_never_panic_sidebar_or_modals() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let mut app = SidebarApp::new(paths.clone(), None, None, Some(60.0), Some(false), 0.0);
    app.refresh_state_sync(true);

    let sizes: &[(u16, u16)] = &[
        (1, 1),
        (4, 6),
        (12, 7),
        (20, 8),
        (24, 9),
        (30, 10),
        (30, 11),
        (34, 14),
        (40, 18),
        (80, 14),
        (80, 16),
        (80, 24),
    ];

    for &(w, h) in sizes {
        let _ = render_to_buffer(&mut app, w, h);
    }

    // Confirm modal at tiny sizes
    app.handle_key(key(KeyCode::Char('?')));
    for &(w, h) in sizes {
        let _ = render_to_buffer(&mut app, w, h);
    }
    app.handle_key(key(KeyCode::Esc));

    // Narrow NewConversationModal at tiny sizes
    app.handle_key(key(KeyCode::Char('N')));
    for &(w, h) in sizes {
        let _ = render_to_buffer(&mut app, w, h);
    }
    app.handle_key(key(KeyCode::Esc));

    // Standalone popups at tiny & short heights (e.g. 24-row terminal -> 14-18 row popup)
    let projects = vec![ProjectInfo {
        id: "p1".to_string(),
        name: "acme-api".to_string(),
        folder_path: Some(tmp.path().join("acme-api")),
        is_registered: true,
    }];
    let mut new_st = NewConversationState::new(&projects, &[], tmp.path(), Some("p1"), "", "");
    let mut help_st = HelpState::new(tmp.path().join("config.toml"));
    for &(w, h) in sizes {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| new_st.render_popup(f, f.area())).unwrap();
        terminal
            .draw(|f| help_st.render_popup(f, f.area()))
            .unwrap();
    }
}

#[test]
fn test_search_input_scrolls_horizontally_for_long_query() {
    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let mut app = SidebarApp::new(paths, None, None, Some(60.0), Some(false), 0.0);
    app.refresh_state_sync(true);

    app.handle_key(key(KeyCode::Char('/')));
    let long_query = "very_long_search_query_exceeding_sidebar_width_FINAL";
    for ch in long_query.chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    let buf = render_to_buffer(&mut app, 32, 24);
    let search_line = buffer_row_text(&buf, 1);
    assert!(
        search_line.contains("FINAL"),
        "expected scrolled search input to keep tail visible, got: {:?}",
        search_line
    );
}

#[test]
fn test_model_dropdown_border_clicks_and_live_refresh_preservation() {
    let tmp = tempdir().unwrap();
    let projects = vec![ProjectInfo {
        id: "p1".to_string(),
        name: "acme-api".to_string(),
        folder_path: Some(tmp.path().join("acme-api")),
        is_registered: true,
    }];
    let initial_models = vec![
        ModelOption {
            label: "Model A".to_string(),
            value: "model-a".to_string(),
        },
        ModelOption {
            label: "Model B".to_string(),
            value: "model-b".to_string(),
        },
    ];
    let mut st = NewConversationState::with_models(
        &projects,
        &[],
        tmp.path(),
        Some("p1"),
        "model-b",
        "",
        initial_models,
    );
    assert_eq!(st.model_idx, 2);

    // User explicitly switches to Model: default (index 0) -> live refresh must NOT revert to model-b
    st.focus = agyr::ui::modals::NewConvFocus::ModelSelect;
    st.handle_key(key(KeyCode::Right), false); // wraps from 2 -> 0
    assert_eq!(st.model_idx, 0);
    assert!(st.user_touched_model);

    let refreshed_models: Vec<ModelOption> = (0..18)
        .map(|i| ModelOption {
            label: format!("Model {}", i),
            value: format!("model-{}", i),
        })
        .collect();
    st.set_model_options(refreshed_models.clone(), "model-b");
    assert_eq!(st.model_idx, 0, "explicit default choice must be preserved");

    // Open dropdown, highlight model-5, and trigger live refresh inserting a new item at top
    st.handle_key(key(KeyCode::Enter), false);
    assert_eq!(st.dropdown, agyr::ui::modals::OpenDropdown::Model);
    for _ in 0..6 {
        st.handle_key(key(KeyCode::Down), false);
    }
    assert_eq!(st.model_options[st.dropdown_cursor].value, "model-5");

    let mut shifted = vec![ModelOption {
        label: "New Top Model".to_string(),
        value: "model-top".to_string(),
    }];
    shifted.extend(refreshed_models);
    st.set_model_options(shifted, "model-b");
    assert_eq!(
        st.model_options[st.dropdown_cursor].value, "model-5",
        "live refresh must preserve highlighted dropdown entry"
    );

    // Render popup with open dropdown and click top/bottom borders -> must close dropdown without changing model_idx
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| st.render_popup(f, f.area())).unwrap();

    // Clicking on row 0 (top edge of terminal/dropdown area) closes dropdown without changing selection
    st.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 5,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(st.dropdown, agyr::ui::modals::OpenDropdown::None);
    assert_eq!(st.model_idx, 0);
}

#[test]
fn test_quit_modal_navigation_shortcuts_and_mouse() {
    use agyr::ui::modals::{ModalAction, QuitChoice, QuitFocus, QuitModalState};

    let mut st = QuitModalState::new(3, 2);
    assert_eq!(st.focus, QuitFocus::Detach);

    // Pressing 'q' does NOT close sessions (protects against accidental double-tap 'q')
    assert_eq!(
        st.handle_key(key(KeyCode::Char('q'))),
        ModalAction::Continue
    );
    assert_eq!(st.focus, QuitFocus::Detach);

    // Pressing 'd' immediately detaches
    assert_eq!(
        st.handle_key(key(KeyCode::Char('d'))),
        ModalAction::Dismiss(Some(QuitChoice::Detach))
    );

    // Pressing Ctrl+q or Esc cancels safely
    assert_eq!(
        st.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        ModalAction::Dismiss(None)
    );
    assert_eq!(st.handle_key(key(KeyCode::Esc)), ModalAction::Dismiss(None));

    // Cycling focus forward & backward
    assert_eq!(st.handle_key(key(KeyCode::Down)), ModalAction::Continue);
    assert_eq!(st.focus, QuitFocus::QuitAll);
    assert_eq!(
        st.handle_key(key(KeyCode::Enter)),
        ModalAction::Dismiss(Some(QuitChoice::QuitAll))
    );

    assert_eq!(st.handle_key(key(KeyCode::Tab)), ModalAction::Continue);
    assert_eq!(st.focus, QuitFocus::Cancel);
    assert_eq!(
        st.handle_key(key(KeyCode::Enter)),
        ModalAction::Dismiss(None)
    );

    assert_eq!(st.handle_key(key(KeyCode::Up)), ModalAction::Continue);
    assert_eq!(st.focus, QuitFocus::QuitAll);
    assert_eq!(st.handle_key(key(KeyCode::Up)), ModalAction::Continue);
    assert_eq!(st.focus, QuitFocus::Detach);

    // Render popup (56x15) and verify summary text & mouse click targets
    let backend = TestBackend::new(56, 15);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| st.render_popup(f, f.area())).unwrap();
    let buf = terminal.backend().buffer().clone();
    let all_text: String = (0..15)
        .map(|y| buffer_row_text(&buf, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all_text.contains("3 open conversations (2 active)."),
        "expected active count summary, got:\n{}",
        all_text
    );
    assert!(all_text.contains("Detach (keep running)"));
    assert!(all_text.contains("Quit & close all"));
    assert!(all_text.contains("Cancel"));

    let find_row = |needle: &str| -> u16 {
        (0..15)
            .find(|&y| buffer_row_text(&buf, y).contains(needle))
            .unwrap_or_else(|| panic!("row containing {:?} not found in:\n{}", needle, all_text))
    };

    let detach_row = find_row("Detach (keep running)");
    let quit_row = find_row("Quit & close all");
    let cancel_row = find_row("Cancel");

    assert_eq!(
        st.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 28,
            row: detach_row,
            modifiers: KeyModifiers::NONE,
        }),
        ModalAction::Dismiss(Some(QuitChoice::Detach))
    );
    assert_eq!(
        st.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 28,
            row: quit_row,
            modifiers: KeyModifiers::NONE,
        }),
        ModalAction::Dismiss(Some(QuitChoice::QuitAll))
    );
    assert_eq!(
        st.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 28,
            row: cancel_row,
            modifiers: KeyModifiers::NONE,
        }),
        ModalAction::Dismiss(None)
    );

    // Zero-open narrow modal renders cleanly
    let mut empty_st = QuitModalState::new(0, 0);
    let backend_narrow = TestBackend::new(28, 20);
    let mut term_narrow = Terminal::new(backend_narrow).unwrap();
    term_narrow
        .draw(|f| empty_st.render_narrow_modal(f, f.area()))
        .unwrap();
    let buf_narrow = term_narrow.backend().buffer().clone();
    let narrow_text: String = (0..20)
        .map(|y| buffer_row_text(&buf_narrow, y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(narrow_text.contains("Quit agyr"));
    assert!(narrow_text.contains("No open conversations"));
}

struct RecordingQuitTmux {
    supports_popups: bool,
    detach_calls: Mutex<usize>,
    kill_calls: Mutex<usize>,
}

impl TmuxBackend for RecordingQuitTmux {
    fn list_panes(&self) -> Vec<TmuxPaneInfo> {
        Vec::new()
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
        if self.supports_popups {
            vec!["/dev/pts/1".to_string()]
        } else {
            Vec::new()
        }
    }
    fn open_new_conversation_popup(&self, _p: Option<&str>) -> bool {
        false
    }
    fn open_help_popup(&self) -> bool {
        false
    }
    fn detach_client(&self) -> bool {
        *self.detach_calls.lock().unwrap() += 1;
        true
    }
    fn kill_session(&self) -> bool {
        *self.kill_calls.lock().unwrap() += 1;
        true
    }
    fn supports_popups(&self) -> bool {
        self.supports_popups
    }
}

#[test]
fn test_sidebar_quit_hotkeys_detach_and_kill_and_search_safety() {
    use agyr::ui::app::{PopupKind, SideEffect};

    let tmp = tempdir().unwrap();
    let paths = seed_fixture(tmp.path());
    let fake_tmux = Arc::new(RecordingQuitTmux {
        supports_popups: false,
        detach_calls: Mutex::new(0),
        kill_calls: Mutex::new(0),
    });

    let mut app = SidebarApp::new(
        paths.clone(),
        Some(fake_tmux.clone()),
        None,
        Some(60.0),
        Some(false),
        0.0,
    );
    app.refresh_state_sync(true);

    // Typing 'q' in search input must type into search, NOT open quit modal
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('q')));
    assert!(app.active_modal.is_none());
    assert_eq!(app.search_query, "q");

    // Pressing Ctrl+q even while search is focused opens quit modal
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    assert!(matches!(app.active_modal, Some(ActiveModal::Quit(_))));

    // Pressing Enter confirms default Detach
    app.handle_key(key(KeyCode::Enter));
    assert!(app.active_modal.is_none());
    assert_eq!(*fake_tmux.detach_calls.lock().unwrap(), 1);
    assert_eq!(*fake_tmux.kill_calls.lock().unwrap(), 0);

    // Exit search, press 'q' in list -> select QuitAll -> calls kill_session
    app.handle_key(key(KeyCode::Esc));
    assert!(app.search_query.is_empty());
    app.handle_key(key(KeyCode::Char('q')));
    assert!(matches!(app.active_modal, Some(ActiveModal::Quit(_))));
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Enter));
    assert!(app.active_modal.is_none());
    assert_eq!(*fake_tmux.detach_calls.lock().unwrap(), 1);
    assert_eq!(*fake_tmux.kill_calls.lock().unwrap(), 1);

    // When tmux popups are supported, 'q' queues SideEffect::OpenPopup { kind: PopupKind::Quit }
    let popup_tmux = Arc::new(RecordingQuitTmux {
        supports_popups: true,
        detach_calls: Mutex::new(0),
        kill_calls: Mutex::new(0),
    });
    let mut popup_app =
        SidebarApp::new(paths, Some(popup_tmux), None, Some(60.0), Some(false), 0.0);
    popup_app.refresh_state_sync(true);
    popup_app.handle_key(key(KeyCode::Char('q')));
    assert!(popup_app.active_modal.is_none());
    assert!(popup_app.pending_effects.iter().any(|e| matches!(
        e,
        SideEffect::OpenPopup {
            kind: PopupKind::Quit,
            ..
        }
    )));
}
