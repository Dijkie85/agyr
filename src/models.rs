//! Domain models for agyr.

use chrono::{DateTime, Utc};
use std::path::PathBuf;

/// Normalized high-level status shown in the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConversationStatus {
    Attention,
    Running,
    Unread,
    Idle,
}

/// Why a conversation requires user attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttentionReason {
    None,
    Question,
    Approval,
    Error,
}

/// Sidebar grouping mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GroupMode {
    Project,
    Status,
}

impl GroupMode {
    pub fn as_str(self) -> &'static str {
        match self {
            GroupMode::Project => "project",
            GroupMode::Status => "status",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "status" => GroupMode::Status,
            _ => GroupMode::Project,
        }
    }
}

/// Registered Antigravity project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    pub folder_path: Option<PathBuf>,
    pub is_registered: bool,
}

/// Parsed metadata from annotations/<id>.pbtxt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationInfo {
    pub conversation_id: String,
    pub title: Option<String>,
    pub pinned: bool,
    pub archived: bool,
    pub marked_as_unread: Option<bool>,
    pub last_user_view_time: Option<DateTime<Utc>>,
}

/// Raw row read from conversation_summaries.db.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawConversation {
    pub conversation_id: String,
    pub title: String,
    pub preview: String,
    pub step_count: i64,
    pub last_modified_time: Option<DateTime<Utc>>,
    pub last_user_input_time: Option<DateTime<Utc>>,
    pub workspace_uris: Vec<String>,
    pub db_status: String,
    pub project_id: String,
    pub parent_conversation_id: String,
    pub not_fully_idle: bool,
    pub killed: bool,
    pub group_id: String,
}

/// Recent state parsed from brain/<id>/.system_generated/logs/transcript.jsonl.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscriptSnapshot {
    pub last_message_role: String,
    pub last_message_text: String,
    pub pending_question: String,
    pub has_pending_question: bool,
    pub has_recent_error: bool,
    pub error_text: String,
    pub last_step_status: String,
    pub last_step_time: Option<DateTime<Utc>>,
}

/// Live local `agy` process inspected via OS process APIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyProcessInfo {
    pub pid: i32,
    pub ppid: i32,
    pub rss_kb: u64,
    pub locked_conversation_ids: Vec<String>,
}

/// Latest event emitted by optional Antigravity official hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEventState {
    pub conversation_id: String,
    pub event: String, // "question", "running", "stop", "session_start"
    pub detail: String,
    pub timestamp: DateTime<Utc>,
}

/// Managed tmux pane in the dedicated agyr server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxPaneInfo {
    pub pane_id: String,
    pub window_id: String,
    pub window_name: String,
    pub pane_pid: i32,
    pub role: String,    // "sidebar", "placeholder", "conv", ""
    pub conv_id: String, // real UUID or "pending:<uuid>"
    pub active_in_workspace: bool,
    pub pane_dead: bool,
}

/// Unified conversation state rendered in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationItem {
    pub conversation_id: String,
    pub title: String,
    pub preview: String,
    pub project_id: String,
    pub project_name: String,
    pub workspace_path: Option<PathBuf>,
    pub status: ConversationStatus,
    pub attention_reason: AttentionReason,
    pub attention_detail: String,
    pub pinned: bool,
    pub archived: bool,
    pub is_subagent: bool,
    pub parent_conversation_id: String,
    pub last_modified_time: Option<DateTime<Utc>>,
    pub step_count: i64,
    // Live process / tmux state
    pub is_managed_open: bool,
    pub is_active_right_pane: bool,
    pub managed_pane_id: Option<String>,
    pub managed_rss_kb: u64,
    pub is_external_open: bool,
    // Read-only preview details
    pub last_message_role: String,
    pub last_message_text: String,
}

/// Complete refreshed state of the dashboard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DashboardSnapshot {
    pub conversations: Vec<ConversationItem>,
    pub projects: Vec<ProjectInfo>,
    pub managed_open_count: usize,
    pub managed_total_rss_kb: u64,
    pub attention_count: usize,
    pub running_count: usize,
    pub active_conversation_id: Option<String>,
    pub hooks_installed: bool,
}

impl DashboardSnapshot {
    /// Count managed open conversations that are currently running or awaiting attention.
    pub fn managed_active_count(&self) -> usize {
        self.conversations
            .iter()
            .filter(|it| {
                it.is_managed_open
                    && matches!(
                        it.status,
                        ConversationStatus::Running | ConversationStatus::Attention
                    )
            })
            .count()
    }
}
