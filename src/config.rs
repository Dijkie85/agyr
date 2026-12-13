//! Paths, user configuration (config.toml), and persisted UI state for agyr.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const DEFAULT_TMUX_SOCKET: &str = "agyr";
pub const DEFAULT_TMUX_SESSION: &str = "main";
pub const WORKSPACE_WINDOW: &str = "workspace";
pub const SIDEBAR_HIDDEN_WINDOW: &str = "_sidebar_hidden";
pub const SIDEBAR_WIDTH_PERCENT: i32 = 20;
pub const MIN_SIDEBAR_WIDTH_PERCENT: i32 = 15;
pub const MAX_SIDEBAR_WIDTH_PERCENT: i32 = 45;
pub const SIDEBAR_RESIZE_STEP_PERCENT: i32 = 5;
pub const DEFAULT_POLL_INTERVAL_SECONDS: f64 = 1.5;
pub const DEFAULT_ANIMATION_FPS: f64 = 10.0;
pub const OUTSIDE_PROJECT_ID: &str = "outside-of-project";
pub const DEFAULT_CLI_PROJECT_ID: &str = "default-cli-project";

/// Clamp sidebar width percentage to safe interactive bounds.
pub fn clamp_sidebar_width(percent: i32) -> i32 {
    percent.clamp(MIN_SIDEBAR_WIDTH_PERCENT, MAX_SIDEBAR_WIDTH_PERCENT)
}

pub(crate) fn expand_tilde(raw: &str, home: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(trimmed)
}

/// Resolved local paths for Antigravity data, user config, and agyr cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub home: PathBuf,
    pub antigravity_cli_dir: PathBuf,
    pub antigravity_config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub repos_dir: PathBuf,
    pub user_config_dir: Option<PathBuf>,
}

impl AppPaths {
    pub fn default_paths() -> Self {
        let home = env::var("HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));

        let cli_dir = env::var("AGYR_CLI_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| expand_tilde(&s, &home))
            .unwrap_or_else(|| home.join(".gemini").join("antigravity-cli"));

        let cfg_dir = env::var("AGYR_CONFIG_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| expand_tilde(&s, &home))
            .unwrap_or_else(|| home.join(".gemini").join("config"));

        let cache_dir = env::var("AGYR_CACHE_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| expand_tilde(&s, &home))
            .unwrap_or_else(|| home.join(".cache").join("agyr"));

        let default_user_cfg = env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| expand_tilde(&s, &home).join("agyr"))
            .unwrap_or_else(|| home.join(".config").join("agyr"));

        let user_cfg_dir = env::var("AGYR_USER_CONFIG_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| expand_tilde(&s, &home))
            .unwrap_or(default_user_cfg);

        let repos_env = env::var("AGYR_REPOS_DIR").ok().filter(|s| !s.is_empty());
        let repos_dir = repos_env
            .as_deref()
            .map(|s| expand_tilde(s, &home))
            .unwrap_or_else(|| home.join("repos"));

        let mut paths = Self {
            home,
            antigravity_cli_dir: cli_dir,
            antigravity_config_dir: cfg_dir,
            cache_dir,
            repos_dir,
            user_config_dir: Some(user_cfg_dir),
        };

        if repos_env.is_none() {
            let app_cfg = load_app_config(&paths);
            if let Some(custom_repos) = app_cfg.repos_dir {
                paths.repos_dir = custom_repos;
            }
        }
        paths
    }

    pub fn db_path(&self) -> PathBuf {
        self.antigravity_cli_dir.join("conversation_summaries.db")
    }

    pub fn annotations_dir(&self) -> PathBuf {
        self.antigravity_cli_dir.join("annotations")
    }

    pub fn brain_dir(&self) -> PathBuf {
        self.antigravity_cli_dir.join("brain")
    }

    pub fn presence_dir(&self) -> PathBuf {
        self.antigravity_cli_dir.join("presence")
    }

    pub fn projects_dir(&self) -> PathBuf {
        self.antigravity_config_dir.join("projects")
    }

    pub fn hooks_config_path(&self) -> PathBuf {
        self.antigravity_config_dir.join("hooks.json")
    }

    pub fn hook_events_dir(&self) -> PathBuf {
        self.cache_dir.join("hook_events")
    }

    pub fn tmux_conf_path(&self) -> PathBuf {
        self.cache_dir.join("tmux.conf")
    }

    pub fn status_snapshot_path(&self) -> PathBuf {
        self.cache_dir.join("status_snapshot.json")
    }

    pub fn local_views_path(&self) -> PathBuf {
        self.cache_dir.join("local_views.json")
    }

    pub fn local_unpinned_path(&self) -> PathBuf {
        self.cache_dir.join("local_unpinned.json")
    }

    pub fn ui_state_path(&self) -> PathBuf {
        self.cache_dir.join("ui_state.json")
    }

    pub fn pending_meta_path(&self) -> PathBuf {
        self.cache_dir.join("pending_meta.json")
    }

    pub fn models_cache_path(&self) -> PathBuf {
        self.cache_dir.join("models.json")
    }

    pub fn update_check_cache_path(&self) -> PathBuf {
        self.cache_dir.join("update_check.json")
    }

    pub fn config_file_path(&self) -> PathBuf {
        let base = self
            .user_config_dir
            .clone()
            .unwrap_or_else(|| self.home.join(".config").join("agyr"));
        base.join("config.toml")
    }
}

/// Selectable model entry for the new-conversation modal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub label: String,
    pub value: String,
}

/// Optional user-editable configuration loaded from ~/.config/agyr/config.toml.
#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    pub poll_interval_seconds: f64,
    pub sidebar_width_percent: i32,
    pub animations_enabled: bool,
    pub animation_fps: f64,
    pub notifications_enabled: bool,
    pub repos_dir: Option<PathBuf>,
    pub auto_update: bool,
    pub check_updates: bool,
    pub models: Option<Vec<ModelOption>>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            poll_interval_seconds: DEFAULT_POLL_INTERVAL_SECONDS,
            sidebar_width_percent: SIDEBAR_WIDTH_PERCENT,
            animations_enabled: true,
            animation_fps: DEFAULT_ANIMATION_FPS,
            notifications_enabled: true,
            repos_dir: None,
            auto_update: false,
            check_updates: true,
            models: None,
        }
    }
}

