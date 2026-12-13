//! Read-only SQLite reader for Antigravity's conversation_summaries.db.

use crate::models::RawConversation;
use chrono::{DateTime, NaiveDateTime, Utc};
use regex::Regex;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

fn fts_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\w+").unwrap())
}

/// Parse RFC3339 / SQLite datetime strings including nanosecond precision.
pub fn parse_timestamp(value: Option<&str>) -> Option<DateTime<Utc>> {
    let raw = value?.trim();
    if raw.is_empty() || raw.starts_with("0001-01-01") {
        return None;
    }

    let normalized = if let Some(idx) = raw.find(' ') {
        let mut s = String::with_capacity(raw.len());
        s.push_str(&raw[..idx]);
        s.push('T');
        s.push_str(&raw[idx + 1..]);
        s
    } else {
        raw.to_string()
    };

    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(dt.with_timezone(&Utc));
    }

    // Handle timezone offsets without colon or naive timestamps
    if let Ok(dt) = DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f%#z") {
        return Some(dt.with_timezone(&Utc));
    }

    if let Ok(naive) = NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(naive.and_utc());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S") {
        return Some(naive.and_utc());
    }
    None
}

fn parse_workspace_uris(raw: Option<&str>) -> Vec<String> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    if let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(text) {
        return arr
            .into_iter()
            .filter_map(|v| match v {
                serde_json::Value::String(s) if !s.is_empty() => Some(s),
                _ => None,
            })
            .collect();
    }
    vec![text.to_string()]
}

fn value_as_bool(val: ValueRef<'_>) -> bool {
    match val {
        ValueRef::Null => false,
        ValueRef::Integer(i) => i != 0,
        ValueRef::Real(f) => f != 0.0,
        ValueRef::Text(b) => {
            let s = String::from_utf8_lossy(b).trim().to_ascii_lowercase();
            matches!(s.as_str(), "1" | "true" | "t" | "yes")
        }
        ValueRef::Blob(b) => !b.is_empty(),
    }
}

fn value_as_string(val: ValueRef<'_>) -> String {
    match val {
        ValueRef::Null => String::new(),
        ValueRef::Text(b) => String::from_utf8_lossy(b).into_owned(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Blob(b) => String::from_utf8_lossy(b).into_owned(),
    }
}

fn open_readonly(db_path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(1000))?;
    Ok(conn)
}

/// Read all conversation summaries from SQLite in strictly read-only mode.
pub fn load_conversations(db_path: &Path) -> Vec<RawConversation> {
    if !db_path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = open_readonly(db_path) else {
        return Vec::new();
    };

    let sql = "
        SELECT
            conversation_id,
            title,
            preview,
            step_count,
            last_modified_time,
            last_user_input_time,
            workspace_uris,
            status,
            project_id,
            parent_conversation_id,
            not_fully_idle,
            killed,
            group_id
        FROM conversation_summaries
        ORDER BY last_modified_time DESC
    ";

    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };

    let rows = match stmt.query_map([], |row| {
        let conv_id = value_as_string(row.get_ref(0)?);
        let title = value_as_string(row.get_ref(1)?).trim().to_string();
        let preview = value_as_string(row.get_ref(2)?).trim().to_string();
        let step_count = match row.get_ref(3)? {
            ValueRef::Integer(i) => i,
            ValueRef::Real(f) => f as i64,
            ValueRef::Text(b) => String::from_utf8_lossy(b).trim().parse().unwrap_or(0),
            _ => 0,
        };
        let lmt_str = value_as_string(row.get_ref(4)?);
        let luit_str = value_as_string(row.get_ref(5)?);
        let ws_str = value_as_string(row.get_ref(6)?);
        let db_status = value_as_string(row.get_ref(7)?).trim().to_string();
        let project_id = value_as_string(row.get_ref(8)?).trim().to_string();
        let parent_conversation_id = value_as_string(row.get_ref(9)?).trim().to_string();
        let not_fully_idle = value_as_bool(row.get_ref(10)?);
        let killed = value_as_bool(row.get_ref(11)?);
        let group_id = value_as_string(row.get_ref(12)?).trim().to_string();

        Ok(RawConversation {
            conversation_id: conv_id,
            title,
            preview,
            step_count,
            last_modified_time: parse_timestamp(Some(&lmt_str)),
            last_user_input_time: parse_timestamp(Some(&luit_str)),
            workspace_uris: parse_workspace_uris(Some(&ws_str)),
            db_status,
            project_id,
            parent_conversation_id,
            not_fully_idle,
            killed,
            group_id,
        })
    }) {
        Ok(iter) => iter,
        Err(_) => return Vec::new(),
    };

    rows.flatten().collect()
}

/// Convert raw user search text into a safe FTS5 prefix MATCH expression.
pub fn build_fts_query(user_query: &str) -> String {
    let tokens: Vec<String> = fts_token_re()
        .find_iter(user_query)
        .map(|m| format!("\"{}\"*", m.as_str()))
        .collect();
    tokens.join(" ")
}

/// Search conversation content using the read-only FTS5 index.
pub fn search_conversations_fts(db_path: &Path, user_query: &str) -> HashSet<String> {
    let match_expr = build_fts_query(user_query);
    if match_expr.is_empty() || !db_path.is_file() {
        return HashSet::new();
    }
    let Ok(conn) = open_readonly(db_path) else {
        return HashSet::new();
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT conversation_id FROM conversations_fts WHERE conversations_fts MATCH ?1 LIMIT 200",
    ) else {
        return HashSet::new();
    };
    let Ok(rows) = stmt.query_map([match_expr], |row| Ok(value_as_string(row.get_ref(0)?))) else {
        return HashSet::new();
    };
    rows.flatten().collect()
}
