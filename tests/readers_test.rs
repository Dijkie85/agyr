//! Tests for annotations, projects, database, transcript, models discovery, and Linux/macOS process readers.

use agyr::config::{AppConfig, AppPaths, ModelOption};
use agyr::readers::annotations::{load_annotations, parse_annotation_text};
use agyr::readers::database::{
    build_fts_query, load_conversations, parse_timestamp, search_conversations_fts,
};
use agyr::readers::models_list::{
    parse_agy_models_output, refresh_models_cache_with_binary, resolve_model_options,
};
use agyr::readers::processes::{
    is_descendant_of, parse_lsof_presence_locks, parse_ps_output, scan_processes_and_ppids,
};
use agyr::readers::projects::{file_uri_to_path, list_local_repos, load_projects};
use agyr::readers::transcript::read_transcript_snapshot;
use chrono::{Datelike, Timelike};
use rusqlite::Connection;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::time::Duration;
use tempfile::tempdir;

#[test]
fn test_parse_annotation_pbtxt_fields() {
    let text = r#"title:"Fast \"quote\"\303\263" last_user_view_time:{seconds:1796579660 nanos:507000000} pinned:true marked_as_unread:false archived:false"#;
    let ann = parse_annotation_text("cid-1", text);
    assert_eq!(ann.conversation_id, "cid-1");
    assert_eq!(ann.title.as_deref(), Some("Fast \"quote\"ó"));
    assert!(ann.pinned);
    assert_eq!(ann.marked_as_unread, Some(false));
    assert!(!ann.archived);
    let view = ann.last_user_view_time.expect("view time");
    assert_eq!(view.timestamp(), 1796579660);
}

#[test]
fn test_load_annotations_dir() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("abc.pbtxt"), r#"title:"Hello" pinned:true"#).unwrap();
    let loaded = load_annotations(tmp.path());
    assert!(loaded.contains_key("abc"));
    assert_eq!(loaded["abc"].title.as_deref(), Some("Hello"));
    assert!(loaded["abc"].pinned);
}

