//! Unified state aggregator combining all read-only local data sources and tmux state.

use crate::config::{
    AppPaths, DEFAULT_CLI_PROJECT_ID, OUTSIDE_PROJECT_ID, atomic_write_string, load_pending_meta,
    prune_pending_meta,
};
use crate::hooks::is_hooks_installed;
use crate::models::{
    AgyProcessInfo, AnnotationInfo, AttentionReason, ConversationItem, ConversationStatus,
    DashboardSnapshot, HookEventState, ProjectInfo, RawConversation, TmuxPaneInfo,
    TranscriptSnapshot,
};
use crate::readers::annotations::parse_annotation_text;
use crate::readers::database::{load_conversations, parse_timestamp};
use crate::readers::hooks_state::parse_hook_event_file;
use crate::readers::processes::{is_descendant_of, scan_live_processes};
use crate::readers::projects::{file_uri_to_path, parse_project_file};
use crate::readers::transcript::read_transcript_snapshot;
use crate::tmux_manager::{TmuxBackend, detect_pane_attention};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const UNREAD_GRACE_SECONDS: f64 = 3.0;

fn file_sig(path: &Path) -> Option<(i64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.mtime_nsec());
    Some((mtime_ns, meta.len()))
}

fn load_local_views(path: &Path) -> HashMap<String, DateTime<Utc>> {
    if !path.is_file() {
        return HashMap::new();
    }
    let Ok(content) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&content) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (cid, ts_val) in map {
        if let Some(ts_str) = ts_val.as_str()
            && let Some(dt) = parse_timestamp(Some(ts_str))
        {
            out.insert(cid, dt);
        }
    }
    out
}

/// Persist local view timestamp so opening a conversation clears 'Unread' immediately.
pub fn save_local_view(path: &Path, conversation_id: &str, viewed_at: Option<DateTime<Utc>>) {
    let mut views = load_local_views(path);
    let ts = viewed_at.unwrap_or_else(Utc::now);
    views.insert(conversation_id.to_string(), ts);
    let serialized: BTreeMap<String, String> = views
        .into_iter()
        .map(|(k, v)| (k, v.to_rfc3339()))
        .collect();
    if let Ok(json_str) = serde_json::to_string(&serialized) {
        let _ = atomic_write_string(path, &json_str);
    }
}

fn load_local_unpinned(path: &Path) -> HashSet<String> {
    if !path.is_file() {
        return HashSet::new();
    }
    let Ok(content) = fs::read_to_string(path) else {
        return HashSet::new();
    };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&content) else {
        return HashSet::new();
    };
    arr.into_iter()
        .filter_map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .collect()
}

/// Persist locally dismissed pinned conversation IDs without modifying Antigravity files.
pub fn save_local_unpinned(path: &Path, unpinned_ids: &HashSet<String>) {
    let sorted: BTreeSet<&String> = unpinned_ids.iter().collect();
    if let Ok(json_str) = serde_json::to_string(&sorted) {
        let _ = atomic_write_string(path, &json_str);
    }
}

fn resolve_workspace_path(raw: &RawConversation, project: Option<&ProjectInfo>) -> Option<PathBuf> {
    for uri in &raw.workspace_uris {
        if let Some(path) = file_uri_to_path(uri)
            && path.exists()
        {
            return Some(path);
        }
    }
    if let Some(proj) = project
        && let Some(ref folder) = proj.folder_path
        && folder.exists()
    {
        return Some(folder.clone());
    }
    for uri in &raw.workspace_uris {
        if let Some(path) = file_uri_to_path(uri) {
            return Some(path);
        }
    }
    project.and_then(|p| p.folder_path.clone())
}