/// Automatically persisted sidebar preferences (~/.cache/agyr/ui_state.json).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UIState {
    pub group_mode: String,
    pub show_preview: bool,
    pub show_pinned_section: bool,
    pub show_subagents: bool,
    pub fulltext_search: bool,
    pub collapsed_groups: Vec<String>,
    pub sidebar_width_percent: Option<i32>,
    pub last_model: String,
    pub last_mode: String,
}

impl Default for UIState {
    fn default() -> Self {
        Self {
            group_mode: "project".to_string(),
            show_preview: true,
            show_pinned_section: true,
            show_subagents: false,
            fulltext_search: false,
            collapsed_groups: Vec::new(),
            sidebar_width_percent: None,
            last_model: String::new(),
            last_mode: String::new(),
        }
    }
}

/// Partial update patch for `update_ui_state` so unrelated fields are never clobbered.
#[derive(Debug, Default, Clone)]
pub struct UIStatePatch {
    pub group_mode: Option<String>,
    pub show_preview: Option<bool>,
    pub show_pinned_section: Option<bool>,
    pub show_subagents: Option<bool>,
    pub fulltext_search: Option<bool>,
    pub collapsed_groups: Option<Vec<String>>,
    pub sidebar_width_percent: Option<Option<i32>>,
    pub last_model: Option<String>,
    pub last_mode: Option<String>,
}

/// Atomically write text to a file via a PID-scoped temporary sibling + rename.
pub fn atomic_write_string(path: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tmp".to_string());
    let tmp = path.with_file_name(format!("{}.{}.tmp", file_name, std::process::id()));
    fs::write(&tmp, content)?;
    fs::rename(&tmp, path)
}

