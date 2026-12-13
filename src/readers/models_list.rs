//! Dynamic model discovery via `agy models` with local caching and fallback defaults.

use crate::config::{AppConfig, AppPaths, ModelOption, atomic_write_json};
use crate::tmux_manager::{resolve_agy_binary, strip_ansi};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Refresh cached `agy models` list after 6 hours.
pub const MODELS_CACHE_TTL_SECS: i64 = 6 * 3600;
const MODELS_CMD_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedModels {
    fetched_at: DateTime<Utc>,
    models: Vec<ModelOption>,
}

/// Generic fallback models used when `agy models` has not been cached yet and no override is set.
/// Returns an empty list so `NewConversationState` offers only `"Model: default"` rather than
/// guessing model IDs that the user's `agy` CLI might reject.
pub fn default_model_options() -> Vec<ModelOption> {
    Vec::new()
}

/// Build the full dropdown option list with `"Model: default"` at index 0.
pub fn with_default_model_option(models: Vec<ModelOption>) -> Vec<ModelOption> {
    let mut out = Vec::with_capacity(models.len() + 1);
    out.push(ModelOption {
        label: "Model: default".to_string(),
        value: String::new(),
    });
    let mut seen = HashSet::new();
    for m in models {
        let val = m.value.trim().to_string();
        if val.is_empty() || !seen.insert(val.clone()) {
            continue;
        }
        let lbl = if m.label.trim().is_empty() {
            val.clone()
        } else {
            m.label.trim().to_string()
        };
        out.push(ModelOption {
            label: lbl,
            value: val,
        });
    }
    out
}

fn is_valid_model_id(token: &str) -> bool {
    if token.is_empty() || token.len() > 128 {
        return false;
    }
    let lower = token.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "id" | "model" | "models" | "name" | "available" | "fetching" | "error:" | "usage:"
    ) {
        return false;
    }
    token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/'))
        && token.bytes().any(|b| b.is_ascii_alphanumeric())
}

/// Parse stdout from `agy models` into selectable `ModelOption` entries.
///
/// Handles carriage-return spinner prefixes (`\r⠋ Fetching available models...\r<id>  <label>`)
/// and ANSI color escape sequences cleanly.
pub fn parse_agy_models_output(raw: &str) -> Vec<ModelOption> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for raw_line in raw.lines() {
        // Keep only the final segment after any `\r` spinner overwrites.
        let after_cr = raw_line.rsplit('\r').next().unwrap_or(raw_line);
        let clean = strip_ansi(after_cr);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, |c: char| c.is_whitespace());
        let id = parts.next().unwrap_or("").trim();
        if !is_valid_model_id(id) {
            continue;
        }
        let label = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id);

        if seen.insert(id.to_string()) {
            out.push(ModelOption {
                label: label.to_string(),
                value: id.to_string(),
            });
        }
    }
    out
}

fn load_cached_models(cache_path: &Path) -> Option<CachedModels> {
    let content = fs::read_to_string(cache_path).ok()?;
    let cached: CachedModels = serde_json::from_str(&content).ok()?;
    if cached.models.is_empty() {
        return None;
    }
    Some(cached)
}

/// Resolve model options immediately (without blocking) and report whether a background refresh
/// should be triggered.
///
/// Priority:
/// 1. Explicit `models` override in `config.toml` (no refresh needed).
/// 2. Local cache `~/.cache/agyr/models.json` (refresh if older than `MODELS_CACHE_TTL_SECS`).
/// 3. Generic fallback defaults (`Pro`, `Flash`, `Flash Lite`), triggering a refresh.
pub fn resolve_model_options(paths: &AppPaths, config: &AppConfig) -> (Vec<ModelOption>, bool) {
    if let Some(ref custom) = config.models
        && !custom.is_empty()
    {
        return (with_default_model_option(custom.clone()), false);
    }

    if let Some(cached) = load_cached_models(&paths.models_cache_path()) {
        let age_secs = (Utc::now() - cached.fetched_at).num_seconds();
        let stale = !(0..MODELS_CACHE_TTL_SECS).contains(&age_secs);
        return (with_default_model_option(cached.models), stale);
    }

    (with_default_model_option(default_model_options()), true)
}

/// Run `<agy_bin> models` with a bounded timeout and update `~/.cache/agyr/models.json`.
pub fn refresh_models_cache(paths: &AppPaths) -> Option<Vec<ModelOption>> {
    let agy_bin = resolve_agy_binary();
    refresh_models_cache_with_binary(paths, &agy_bin, MODELS_CMD_TIMEOUT)
}

pub fn refresh_models_cache_with_binary(
    paths: &AppPaths,
    agy_bin: &str,
    timeout: Duration,
) -> Option<Vec<ModelOption>> {
    let mut child = Command::new(agy_bin)
        .arg("models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdout_pipe = child.stdout.take();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout_pipe.take() {
            let _ = s.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };

    if !status.success() {
        return None;
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    let stdout_bytes = rx.recv_timeout(remaining).ok()?;
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let parsed = parse_agy_models_output(&stdout);
    if parsed.is_empty() {
        return None;
    }

    let payload = CachedModels {
        fetched_at: Utc::now(),
        models: parsed.clone(),
    };
    let _ = atomic_write_json(&paths.models_cache_path(), &payload);
    Some(with_default_model_option(parsed))
}

/// Spawn a non-blocking background refresh of `agy models` if needed, returning a receiver
/// that delivers the updated full option list (including `"Model: default"`).
pub fn spawn_models_refresh(
    paths: &AppPaths,
    config: &AppConfig,
) -> (Vec<ModelOption>, Option<mpsc::Receiver<Vec<ModelOption>>>) {
    let (initial, needs_refresh) = resolve_model_options(paths, config);
    if !needs_refresh {
        return (initial, None);
    }
    let (tx, rx) = mpsc::channel();
    let paths_clone = paths.clone();
    thread::spawn(move || {
        if let Some(updated) = refresh_models_cache(&paths_clone) {
            let _ = tx.send(updated);
        }
    });
    (initial, Some(rx))
}
