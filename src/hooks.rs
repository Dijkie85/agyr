//! Optional official Antigravity hooks management (install/uninstall/event handler).

use crate::config::{AppPaths, atomic_write_json, atomic_write_string};
use chrono::Utc;
use serde_json::{Map, Value, json};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const HOOK_KEY: &str = "agyr-monitor";

/// Locate an executable by name in PATH.
pub fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn resolve_hook_command(event_type: &str) -> String {
    if let Ok(exe) = env::current_exe()
        && exe
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "agyr")
    {
        return format!("{} hook-event {}", exe.display(), event_type);
    }
    if let Some(exe) = find_in_path("agyr") {
        return format!("{} hook-event {}", exe.display(), event_type);
    }
    format!("agyr hook-event {}", event_type)
}

/// Build the Antigravity hooks.json entry using the official schema.
pub fn build_hook_definition() -> Value {
    json!({
        "enabled": true,
        "SessionStart": [
            {
                "type": "command",
                "command": resolve_hook_command("session_start"),
                "timeout": 5
            }
        ],
        "PreToolUse": [
            {
                "matcher": "ask_question",
                "hooks": [
                    {
                        "type": "command",
                        "command": resolve_hook_command("question"),
                        "timeout": 5
                    }
                ]
            }
        ],
        "PostToolUse": [
            {
                "matcher": "ask_question",
                "hooks": [
                    {
                        "type": "command",
                        "command": resolve_hook_command("running"),
                        "timeout": 5
                    }
                ]
            }
        ],
        "Stop": [
            {
                "type": "command",
                "command": resolve_hook_command("stop"),
                "timeout": 5
            }
        ]
    })
}

/// Return true if the optional agyr hook entry is present and enabled.
pub fn is_hooks_installed(paths: &AppPaths) -> bool {
    let hooks_path = paths.hooks_config_path();
    if !hooks_path.is_file() {
        return false;
    }
    let Ok(content) = fs::read_to_string(&hooks_path) else {
        return false;
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&content) else {
        return false;
    };
    match map.get(HOOK_KEY) {
        Some(Value::Object(entry)) => entry.get("enabled").and_then(|v| v.as_bool()) != Some(false),
        _ => false,
    }
}

/// Install or update the optional agyr hook in ~/.gemini/config/hooks.json.
pub fn install_hooks(paths: &AppPaths) -> std::io::Result<PathBuf> {
    let hooks_path = paths.hooks_config_path();
    if let Some(parent) = hooks_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(paths.hook_events_dir())?;

    let mut data: Map<String, Value> = if hooks_path.is_file() {
        let content = fs::read_to_string(&hooks_path)?;
        if content.trim().is_empty() {
            Map::new()
        } else {
            let parsed: Value = serde_json::from_str(&content).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "existing {} is not valid JSON ({}); refusing to overwrite",
                        hooks_path.display(),
                        e
                    ),
                )
            })?;
            parsed.as_object().cloned().ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "existing {} must be a JSON object; refusing to overwrite",
                        hooks_path.display()
                    ),
                )
            })?
        }
    } else {
        Map::new()
    };

    data.insert(HOOK_KEY.to_string(), build_hook_definition());
    atomic_write_json(&hooks_path, &Value::Object(data))?;
    Ok(hooks_path)
}

/// Remove only the agyr entry from ~/.gemini/config/hooks.json.
pub fn uninstall_hooks(paths: &AppPaths) -> bool {
    let hooks_path = paths.hooks_config_path();
    if !hooks_path.is_file() {
        return false;
    }
    let Ok(content) = fs::read_to_string(&hooks_path) else {
        return false;
    };
    let Ok(Value::Object(mut data)) = serde_json::from_str::<Value>(&content) else {
        return false;
    };
    if data.remove(HOOK_KEY).is_none() {
        return false;
    }

    if data.is_empty() {
        let _ = fs::remove_file(&hooks_path);
    } else {
        let _ = atomic_write_json(&hooks_path, &Value::Object(data));
    }
    true
}

fn extract_question_detail(payload: &Map<String, Value>) -> String {
    let raw_tool_input = payload
        .get("tool_input")
        .or_else(|| payload.get("arguments"))
        .or_else(|| payload.get("args"));

    let owned_tool_input: Value;
    let tool_input_obj = match raw_tool_input {
        Some(Value::Object(m)) => m,
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(v) => {
                owned_tool_input = v;
                match owned_tool_input.as_object() {
                    Some(m) => m,
                    None => return String::new(),
                }
            }
            Err(_) => return String::new(),
        },
        _ => return String::new(),
    };

    let raw_questions = tool_input_obj.get("questions");
    let owned_questions: Value;
    let questions_arr = match raw_questions {
        Some(Value::Array(arr)) => arr,
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(v) => {
                owned_questions = v;
                match owned_questions.as_array() {
                    Some(arr) => arr,
                    None => return String::new(),
                }
            }
            Err(_) => return String::new(),
        },
        _ => return String::new(),
    };

    questions_arr
        .first()
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("question"))
        .and_then(|q| q.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Persist an incoming hook event into ~/.cache/agyr/hook_events/<conv_id>.json.
pub fn record_hook_event(event_type: &str, stdin_text: &str, paths: &AppPaths) -> bool {
    let payload: Map<String, Value> = if !stdin_text.trim().is_empty() {
        serde_json::from_str::<Value>(stdin_text)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    } else {
        Map::new()
    };

    let conv_id = payload
        .get("conversation_id")
        .or_else(|| payload.get("conversationId"))
        .or_else(|| payload.get("session_id"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            env::var("ANTIGRAVITY_CONVERSATION_ID")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    let Some(conv_id) = conv_id else {
        return false;
    };

    // Guard against path traversal in conv_id
    if conv_id.contains('/') || conv_id.contains('\\') || conv_id == "." || conv_id == ".." {
        return false;
    }

    let detail = if event_type == "question" {
        extract_question_detail(&payload)
    } else {
        String::new()
    };

    let target: PathBuf = paths.hook_events_dir().join(format!("{}.json", conv_id));
    let record = json!({
        "conversation_id": conv_id,
        "event": event_type,
        "detail": detail,
        "timestamp": Utc::now().to_rfc3339(),
    });
    match serde_json::to_string(&record) {
        Ok(serialized) => atomic_write_string(Path::new(&target), &serialized).is_ok(),
        Err(_) => false,
    }
}
