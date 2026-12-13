//! Fast tail reader for Antigravity conversation transcript.jsonl files.

use crate::models::TranscriptSnapshot;
use crate::readers::database::parse_timestamp;
use regex::Regex;
use serde_json::{Map, Value};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

const MAX_TAIL_BYTES: u64 = 192 * 1024;

fn user_request_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>").unwrap())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn clean_user_text(raw: &str) -> String {
    let text = user_request_re()
        .captures(raw)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or(raw);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_assistant_text(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_ask_question_text(tool_calls: Option<&Value>) -> Option<String> {
    let calls = tool_calls?.as_array()?;
    for call in calls {
        let Some(obj) = call.as_object() else {
            continue;
        };
        if obj.get("name").and_then(|v| v.as_str()) != Some("ask_question") {
            continue;
        }
        let Some(args) = obj.get("args").and_then(|v| v.as_object()) else {
            return Some("Pending question".to_string());
        };
        let raw_questions = args.get("questions");
        let parsed_owned: Value;
        let questions_arr = match raw_questions {
            Some(Value::Array(arr)) => Some(arr),
            Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
                Ok(v) => {
                    parsed_owned = v;
                    parsed_owned.as_array()
                }
                Err(_) => None,
            },
            _ => None,
        };
        if let Some(arr) = questions_arr
            && let Some(q) = arr
                .first()
                .and_then(|v| v.as_object())
                .and_then(|m| m.get("question"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return Some(q.to_string());
        }
        return Some("Pending question".to_string());
    }
    None
}

fn read_tail_events(transcript_path: &Path, max_bytes: u64) -> Vec<Map<String, Value>> {
    let Ok(mut fh) = File::open(transcript_path) else {
        return Vec::new();
    };
    let Ok(meta) = fh.metadata() else {
        return Vec::new();
    };
    let size = meta.len();
    let mut drop_first = false;
    if size > max_bytes {
        if fh.seek(SeekFrom::Start(size - max_bytes)).is_err() {
            return Vec::new();
        }
        drop_first = true;
    }

    let mut buf = Vec::with_capacity((size.min(max_bytes)) as usize);
    if fh.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }

    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if drop_first {
        let _ = lines.next();
    }

    let mut events = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) {
            events.push(obj);
        }
    }
    events
}

/// Inspect the tail of transcript.jsonl to get preview text, pending questions, and errors.
pub fn read_transcript_snapshot(brain_dir: &Path, conversation_id: &str) -> TranscriptSnapshot {
    let transcript_path = brain_dir
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");

    let events = read_tail_events(&transcript_path, MAX_TAIL_BYTES);
    let Some(last_event) = events.last() else {
        return TranscriptSnapshot::default();
    };

    let last_status = last_event
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let last_time = last_event
        .get("created_at")
        .and_then(|v| v.as_str())
        .and_then(|s| parse_timestamp(Some(s)));

    let mut last_role = String::new();
    let mut last_text = String::new();
    for ev in events.iter().rev() {
        let ev_type = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let content = ev
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if ev_type == "PLANNER_RESPONSE" && !content.is_empty() {
            last_role = "Assistant".to_string();
            last_text = truncate_chars(&clean_assistant_text(content), 400);
            break;
        }
        if ev_type == "USER_INPUT" && !content.is_empty() {
            last_role = "You".to_string();
            last_text = truncate_chars(&clean_user_text(content), 400);
            break;
        }
    }

    // Detect pending ask_question
    let mut has_pending_question = false;
    let mut pending_question = String::new();
    for idx in (0..events.len()).rev() {
        let ev = &events[idx];
        let ev_type = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if ev_type == "USER_INPUT" {
            break;
        }
        if ev_type == "PLANNER_RESPONSE" {
            if let Some(q_text) = extract_ask_question_text(ev.get("tool_calls")) {
                let trailing = &events[idx + 1..];
                if trailing.is_empty() {
                    has_pending_question = true;
                    pending_question = q_text;
                } else {
                    let any_done_answer = trailing.iter().any(|t| {
                        t.get("type").and_then(|v| v.as_str()) == Some("GENERIC")
                            && t.get("status").and_then(|v| v.as_str()) == Some("DONE")
                    });
                    if !any_done_answer {
                        has_pending_question = true;
                        pending_question = q_text;
                    }
                }
            }
            break;
        }
    }

    let has_recent_error = last_status == "ERROR";
    let error_text = if has_recent_error {
        let cleaned = clean_assistant_text(
            last_event
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        );
        let truncated = truncate_chars(&cleaned, 200);
        if truncated.is_empty() {
            "Error in the last step".to_string()
        } else {
            truncated
        }
    } else {
        String::new()
    };

    TranscriptSnapshot {
        last_message_role: last_role,
        last_message_text: last_text,
        pending_question,
        has_pending_question,
        has_recent_error,
        error_text,
        last_step_status: last_status,
        last_step_time: last_time,
    }
}
