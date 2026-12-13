//! Parser for ~/.gemini/antigravity-cli/annotations/*.pbtxt files.

use crate::models::AnnotationInfo;
use chrono::DateTime;
use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

fn title_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"title\s*:\s*"((?:[^"\\]|\\.)*)""#).unwrap())
}

fn pinned_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bpinned\s*:\s*(true|false)\b").unwrap())
}

fn archived_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\barchived\s*:\s*(true|false)\b").unwrap())
}

fn unread_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bmarked_as_unread\s*:\s*(true|false)\b").unwrap())
}

fn view_time_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"last_user_view_time\s*:\s*\{[^}]*seconds\s*:\s*(\d+)(?:[^}]*nanos\s*:\s*(\d+))?[^}]*\}",
        )
        .unwrap()
    })
}

/// Decode protobuf text-format string escapes (including UTF-8 octal sequences).
fn unescape_pbtxt_string(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let n = bytes.len();

    while i < n {
        if bytes[i] == b'\\' && i + 1 < n {
            match bytes[i + 1] {
                b'n' => {
                    out.push(b'\n');
                    i += 2;
                    continue;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 2;
                    continue;
                }
                b't' => {
                    out.push(b'\t');
                    i += 2;
                    continue;
                }
                b'"' => {
                    out.push(b'"');
                    i += 2;
                    continue;
                }
                b'\'' => {
                    out.push(b'\'');
                    i += 2;
                    continue;
                }
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                    continue;
                }
                b'0'..=b'7'
                    if i + 3 < n
                        && (b'0'..=b'7').contains(&bytes[i + 2])
                        && (b'0'..=b'7').contains(&bytes[i + 3]) =>
                {
                    let val = ((bytes[i + 1] - b'0') as u16) * 64
                        + ((bytes[i + 2] - b'0') as u16) * 8
                        + ((bytes[i + 3] - b'0') as u16);
                    out.push((val & 0xff) as u8);
                    i += 4;
                    continue;
                }
                _ => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a single .pbtxt annotation string.
pub fn parse_annotation_text(conversation_id: &str, content: &str) -> AnnotationInfo {
    let title = title_re()
        .captures(content)
        .and_then(|c| c.get(1))
        .map(|m| unescape_pbtxt_string(m.as_str()).trim().to_string())
        .filter(|s| !s.is_empty());

    let pinned = pinned_re()
        .captures(content)
        .and_then(|c| c.get(1))
        .is_some_and(|m| m.as_str() == "true");

    let archived = archived_re()
        .captures(content)
        .and_then(|c| c.get(1))
        .is_some_and(|m| m.as_str() == "true");

    let marked_as_unread = unread_re()
        .captures(content)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str() == "true");

    let last_user_view_time = view_time_re().captures(content).and_then(|c| {
        let seconds: i64 = c.get(1)?.as_str().parse().ok()?;
        let nanos: u32 = c.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
        DateTime::from_timestamp(seconds, nanos)
    });

    AnnotationInfo {
        conversation_id: conversation_id.to_string(),
        title,
        pinned,
        archived,
        marked_as_unread,
        last_user_view_time,
    }
}

/// Load all annotation .pbtxt files keyed by conversation ID.
pub fn load_annotations(annotations_dir: &Path) -> HashMap<String, AnnotationInfo> {
    let mut result = HashMap::new();
    let Ok(entries) = fs::read_dir(annotations_dir) else {
        return result;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("pbtxt") {
            continue;
        }
        let Some(conv_id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes);
        result.insert(
            conv_id.to_string(),
            parse_annotation_text(conv_id, &content),
        );
    }
    result
}