fn resolve_project_label(
    raw: &RawConversation,
    projects: &HashMap<String, ProjectInfo>,
    repos_dir: &Path,
) -> (String, String) {
    let pid = raw.project_id.as_str();
    if !pid.is_empty()
        && pid != DEFAULT_CLI_PROJECT_ID
        && let Some(proj) = projects.get(pid)
    {
        return (pid.to_string(), proj.name.clone());
    }
    if pid.is_empty() || pid == OUTSIDE_PROJECT_ID || pid == DEFAULT_CLI_PROJECT_ID {
        let canon_repos = fs::canonicalize(repos_dir).unwrap_or_else(|_| repos_dir.to_path_buf());
        for uri in &raw.workspace_uris {
            if let Some(path) = file_uri_to_path(uri)
                && let Some(parent) = path.parent()
                && (parent == repos_dir
                    || fs::canonicalize(parent).is_ok_and(|cp| cp == canon_repos))
                && let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned())
            {
                return (format!("folder:{}", name), name);
            }
        }
        return (OUTSIDE_PROJECT_ID.to_string(), "No project".to_string());
    }
    let short: String = pid.chars().take(12).collect();
    (pid.to_string(), short)
}

fn latest_dt(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (a, b) {
        (None, b) => b,
        (a, None) => a,
        (Some(da), Some(db)) => Some(if da >= db { da } else { db }),
    }
}

#[derive(Default)]
struct CollectorCaches {
    transcripts: HashMap<String, (i64, u64, TranscriptSnapshot)>,
    annotations: HashMap<PathBuf, (i64, u64, AnnotationInfo)>,
    projects: HashMap<PathBuf, (i64, u64, Option<ProjectInfo>)>,
    hooks: HashMap<PathBuf, (i64, u64, Option<HookEventState>)>,
}

/// Collects and merges all local Antigravity & tmux state into a DashboardSnapshot.
pub struct StateCollector {
    pub paths: AppPaths,
    pub tmux: Option<Arc<dyn TmuxBackend>>,
    caches: Mutex<CollectorCaches>,
}

impl StateCollector {
    pub fn new(paths: AppPaths, tmux: Option<Arc<dyn TmuxBackend>>) -> Self {
        Self {
            paths,
            tmux,
            caches: Mutex::new(CollectorCaches::default()),
        }
    }

    pub fn annotations_cache_len(&self) -> usize {
        self.caches.lock().map(|c| c.annotations.len()).unwrap_or(0)
    }

    fn load_annotations_cached(
        &self,
        caches: &mut CollectorCaches,
    ) -> HashMap<String, AnnotationInfo> {
        let dir = self.paths.annotations_dir();
        if !dir.is_dir() {
            caches.annotations.clear();
            return HashMap::new();
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            return HashMap::new();
        };

        let mut seen = HashSet::new();
        let mut result = HashMap::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("pbtxt") {
                continue;
            }
            seen.insert(path.clone());
            let Some((mtime_ns, size)) = file_sig(&path) else {
                continue;
            };
            let ann = if let Some((cm, cs, cached)) = caches.annotations.get(&path)
                && *cm == mtime_ns
                && *cs == size
            {
                cached.clone()
            } else {
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                let parsed = parse_annotation_text(stem, &String::from_utf8_lossy(&bytes));
                caches
                    .annotations
                    .insert(path, (mtime_ns, size, parsed.clone()));
                parsed
            };
            result.insert(ann.conversation_id.clone(), ann);
        }

