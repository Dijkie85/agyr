//! Reader for optional local hook state files emitted by Antigravity hooks.

use crate::models::HookEventState;
use crate::readers::database::parse_timestamp;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Parse a single local hook event JSON file.
pub fn parse_hook_event_file(json_file: &Path) -> Option<HookEventState> {
    let content = fs::read_to_string(json_file).ok()?;
    let raw: Value = serde_json::from_str(&content).ok()?;
    let obj = raw.as_object()?;

    let fallback_stem = json_file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let conv_id = obj
        .get("conversation_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_stem)
        .trim()
        .to_string();

    let event = obj
        .get("event")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let ts_str = obj.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
    let timestamp = parse_timestamp(Some(ts_str))?;

    if conv_id.is_empty() || event.is_empty() {
        return None;
    }

    let detail = obj
        .get("detail")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    Some(HookEventState {
        conversation_id: conv_id,
        event,
        detail,
        timestamp,
    })
}

/// Load latest per-conversation hook events from local cache.
pub fn load_hook_events(hook_events_dir: &Path) -> HashMap<String, HookEventState> {
    let mut result = HashMap::new();
    let Ok(entries) = fs::read_dir(hook_events_dir) else {
        return result;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Some(ev) = parse_hook_event_file(&path) {
            result.insert(ev.conversation_id.clone(), ev);
        }
    }
    result
}