#[test]
fn test_load_projects_both_resource_shapes() {
    let tmp = tempdir().unwrap();
    let proj_dir = tmp.path().join("projects");
    fs::create_dir_all(&proj_dir).unwrap();
    fs::write(
        proj_dir.join("p1.json"),
        json!({
            "id": "p1",
            "name": "acme-api",
            "projectResources": {
                "resources": [{"gitFolder": {"folderUri": "file:///home/user/repos/acme-api"}}]
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        proj_dir.join("p2.json"),
        json!({
            "id": "p2",
            "name": "nebula-web",
            "projectResources": {
                "resources": [{"folderUri": "file:///home/user/repos/nebula-web"}]
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        proj_dir.join("default-cli-project.json"),
        json!({"id": "default-cli-project", "name": "CLI Project", "projectResources": {}})
            .to_string(),
    )
    .unwrap();

    let projects = load_projects(&proj_dir);
    assert_eq!(projects["p1"].name, "acme-api");
    assert_eq!(
        projects["p1"].folder_path,
        Some(PathBuf::from("/home/user/repos/acme-api"))
    );
    assert!(projects["p1"].is_registered);
    assert_eq!(
        projects["p2"].folder_path,
        Some(PathBuf::from("/home/user/repos/nebula-web"))
    );
    assert!(!projects["default-cli-project"].is_registered);
}

#[test]
fn test_list_local_repos_excludes_registered() {
    let tmp = tempdir().unwrap();
    let r1 = tmp.path().join("alpha");
    let r2 = tmp.path().join("beta");
    fs::create_dir_all(&r1).unwrap();
    fs::create_dir_all(&r2).unwrap();
    fs::create_dir_all(tmp.path().join(".hidden")).unwrap();

    let mut excl = HashSet::new();
    excl.insert(r1);
    let result = list_local_repos(tmp.path(), &excl);
    assert_eq!(result, vec![r2]);
}

#[test]
fn test_file_uri_to_path_unquotes() {
    assert_eq!(
        file_uri_to_path("file:///home/user/My%20Folder"),
        Some(PathBuf::from("/home/user/My Folder"))
    );
}

#[test]
fn test_database_readonly_and_fts() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("conversation_summaries.db");
    let conn = Connection::open(&db).unwrap();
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
    conn.execute(
        "INSERT INTO conversation_summaries (
            conversation_id, title, preview, step_count, last_modified_time,
            workspace_uris, status, project_id, parent_conversation_id,
            not_fully_idle, killed, last_user_input_time
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        rusqlite::params![
            "c1",
            "Fix login",
            "Check token refresh",
            4,
            "2026-12-09 17:19:26.102388478+00:00",
            r#"["file:///home/user/repos/acme-api"]"#,
            "CASCADE_RUN_STATUS_RUNNING",
            "p1",
            "",
            1,
            0,
            "0001-01-01 00:00:00+00:00"
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversations_fts (conversation_id, title, user_body, agent_body) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params!["c1", "Fix login", "issue with stripe billing", "fix applied"],
    )
    .unwrap();
    drop(conn);

    let rows = load_conversations(&db);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].conversation_id, "c1");
    assert!(rows[0].last_modified_time.is_some());
    assert!(rows[0].last_user_input_time.is_none());
    assert!(rows[0].not_fully_idle);

    assert_eq!(
        build_fts_query("stripe-billing: test!"),
        r#""stripe"* "billing"* "test"*"#
    );
    let hits = search_conversations_fts(&db, "stripe-billing");
    assert_eq!(hits, HashSet::from(["c1".to_string()]));
}

#[test]
fn test_parse_timestamp_nanoseconds() {
    let dt = parse_timestamp(Some("2026-12-09 17:19:26.102388478+00:00")).unwrap();
    assert_eq!(dt.year(), 2026);
    assert_eq!(dt.nanosecond() / 1000, 102388);
    assert!(parse_timestamp(Some("0001-01-01 00:00:00+00:00")).is_none());
}

#[test]
fn test_transcript_detects_pending_ask_question() {
    let tmp = tempdir().unwrap();
    let log_dir = tmp
        .path()
        .join("conv-q")
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let events = [
        json!({
            "step_index": 1,
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-12-09T18:00:00Z",
            "content": "<USER_REQUEST>\nHelp me with the deploy\n</USER_REQUEST>"
        }),
        json!({
            "step_index": 2,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-12-09T18:00:05Z",
            "content": "Before proceeding I need to confirm the target environment.",
            "tool_calls": [{
                "name": "ask_question",
                "args": {
                    "questions": json!([{"question": "Deploy to staging or production?"}]).to_string()
                }
            }]
        }),
        json!({
            "step_index": 3,
            "type": "GENERIC",
            "status": "RUNNING",
            "created_at": "2026-12-09T18:00:06Z",
            "content": ""
        }),
    ];
    let body = events
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(log_dir.join("transcript.jsonl"), body).unwrap();

    let snap = read_transcript_snapshot(tmp.path(), "conv-q");
    assert!(snap.has_pending_question);
    assert_eq!(snap.pending_question, "Deploy to staging or production?");
    assert_eq!(snap.last_message_role, "Assistant");
}

#[test]
fn test_transcript_clears_ask_question_once_answered() {
    let tmp = tempdir().unwrap();
    let log_dir = tmp
        .path()
        .join("conv-done")
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let events = [
        json!({
            "step_index": 2,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-12-09T18:00:05Z",
            "content": "Question",
            "tool_calls": [{
                "name": "ask_question",
                "args": {"questions": json!([{"question": "Continue?"}]).to_string()}
            }]
        }),
        json!({
            "step_index": 3,
            "type": "GENERIC",
            "status": "DONE",
            "created_at": "2026-12-09T18:00:30Z",
            "content": "A1: Yes"
        }),
    ];
    let body = events
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(log_dir.join("transcript.jsonl"), body).unwrap();

    let snap = read_transcript_snapshot(tmp.path(), "conv-done");
    assert!(!snap.has_pending_question);
}

#[test]
fn test_is_descendant_of() {
    let ppids = HashMap::from([(100, 1), (200, 100), (300, 200), (400, 1)]);
    assert!(is_descendant_of(300, 100, &ppids));
    assert!(is_descendant_of(100, 100, &ppids));
    assert!(!is_descendant_of(400, 100, &ppids));
}

#[test]
fn test_scan_processes_and_ppids_single_pass() {
    let tmp = tempdir().unwrap();
    let proc_root = tmp.path().join("proc");
    let presence_dir = tmp.path().join("presence");
    fs::create_dir_all(&presence_dir).unwrap();
    let lock_file = presence_dir.join("conv-abc.lock");
    fs::write(&lock_file, "").unwrap();

    // Parent shell process with spaces/parens in comm
    let p100 = proc_root.join("100");
    fs::create_dir_all(&p100).unwrap();
    fs::write(p100.join("stat"), "100 (my (shell)) S 1 100 100 0 -1 0\n").unwrap();

    // Child agy process
    let p200 = proc_root.join("200");
    fs::create_dir_all(p200.join("fd")).unwrap();
    fs::write(p200.join("stat"), "200 (agy) S 100 200 100 0 -1 0\n").unwrap();
    fs::write(p200.join("status"), "Name:\tagy\nVmRSS:\t   65536 kB\n").unwrap();
    symlink(&lock_file, p200.join("fd").join("5")).unwrap();

    let (procs, ppids) = scan_processes_and_ppids(&presence_dir, &proc_root);
    assert_eq!(ppids, HashMap::from([(100, 1), (200, 100)]));
    assert_eq!(procs.len(), 1);
    assert_eq!(procs[0].pid, 200);
    assert_eq!(procs[0].ppid, 100);
    assert_eq!(procs[0].rss_kb, 65536);
    assert_eq!(procs[0].locked_conversation_ids, vec!["conv-abc"]);
    assert!(is_descendant_of(200, 100, &ppids));
}

#[test]
fn test_macos_ps_and_lsof_parsers() {
    let ps_stdout = "\
  100     1  4096 /bin/zsh
  200   100 98304 /Users/alice/.local/bin/agy
  201   100  2048 /Applications/My App.app/Contents/MacOS/My App
  300   200 65536 agy
";
    let (procs, ppids) = parse_ps_output(ps_stdout);
    assert_eq!(ppids.get(&200), Some(&100));
    assert_eq!(ppids.get(&201), Some(&100));
    assert_eq!(ppids.get(&300), Some(&200));
    assert_eq!(procs.len(), 2);
    assert_eq!(procs[0].pid, 200);
    assert_eq!(procs[0].rss_kb, 98304);
    assert_eq!(procs[1].pid, 300);
    assert_eq!(procs[1].rss_kb, 65536);
    assert!(is_descendant_of(300, 100, &ppids));

    let lsof_stdout = "\
p200
f3
n/Users/alice/.gemini/antigravity-cli/conversation_summaries.db
f4
n/Users/alice/.gemini/antigravity-cli/presence/conv-111.lock
f5
n/Users/alice/.gemini/antigravity-cli/presence/conv-111.lock
p300
f7
n/Users/alice/.gemini/antigravity-cli/presence/conv-222.lock
f8
n/tmp/unrelated.lock
";
    let locks = parse_lsof_presence_locks(
        lsof_stdout,
        "/Users/alice/.gemini/antigravity-cli/presence/",
    );
    assert_eq!(locks.get(&200), Some(&vec!["conv-111".to_string()]));
    assert_eq!(locks.get(&300), Some(&vec!["conv-222".to_string()]));
}

#[test]
fn test_parse_agy_models_output_handles_spinner_ansi_and_dedup() {
    let raw = "\r⠋ Fetching available models...\r⠙ Fetching available models...\rmodel-alpha   Model Alpha (High)\n\x1b[32mmodel-beta\x1b[0m   Model Beta\nmodel-alpha   Duplicate Alpha\n\nmodel-gamma\n";
    let parsed = parse_agy_models_output(raw);
    assert_eq!(
        parsed,
        vec![
            ModelOption {
                label: "Model Alpha (High)".to_string(),
                value: "model-alpha".to_string(),
            },
            ModelOption {
                label: "Model Beta".to_string(),
                value: "model-beta".to_string(),
            },
            ModelOption {
                label: "model-gamma".to_string(),
                value: "model-gamma".to_string(),
            },
        ]
    );
}

#[test]
fn test_resolve_and_refresh_models_cache() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths {
        home: tmp.path().to_path_buf(),
        antigravity_cli_dir: tmp.path().join("cli"),
        antigravity_config_dir: tmp.path().join("cfg"),
        cache_dir: tmp.path().join("cache"),
        repos_dir: tmp.path().join("repos"),
        user_config_dir: Some(tmp.path().join("user_cfg")),
    };

    // 1. No cache & no override -> default-only fallback + needs refresh
    let (opts, needs_refresh) = resolve_model_options(&paths, &AppConfig::default());
    assert!(needs_refresh);
    assert_eq!(opts.len(), 1);
    assert_eq!(opts[0].value, "");
    assert_eq!(opts[0].label, "Model: default");

    // 2. Refresh via fake `agy` script populates cache
    let fake_agy = tmp.path().join("fake-agy");
    fs::write(
        &fake_agy,
        "#!/bin/sh\nprintf '\\r⠋ Fetching...\\rfast-model   Fast Model\\nsmart-model  Smart Model\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let refreshed = refresh_models_cache_with_binary(
        &paths,
        fake_agy.to_str().unwrap(),
        Duration::from_secs(5),
    )
    .expect("refresh succeeded");
    assert_eq!(refreshed.len(), 3);
    assert_eq!(refreshed[1].value, "fast-model");
    assert_eq!(refreshed[1].label, "Fast Model");

    // 3. Subsequent resolve hits fresh cache (no refresh needed)
    let (cached_opts, needs_refresh2) = resolve_model_options(&paths, &AppConfig::default());
    assert!(!needs_refresh2);
    assert_eq!(cached_opts, refreshed);

    // 4. Explicit config.toml override wins over cache
    let custom_cfg = AppConfig {
        models: Some(vec![ModelOption {
            label: "Custom Model".to_string(),
            value: "custom-1".to_string(),
        }]),
        ..Default::default()
    };
    let (custom_opts, needs_refresh3) = resolve_model_options(&paths, &custom_cfg);
    assert!(!needs_refresh3);
    assert_eq!(custom_opts.len(), 2);
    assert_eq!(custom_opts[1].value, "custom-1");
}