        caches.annotations.retain(|k, _| seen.contains(k));
        result
    }

    fn load_projects_cached(&self, caches: &mut CollectorCaches) -> HashMap<String, ProjectInfo> {
        let dir = self.paths.projects_dir();
        if !dir.is_dir() {
            caches.projects.clear();
            return HashMap::new();
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            return HashMap::new();
        };

        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        files.sort();

        let mut seen = HashSet::new();
        let mut result = HashMap::new();

        for json_file in files {
            seen.insert(json_file.clone());
            let Some((mtime_ns, size)) = file_sig(&json_file) else {
                continue;
            };
            let info = if let Some((cm, cs, cached)) = caches.projects.get(&json_file)
                && *cm == mtime_ns
                && *cs == size
            {
                cached.clone()
            } else {
                let parsed = parse_project_file(&json_file);
                caches
                    .projects
                    .insert(json_file, (mtime_ns, size, parsed.clone()));
                parsed
            };
            if let Some(p) = info {
                result.insert(p.id.clone(), p);
            }
        }

        caches.projects.retain(|k, _| seen.contains(k));
        result
    }

    fn load_hook_events_cached(
        &self,
        caches: &mut CollectorCaches,
    ) -> HashMap<String, HookEventState> {
        let dir = self.paths.hook_events_dir();
        if !dir.is_dir() {
            caches.hooks.clear();
            return HashMap::new();
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            return HashMap::new();
        };

        let mut seen = HashSet::new();
        let mut result = HashMap::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            seen.insert(path.clone());
            let Some((mtime_ns, size)) = file_sig(&path) else {
                continue;
            };
            let ev = if let Some((cm, cs, cached)) = caches.hooks.get(&path)
                && *cm == mtime_ns
                && *cs == size
            {
                cached.clone()
            } else {
                let parsed = parse_hook_event_file(&path);
                caches.hooks.insert(path, (mtime_ns, size, parsed.clone()));
                parsed
            };
            if let Some(e) = ev {
                result.insert(e.conversation_id.clone(), e);
            }
        }

        caches.hooks.retain(|k, _| seen.contains(k));
        result
    }

    fn get_transcript_cached(
        &self,
        caches: &mut CollectorCaches,
        conversation_id: &str,
    ) -> TranscriptSnapshot {
        let tpath = self
            .paths
            .brain_dir()
            .join(conversation_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let Some((mtime_ns, size)) = file_sig(&tpath) else {
            caches.transcripts.remove(conversation_id);
            return TranscriptSnapshot::default();
        };
        if let Some((cm, cs, cached)) = caches.transcripts.get(conversation_id)
            && *cm == mtime_ns
            && *cs == size
        {
            return cached.clone();
        }
        let snap = read_transcript_snapshot(&self.paths.brain_dir(), conversation_id);
        caches
            .transcripts
            .insert(conversation_id.to_string(), (mtime_ns, size, snap.clone()));
        snap
    }

    pub fn mark_viewed(&self, conversation_id: &str) {
        save_local_view(&self.paths.local_views_path(), conversation_id, None);
    }

    /// Dismiss pinned state locally in agyr for the given conversation IDs.
    pub fn unpin_local(&self, conversation_ids: &[String]) -> usize {
        let mut existing = load_local_unpinned(&self.paths.local_unpinned_path());
        let mut added = 0;
        for cid in conversation_ids {
            if !cid.is_empty() && existing.insert(cid.clone()) {
                added += 1;
            }
        }
        if added > 0 {
            save_local_unpinned(&self.paths.local_unpinned_path(), &existing);
        }
        added
    }

    fn write_status_snapshot(&self, snapshot: &DashboardSnapshot) {
        let managed_active_count = snapshot
            .conversations
            .iter()
            .filter(|it| {
                it.is_managed_open
                    && matches!(
                        it.status,
                        ConversationStatus::Running | ConversationStatus::Attention
                    )
            })
            .count();
        let payload = json!({
            "attention_count": snapshot.attention_count,
            "running_count": snapshot.running_count,
            "managed_open_count": snapshot.managed_open_count,
            "managed_active_count": managed_active_count,
            "managed_total_rss_kb": snapshot.managed_total_rss_kb,
        });
        if let Ok(s) = serde_json::to_string(&payload) {
            let _ = atomic_write_string(&self.paths.status_snapshot_path(), &s);
        }
    }

    pub fn collect(&self, selected_conv_id: Option<&str>) -> DashboardSnapshot {
        let mut caches = self.caches.lock().unwrap_or_else(|e| e.into_inner());
        self.collect_locked(&mut caches, selected_conv_id)
    }

    fn collect_locked(
        &self,
        caches: &mut CollectorCaches,
        selected_conv_id: Option<&str>,
    ) -> DashboardSnapshot {
        let projects = self.load_projects_cached(caches);
        let raw_convs = load_conversations(&self.paths.db_path());
        let annotations = self.load_annotations_cached(caches);
        let hook_events = self.load_hook_events_cached(caches);
        let local_views = load_local_views(&self.paths.local_views_path());
        let local_unpinned = load_local_unpinned(&self.paths.local_unpinned_path());
        let pending_meta = load_pending_meta(&self.paths.pending_meta_path());
        let (agy_procs, ppid_map) = scan_live_processes(&self.paths.presence_dir());

        let panes: Vec<TmuxPaneInfo> = self
            .tmux
            .as_ref()
            .map(|t| t.list_panes())
            .unwrap_or_default();
        let conv_panes: Vec<TmuxPaneInfo> = panes
            .into_iter()
            .filter(|p| p.role == "conv" && !p.pane_dead)
            .collect();

        let mut managed_by_conv: HashMap<String, (TmuxPaneInfo, u64)> = HashMap::new();
        let mut managed_pids: HashSet<i32> = HashSet::new();
        let mut active_conv_id: Option<String> = None;
        let mut pending_only_panes: Vec<(TmuxPaneInfo, u64)> = Vec::new();

        for pane in conv_panes {
            let matched_procs: Vec<&AgyProcessInfo> = agy_procs
                .iter()
                .filter(|proc| is_descendant_of(proc.pid, pane.pane_pid, &ppid_map))
                .collect();
            let pane_rss: u64 = matched_procs.iter().map(|p| p.rss_kb).sum();
            for p in &matched_procs {
                managed_pids.insert(p.pid);
            }

            let mut resolved_conv_id = pane.conv_id.clone();
            if resolved_conv_id.starts_with("pending:") {
                for proc in &matched_procs {
                    if let Some(first_lock) = proc.locked_conversation_ids.first() {
                        resolved_conv_id = first_lock.clone();
                        if let Some(ref tmux) = self.tmux {
                            tmux.update_pane_conv_id(&pane.pane_id, &resolved_conv_id);
                        }
                        break;
                    }
                }
            }

            if resolved_conv_id.starts_with("pending:") {
                if pane.active_in_workspace {
                    active_conv_id = Some(resolved_conv_id);
                }
                pending_only_panes.push((pane, pane_rss));
            } else if !resolved_conv_id.is_empty() {
                if pane.active_in_workspace {
                    active_conv_id = Some(resolved_conv_id.clone());
                }
                managed_by_conv.insert(resolved_conv_id, (pane, pane_rss));
            }
        }

        let active_pending_ids: HashSet<String> = pending_only_panes
            .iter()
            .map(|(p, _)| p.conv_id.clone())
            .collect();
        prune_pending_meta(&self.paths.pending_meta_path(), &active_pending_ids);

        let mut external_locked_ids: HashSet<String> = HashSet::new();
        for proc in &agy_procs {
            if managed_pids.contains(&proc.pid) {
                continue;
            }
            for cid in &proc.locked_conversation_ids {
                external_locked_ids.insert(cid.clone());
            }
        }

        let mut pane_captures: HashMap<String, String> = HashMap::new();
        if let Some(ref tmux) = self.tmux {
            for (cid, (pane, _)) in &managed_by_conv {
                pane_captures.insert(cid.clone(), tmux.capture_pane_tail(&pane.pane_id, 24));
            }
        }

        let mut items: Vec<ConversationItem> = Vec::with_capacity(raw_convs.len());
        let mut raw_ids: HashSet<String> = HashSet::with_capacity(raw_convs.len());

        for raw in raw_convs {
            let cid = raw.conversation_id.clone();
            raw_ids.insert(cid.clone());
            let ann = annotations.get(&cid);
            let (proj_id, proj_name) =
                resolve_project_label(&raw, &projects, &self.paths.repos_dir);
            let proj_obj = projects.get(&proj_id);
            let workspace_path = resolve_workspace_path(&raw, proj_obj);

            let managed_entry = managed_by_conv.get(&cid);
            let is_managed = managed_entry.is_some();
            let managed_pane = managed_entry.map(|(p, _)| p);
            let managed_rss = managed_entry.map(|(_, r)| *r).unwrap_or(0);
            let is_active_right = managed_pane.is_some_and(|p| p.active_in_workspace);
            let is_external = external_locked_ids.contains(&cid);

            let is_db_running = (raw.db_status == "CASCADE_RUN_STATUS_RUNNING"
                || raw.not_fully_idle)
                && !raw.killed;

            let should_read_transcript = is_managed
                || is_db_running
                || is_external
                || selected_conv_id == Some(cid.as_str())
                || items.len() < 25;
            let transcript = if should_read_transcript {
                self.get_transcript_cached(caches, &cid)
            } else {
                TranscriptSnapshot::default()
            };

            let mut attention_reason = AttentionReason::None;
            let mut attention_detail = String::new();
            let hook = hook_events.get(&cid);

            // 1. Live tmux pane capture
            if is_managed
                && let Some(captured) = pane_captures.get(&cid)
                && !captured.is_empty()
            {
                let (pane_reason, pane_detail) = detect_pane_attention(captured);
                if pane_reason != AttentionReason::None {
                    attention_reason = pane_reason;
                    attention_detail = pane_detail;
                }
            }

            // 2. Optional official hook state
            if attention_reason == AttentionReason::None
                && let Some(hk) = hook
                && hk.event == "question"
                && (is_db_running || raw.last_modified_time.is_none_or(|lmt| hk.timestamp >= lmt))
            {
                attention_reason = AttentionReason::Question;
                attention_detail = if hk.detail.is_empty() {
                    "Waiting for your answer".to_string()
                } else {
                    hk.detail.clone()
                };
            }

            // 3. Passive transcript pending ask_question or error
            if attention_reason == AttentionReason::None && transcript.has_pending_question {
                attention_reason = AttentionReason::Question;
                attention_detail = if transcript.pending_question.is_empty() {
                    "Waiting for your answer".to_string()
                } else {
                    transcript.pending_question.clone()
                };
            }

            if attention_reason == AttentionReason::None && transcript.has_recent_error {
                let last_view = latest_dt(
                    ann.and_then(|a| a.last_user_view_time),
                    local_views.get(&cid).copied(),
                );
                let unviewed = match last_view {
                    None => true,
                    Some(lv) => transcript.last_step_time.is_some_and(|lst| lst > lv),
                };
                if unviewed {
                    attention_reason = AttentionReason::Error;
                    attention_detail = transcript.error_text.clone();
                }
            }

            // High-level status
            let status = if attention_reason != AttentionReason::None {
                ConversationStatus::Attention
            } else if is_db_running {
                ConversationStatus::Running
            } else {
                let mut is_unread = false;
                if !is_active_right {
                    let last_view = latest_dt(
                        ann.and_then(|a| a.last_user_view_time),
                        local_views.get(&cid).copied(),
                    );
                    if ann.is_some_and(|a| a.marked_as_unread == Some(true)) {
                        let cleared_locally = match (local_views.get(&cid), raw.last_modified_time)
                        {
                            (Some(lv), Some(lmt)) => lmt <= *lv,
                            (Some(_), None) => true,
                            (None, _) => false,
                        };
                        if !cleared_locally {
                            is_unread = true;
                        }
                    } else if let (Some(lv), Some(lmt)) = (last_view, raw.last_modified_time)
                        && (lmt - lv).num_milliseconds() as f64 / 1000.0 > UNREAD_GRACE_SECONDS
                    {
                        is_unread = true;
                    } else if let Some(hk) = hook
                        && hk.event == "stop"
                        && last_view.is_none_or(|lv| hk.timestamp > lv)
                    {
                        is_unread = true;
                    }
                }
                if is_unread {
                    ConversationStatus::Unread
                } else {
                    ConversationStatus::Idle
                }
            };

            let display_title = ann
                .and_then(|a| a.title.as_deref())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| (!raw.title.is_empty()).then(|| raw.title.clone()))
                .or_else(|| {
                    (!raw.preview.is_empty())
                        .then(|| raw.preview.chars().take(50).collect::<String>())
                })
                .unwrap_or_else(|| {
                    let short: String = cid.chars().take(8).collect();
                    format!("Conversation {}", short)
                });

            let last_message_text = if !transcript.last_message_text.is_empty() {
                transcript.last_message_text
            } else {
                raw.preview.clone()
            };

            items.push(ConversationItem {
                conversation_id: cid.clone(),
                title: display_title,
                preview: raw.preview,
                project_id: proj_id,
                project_name: proj_name,
                workspace_path,
                status,
                attention_reason,
                attention_detail,
                pinned: ann.is_some_and(|a| a.pinned) && !local_unpinned.contains(&cid),
                archived: ann.is_some_and(|a| a.archived),
                is_subagent: !raw.parent_conversation_id.is_empty(),
                parent_conversation_id: raw.parent_conversation_id,
                last_modified_time: raw.last_modified_time,
                step_count: raw.step_count,
                is_managed_open: is_managed,
                is_active_right_pane: is_active_right,
                managed_pane_id: managed_pane.map(|p| p.pane_id.clone()),
                managed_rss_kb: managed_rss,
                is_external_open: is_external,
                last_message_role: transcript.last_message_role,
                last_message_text,
            });
        }

        caches.transcripts.retain(|cid, _| raw_ids.contains(cid));

        // Brand-new pending tmux conversations not yet in SQLite
        for (pane, pane_rss) in &pending_only_panes {
            let meta = pending_meta.get(&pane.conv_id);
            let pending_proj_id = meta
                .map(|m| m.project_id.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(OUTSIDE_PROJECT_ID)
                .to_string();
            let pending_proj_name = meta
                .map(|m| m.project_name.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("No project")
                .to_string();
            let pending_cwd = meta
                .map(|m| m.cwd.as_str())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| self.paths.home.clone());

            items.insert(
                0,
                ConversationItem {
                    conversation_id: pane.conv_id.clone(),
                    title: "New conversation...".to_string(),
                    preview: "Starting session".to_string(),
                    project_id: pending_proj_id,
                    project_name: pending_proj_name,
                    workspace_path: Some(pending_cwd),
                    status: ConversationStatus::Running,
                    attention_reason: AttentionReason::None,
                    attention_detail: String::new(),
                    pinned: false,
                    archived: false,
                    is_subagent: false,
                    parent_conversation_id: String::new(),
                    last_modified_time: Some(Utc::now()),
                    step_count: 0,
                    is_managed_open: true,
                    is_active_right_pane: pane.active_in_workspace,
                    managed_pane_id: Some(pane.pane_id.clone()),
                    managed_rss_kb: *pane_rss,
                    is_external_open: false,
                    last_message_role: String::new(),
                    last_message_text: "Session just started".to_string(),
                },
            );
        }

        let managed_open_count = managed_by_conv.len() + pending_only_panes.len();
        let managed_total_rss_kb: u64 = managed_by_conv.values().map(|(_, r)| *r).sum::<u64>()
            + pending_only_panes.iter().map(|(_, r)| *r).sum::<u64>();
        let attention_count = items
            .iter()
            .filter(|it| {
                !it.is_subagent && !it.archived && it.status == ConversationStatus::Attention
            })
            .count();
        let running_count = items
            .iter()
            .filter(|it| {
                !it.is_subagent && !it.archived && it.status == ConversationStatus::Running
            })
            .count();

        let mut sorted_projects: Vec<ProjectInfo> =
            projects.into_values().filter(|p| p.is_registered).collect();
        sorted_projects.sort_by_key(|a| a.name.to_lowercase());

        let snapshot = DashboardSnapshot {
            conversations: items,
            projects: sorted_projects,
            managed_open_count,
            managed_total_rss_kb,
            attention_count,
            running_count,
            active_conversation_id: active_conv_id,
            hooks_installed: is_hooks_installed(&self.paths),
        };
        self.write_status_snapshot(&snapshot);
        snapshot
    }
}