pub fn atomic_write_json<T: Serialize>(path: &Path, payload: &T) -> io::Result<()> {
    let mut s = serde_json::to_string_pretty(payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    s.push('\n');
    atomic_write_string(path, &s)
}

/// Load optional ~/.config/agyr/config.toml, falling back to safe defaults.
pub fn load_app_config(paths: &AppPaths) -> AppConfig {
    let cfg_path = paths.config_file_path();
    if !cfg_path.is_file() {
        return AppConfig::default();
    }
    let content = match fs::read_to_string(&cfg_path) {
        Ok(s) => s,
        Err(_) => return AppConfig::default(),
    };
    let raw: toml::Value = match toml::from_str(&content) {
        Ok(v) => v,
        Err(_) => return AppConfig::default(),
    };
    let Some(table) = raw.as_table() else {
        return AppConfig::default();
    };

    let mut cfg = AppConfig::default();

    if let Some(v) = table.get("poll_interval_seconds") {
        let num = v.as_float().or_else(|| v.as_integer().map(|i| i as f64));
        if let Some(n) = num {
            cfg.poll_interval_seconds = n.clamp(0.3, 60.0);
        }
    }

    if let Some(v) = table
        .get("sidebar_width_percent")
        .and_then(|v| v.as_integer())
    {
        cfg.sidebar_width_percent = clamp_sidebar_width(v as i32);
    }

    if let Some(v) = table.get("animations_enabled").and_then(|v| v.as_bool()) {
        cfg.animations_enabled = v;
    }

    if let Some(v) = table.get("animation_fps") {
        let num = v.as_float().or_else(|| v.as_integer().map(|i| i as f64));
        if let Some(n) = num {
            cfg.animation_fps = n.clamp(1.0, 20.0);
        }
    }

    if let Some(v) = table.get("notifications_enabled").and_then(|v| v.as_bool()) {
        cfg.notifications_enabled = v;
    }

    if let Some(raw_repos) = table.get("repos_dir").and_then(|v| v.as_str()) {
        let trimmed = raw_repos.trim();
        if !trimmed.is_empty() {
            cfg.repos_dir = Some(expand_tilde(trimmed, &paths.home));
        }
    }

    if let Some(v) = table.get("auto_update").and_then(|v| v.as_bool()) {
        cfg.auto_update = v;
    }

    if let Some(v) = table.get("check_updates").and_then(|v| v.as_bool()) {
        cfg.check_updates = v;
    }

    if let Some(arr) = table.get("models").and_then(|v| v.as_array()) {
        let mut parsed = Vec::new();
        for entry in arr {
            if let Some(s) = entry.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    parsed.push(ModelOption {
                        label: trimmed.to_string(),
                        value: trimmed.to_string(),
                    });
                }
            } else if let Some(tbl) = entry.as_table() {
                let val = tbl
                    .get("value")
                    .or_else(|| tbl.get("id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                let lbl = tbl
                    .get("label")
                    .or_else(|| tbl.get("name"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or(val);
                if !val.is_empty() {
                    parsed.push(ModelOption {
                        label: lbl.to_string(),
                        value: val.to_string(),
                    });
                }
            }
        }
        if !parsed.is_empty() {
            cfg.models = Some(parsed);
        }
    }

    cfg
}

/// Load persisted UI preferences from ~/.cache/agyr/ui_state.json.
pub fn load_ui_state(path: &Path) -> UIState {
    if !path.is_file() {
        return UIState::default();
    }
    let content = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return UIState::default(),
    };
    let raw: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(_) => return UIState::default(),
    };
    let Some(obj) = raw.as_object() else {
        return UIState::default();
    };

    let group_mode = match obj.get("group_mode").and_then(|v| v.as_str()) {
        Some("status") => "status".to_string(),
        _ => "project".to_string(),
    };

    let collapsed_groups = obj
        .get("collapsed_groups")
        .and_then(|v| v.as_array())
        .map(|arr| {
            let set: BTreeSet<String> = arr
                .iter()
                .filter_map(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            set.into_iter().collect()
        })
        .unwrap_or_default();

    let sidebar_width_percent = obj
        .get("sidebar_width_percent")
        .and_then(|v| v.as_i64())
        .map(|n| clamp_sidebar_width(n as i32));

    UIState {
        group_mode,
        show_preview: obj
            .get("show_preview")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        show_pinned_section: obj
            .get("show_pinned_section")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        show_subagents: obj
            .get("show_subagents")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        fulltext_search: obj
            .get("fulltext_search")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        collapsed_groups,
        sidebar_width_percent,
        last_model: obj
            .get("last_model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        last_mode: obj
            .get("last_mode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
    }
}

/// Atomically persist UI preferences.
pub fn save_ui_state(path: &Path, state: &UIState) {
    let mut normalized = state.clone();
    let dedup: BTreeSet<String> = normalized.collapsed_groups.into_iter().collect();
    normalized.collapsed_groups = dedup.into_iter().collect();
    let _ = atomic_write_json(path, &normalized);
}

/// Merge partial UI state updates into ui_state.json without clobbering other fields.
pub fn update_ui_state(path: &Path, patch: UIStatePatch) -> UIState {
    let mut state = load_ui_state(path);
    if let Some(v) = patch.group_mode {
        state.group_mode = v;
    }
    if let Some(v) = patch.show_preview {
        state.show_preview = v;
    }
    if let Some(v) = patch.show_pinned_section {
        state.show_pinned_section = v;
    }
    if let Some(v) = patch.show_subagents {
        state.show_subagents = v;
    }
    if let Some(v) = patch.fulltext_search {
        state.fulltext_search = v;
    }
    if let Some(v) = patch.collapsed_groups {
        state.collapsed_groups = v;
    }
    if let Some(v) = patch.sidebar_width_percent {
        state.sidebar_width_percent = v.map(clamp_sidebar_width);
    }
    if let Some(v) = patch.last_model {
        state.last_model = v;
    }
    if let Some(v) = patch.last_mode {
        state.last_mode = v;
    }
    save_ui_state(path, &state);
    state
}

/// Resolve effective sidebar width: persisted UI state overrides config.toml default.
pub fn resolve_sidebar_width(paths: &AppPaths, config: Option<&AppConfig>) -> i32 {
    let state = load_ui_state(&paths.ui_state_path());
    if let Some(w) = state.sidebar_width_percent {
        return clamp_sidebar_width(w);
    }
    if let Some(cfg) = config {
        return clamp_sidebar_width(cfg.sidebar_width_percent);
    }
    let loaded = load_app_config(paths);
    clamp_sidebar_width(loaded.sidebar_width_percent)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingMetaEntry {
    pub project_id: String,
    pub project_name: String,
    pub cwd: String,
}

/// Load metadata for newly launched pending:* tmux panes before SQLite registers them.
pub fn load_pending_meta(path: &Path) -> BTreeMap<String, PendingMetaEntry> {
    if !path.is_file() {
        return BTreeMap::new();
    }
    let content = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return BTreeMap::new(),
    };
    let raw: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(_) => return BTreeMap::new(),
    };
    let Some(obj) = raw.as_object() else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        if let Some(inner) = v.as_object() {
            let entry = PendingMetaEntry {
                project_id: inner
                    .get("project_id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                project_name: inner
                    .get("project_name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                cwd: inner
                    .get("cwd")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            };
            out.insert(k.clone(), entry);
        }
    }
    out
}

/// Persist metadata for a freshly launched pending conversation.
pub fn record_pending_meta(
    path: &Path,
    pending_id: &str,
    project_id: &str,
    project_name: &str,
    cwd: &Path,
) {
    let mut meta = load_pending_meta(path);
    meta.insert(
        pending_id.to_string(),
        PendingMetaEntry {
            project_id: project_id.to_string(),
            project_name: project_name.to_string(),
            cwd: cwd.to_string_lossy().into_owned(),
        },
    );
    let _ = atomic_write_json(path, &meta);
}

/// Remove resolved or closed pending conversation metadata entries.
pub fn prune_pending_meta(path: &Path, active_pending_ids: &HashSet<String>) {
    if !path.is_file() {
        return;
    }
    let meta = load_pending_meta(path);
    let pruned: BTreeMap<String, PendingMetaEntry> = meta
        .iter()
        .filter(|(k, _)| active_pending_ids.contains(k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if pruned.len() != meta.len() {
        let _ = atomic_write_json(path, &pruned);
    }
}
