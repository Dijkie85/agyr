//! Main Ratatui sidebar application for agyr.

use crate::config::{
    AppConfig, AppPaths, DEFAULT_CLI_PROJECT_ID, OUTSIDE_PROJECT_ID, UIStatePatch, load_app_config,
    load_ui_state, update_ui_state,
};
use crate::models::{
    AttentionReason, ConversationItem, ConversationStatus, DashboardSnapshot, GroupMode,
};
use crate::readers::database::search_conversations_fts;
use crate::readers::models_list::{resolve_model_options, spawn_models_refresh};
use crate::readers::projects::list_local_repos;
use crate::state::StateCollector;
use crate::tmux_manager::{NewConvRequest, TmuxBackend};
use crate::ui::modals::{
    ConfirmKind, ConfirmModalState, HelpState, ModalAction, NewConversationChoice,
    NewConversationState, QuitChoice, QuitModalState,
};
use crate::ui::notifications::send_terminal_alert;
use crate::ui::theme::{
    BG_ATT_GROUP, BG_ATT_HL_FOCUSED, BG_ATT_HL_UNFOCUSED, BG_ATT_ROW, BG_BTN, BG_BTN_FULLTEXT,
    BG_GROUP, BG_HL_FOCUSED, BG_HL_UNFOCUSED, BG_HOVER, BG_INPUT_FOCUS, BG_PREVIEW, BG_SCREEN,
    BG_SURFACE, BORDER_DEFAULT, BORDER_SUBTLE, FG_BLUE, FG_BLUE_LIGHT, FG_BODY, FG_DIM, FG_GREEN,
    FG_GREEN_BORDER, FG_GREEN_BRIGHT, FG_HL_SUB, FG_HL_TEXT, FG_MUTED, FG_ORANGE, FG_ORANGE_LIGHT,
    FG_PRIMARY, FG_STAR, FG_WHITE, FG_YELLOW, attention_label, format_ram_mb, format_relative_time,
    render_shimmer_title, status_icon_parts, truncate_spans_to_width, truncate_str_to_width,
    visible_input_window,
};
use crossterm::event::{
    self, DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture, Event,
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarFocus {
    List,
    Search,
}

#[derive(Debug, Clone)]
pub enum ActiveModal {
    Confirm(ConfirmModalState),
    NewConversation(NewConversationState),
    Help(HelpState),
    Quit(QuitModalState),
}

#[derive(Debug, Clone)]
pub struct GroupSummary {
    pub header_spans: Vec<Span<'static>>,
    pub body_text: String,
}

#[derive(Debug, Clone)]
pub enum ListRow {
    GroupHeader {
        group_key: String,
        title: String,
        count: usize,
        collapsed: bool,
        is_attention: bool,
        extra_badge: String,
        summary: GroupSummary,
    },
    Conversation {
        item: ConversationItem,
        show_project: bool,
    },
}

impl ListRow {
    pub fn has_subline(&self) -> bool {
        match self {
            ListRow::GroupHeader { .. } => false,
            ListRow::Conversation { item, show_project } => {
                (*show_project && !item.project_name.is_empty())
                    || item.status == ConversationStatus::Attention
            }
        }
    }

    /// Total terminal lines occupied by this row, including top margin for headers.
    pub fn total_height(&self) -> usize {
        match self {
            ListRow::GroupHeader { .. } => 2, // 1 blank margin-top + 1 header line
            ListRow::Conversation { .. } => {
                if self.has_subline() {
                    2
                } else {
                    1
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StructureSig {
    group_mode: GroupMode,
    show_pinned_section: bool,
    groups: Vec<(String, bool, Vec<String>)>,
}

#[derive(Debug, Clone)]
pub struct ToastMessage {
    pub text: String,
    pub is_error: bool,
    pub expires_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKind {
    NewConversation,
    Help,
    Quit,
}

/// Side-effect commands emitted by SidebarApp for the runtime loop to execute asynchronously.
#[derive(Debug, Clone)]
pub enum SideEffect {
    TriggerPoll {
        force_render: bool,
    },
    ScheduleFts {
        query: String,
    },
    OpenPopup {
        kind: PopupKind,
        preselect_project_id: Option<String>,
    },
}

#[derive(Debug, Default, Clone, Copy)]
struct HitAreas {
    search_input: Rect,
    search_scope_btn: Rect,
    list_area: Rect,
    preview_area: Rect,
}

/// Pure state & renderer for the agyr sidebar (testable with Ratatui TestBackend).
pub struct SidebarApp {
    pub paths: AppPaths,
    pub app_config: AppConfig,
    pub tmux: Option<Arc<dyn TmuxBackend>>,
    pub collector: Arc<StateCollector>,
    pub poll_interval: f64,
    pub enable_notifications: bool,
    pub search_debounce: f64,

    pub group_mode: GroupMode,
    pub search_query: String,
    pub search_cursor: usize,
    pub fulltext_search: bool,
    pub show_subagents: bool,
    pub show_pinned_section: bool,
    pub show_preview: bool,
    pub collapsed_groups: HashSet<String>,
    pub last_model: String,
    pub last_mode: String,

    pub focus: SidebarFocus,
    pub terminal_focused: bool,
    pub snapshot: DashboardSnapshot,
    pub rows: Vec<ListRow>,
    pub cursor_index: usize,
    pub scroll_y: usize,
    pub hovered_row_idx: Option<usize>,
    pub preview_scroll: u16,
    pub spinner_frame: usize,
    pub popup_active: bool,
    pub active_modal: Option<ActiveModal>,
    pub toast: Option<ToastMessage>,

    pub fts_match_ids: Option<HashSet<String>>,
    pub selected_conv_id: Option<String>,
    pub selected_group_key: Option<String>,
    last_structure_sig: Option<StructureSig>,
    pub snapshot_seq: u64,
    pub applied_seq: u64,
    notified_attention: HashMap<String, (AttentionReason, String)>,
    initial_poll_done: bool,

    hit: HitAreas,
    /// Maps each visible Y line inside `hit.list_area` to its `rows` index (None for margin/blank).
    rendered_line_map: Vec<Option<usize>>,
    pub pending_effects: Vec<SideEffect>,
    pub dirty: bool,
}

impl SidebarApp {
    pub fn new(
        paths: AppPaths,
        tmux: Option<Arc<dyn TmuxBackend>>,
        app_config: Option<AppConfig>,
        poll_interval: Option<f64>,
        enable_notifications: Option<bool>,
        search_debounce: f64,
    ) -> Self {
        let cfg = app_config.unwrap_or_else(|| load_app_config(&paths));
        let collector = Arc::new(StateCollector::new(paths.clone(), tmux.clone()));
        let ui_state = load_ui_state(&paths.ui_state_path());

        let effective_poll = poll_interval.unwrap_or(cfg.poll_interval_seconds);
        let effective_notif = enable_notifications.unwrap_or(cfg.notifications_enabled);

        Self {
            paths,
            app_config: cfg,
            tmux,
            collector,
            poll_interval: effective_poll,
            enable_notifications: effective_notif,
            search_debounce: search_debounce.max(0.0),

            group_mode: GroupMode::from_str_lossy(&ui_state.group_mode),
            search_query: String::new(),
            search_cursor: 0,
            fulltext_search: ui_state.fulltext_search,
            show_subagents: ui_state.show_subagents,
            show_pinned_section: ui_state.show_pinned_section,
            show_preview: ui_state.show_preview,
            collapsed_groups: ui_state.collapsed_groups.into_iter().collect(),
            last_model: ui_state.last_model,
            last_mode: ui_state.last_mode,

            focus: SidebarFocus::List,
            terminal_focused: true,
            snapshot: DashboardSnapshot::default(),
            rows: Vec::new(),
            cursor_index: 0,
            scroll_y: 0,
            hovered_row_idx: None,
            preview_scroll: 0,
            spinner_frame: 0,
            popup_active: false,
            active_modal: None,
            toast: None,

            fts_match_ids: None,
            selected_conv_id: None,
            selected_group_key: None,
            last_structure_sig: None,
            snapshot_seq: 0,
            applied_seq: 0,
            notified_attention: HashMap::new(),
            initial_poll_done: false,

            hit: HitAreas::default(),
            rendered_line_map: Vec::new(),
            pending_effects: Vec::new(),
            dirty: true,
        }
    }

    pub fn notify(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some(ToastMessage {
            text: msg.into(),
            is_error,
            expires_at: Instant::now() + Duration::from_secs(2),
        });
        self.dirty = true;
    }

    pub fn clear_expired_toast(&mut self) -> bool {
        if let Some(ref t) = self.toast
            && Instant::now() >= t.expires_at
        {
            self.toast = None;
            self.dirty = true;
            return true;
        }
        false
    }

    pub fn has_running_rows(&self) -> bool {
        self.rows.iter().any(|r| {
            matches!(
                r,
                ListRow::Conversation { item, .. } if item.status == ConversationStatus::Running
            )
        })
    }

    pub fn adaptive_preview_height(terminal_height: u16) -> u16 {
        if terminal_height < 22 {
            4
        } else if terminal_height < 34 {
            6
        } else {
            8
        }
    }

    fn persist_ui_state(&self) {
        let mut collapsed: Vec<String> = self.collapsed_groups.iter().cloned().collect();
        collapsed.sort();
        update_ui_state(
            &self.paths.ui_state_path(),
            UIStatePatch {
                group_mode: Some(self.group_mode.as_str().to_string()),
                show_preview: Some(self.show_preview),
                show_pinned_section: Some(self.show_pinned_section),
                show_subagents: Some(self.show_subagents),
                fulltext_search: Some(self.fulltext_search),
                collapsed_groups: Some(collapsed),
                ..Default::default()
            },
        );
    }

    pub fn tick_animation(&mut self) {
        if !self.app_config.animations_enabled
            || !self.has_running_rows()
            || self.active_modal.is_some()
            || self.popup_active
        {
            return;
        }
        self.spinner_frame = (self.spinner_frame + 1) % 10000;
        self.dirty = true;
    }

    pub fn refresh_state_sync(&mut self, force_render: bool) {
        self.snapshot_seq += 1;
        let seq = self.snapshot_seq;
        let query = self.search_query.trim().to_string();
        let snapshot = self.collector.collect(self.selected_conv_id.as_deref());
        let fts_ids = if !query.is_empty() && self.fulltext_search {
            Some(search_conversations_fts(&self.paths.db_path(), &query))
        } else {
            None
        };
        self.apply_collected_snapshot(seq, snapshot, fts_ids, &query, force_render);
    }

    pub fn apply_collected_snapshot(
        &mut self,
        seq: u64,
        snapshot: DashboardSnapshot,
        fts_ids: Option<HashSet<String>>,
        fts_query: &str,
        force_render: bool,
    ) {
        if seq <= self.applied_seq {
            return;
        }
        self.applied_seq = seq;
        self.snapshot = snapshot;
        if fts_query == self.search_query.trim() {
            self.fts_match_ids = if self.fulltext_search && !fts_query.is_empty() {
                fts_ids
            } else {
                None
            };
        }
        self.handle_attention_notifications();
        self.rebuild_rows(force_render);
        self.initial_poll_done = true;
        self.dirty = true;
    }

    pub fn apply_fts_hits(&mut self, query: &str, hits: HashSet<String>) {
        if query != self.search_query.trim() || !self.fulltext_search {
            return;
        }
        self.fts_match_ids = Some(hits);
        self.rebuild_rows(false);
        self.dirty = true;
    }

    fn handle_attention_notifications(&mut self) {
        let mut current_attention: HashMap<String, (AttentionReason, String)> = HashMap::new();
        for it in &self.snapshot.conversations {
            if it.is_subagent || it.archived {
                continue;
            }
            if it.status == ConversationStatus::Attention {
                let key = (it.attention_reason, it.attention_detail.clone());
                let prev = self.notified_attention.get(&it.conversation_id);
                if self.initial_poll_done
                    && self.enable_notifications
                    && !it.is_active_right_pane
                    && prev != Some(&key)
                {
                    let ttys = self
                        .tmux
                        .as_ref()
                        .map(|t| t.get_client_ttys())
                        .unwrap_or_default();
                    let reason_text = attention_label(it.attention_reason);
                    let detail = if it.attention_detail.is_empty() {
                        reason_text
                    } else {
                        it.attention_detail.as_str()
                    };
                    send_terminal_alert(&ttys, &format!("Antigravity · {}", it.title), detail);
                }
                current_attention.insert(it.conversation_id.clone(), key);
            }
        }
        self.notified_attention = current_attention;
    }

    fn filter_conversations(&self) -> Vec<ConversationItem> {
        let query = self.search_query.trim().to_lowercase();
        let mut visible = Vec::new();
        for it in &self.snapshot.conversations {
            if it.archived {
                continue;
            }
            if it.is_subagent && !self.show_subagents {
                continue;
            }
            if !query.is_empty() {
                let title_match = it.title.to_lowercase().contains(&query)
                    || it.project_name.to_lowercase().contains(&query)
                    || it.preview.to_lowercase().contains(&query);
                let fts_match = self.fulltext_search
                    && self
                        .fts_match_ids
                        .as_ref()
                        .is_some_and(|ids| ids.contains(&it.conversation_id));
                if !title_match && !fts_match {
                    continue;
                }
            }
            visible.push(it.clone());
        }
        visible
    }

    fn build_sections(
        &self,
        items: &[ConversationItem],
    ) -> Vec<(String, String, Vec<ConversationItem>, bool, String)> {
        let mut sections = Vec::new();

        if self.group_mode == GroupMode::Status {
            let buckets = [
                (
                    "status:attention",
                    "Needs attention",
                    ConversationStatus::Attention,
                    true,
                ),
                (
                    "status:running",
                    "Running",
                    ConversationStatus::Running,
                    false,
                ),
                ("status:unread", "Unread", ConversationStatus::Unread, false),
                ("status:idle", "Idle", ConversationStatus::Idle, false),
            ];
            for (key, label, st, is_att) in buckets {
                let mut group_items: Vec<ConversationItem> =
                    items.iter().filter(|it| it.status == st).cloned().collect();
                if group_items.is_empty() {
                    continue;
                }
                group_items.sort_by(|a, b| {
                    let a_ts = a
                        .last_modified_time
                        .map(|t| t.timestamp_nanos_opt().unwrap_or(0))
                        .unwrap_or(0);
                    let b_ts = b
                        .last_modified_time
                        .map(|t| t.timestamp_nanos_opt().unwrap_or(0))
                        .unwrap_or(0);
                    (!a.pinned, !a.is_managed_open, std::cmp::Reverse(a_ts)).cmp(&(
                        !b.pinned,
                        !b.is_managed_open,
                        std::cmp::Reverse(b_ts),
                    ))
                });
                sections.push((
                    key.to_string(),
                    label.to_string(),
                    group_items,
                    is_att,
                    String::new(),
                ));
            }
            return sections;
        }

        // GroupMode::Project
        let attention_items: Vec<ConversationItem> = items
            .iter()
            .filter(|it| it.status == ConversationStatus::Attention)
            .cloned()
            .collect();
        let attention_ids: HashSet<String> = attention_items
            .iter()
            .map(|it| it.conversation_id.clone())
            .collect();
        if !attention_items.is_empty() {
            sections.push((
                "top:attention".to_string(),
                "Needs attention".to_string(),
                attention_items,
                true,
                String::new(),
            ));
        }

        let running_items: Vec<ConversationItem> = items
            .iter()
            .filter(|it| {
                it.status == ConversationStatus::Running
                    && !attention_ids.contains(&it.conversation_id)
            })
            .cloned()
            .collect();
        let running_ids: HashSet<String> = running_items
            .iter()
            .map(|it| it.conversation_id.clone())
            .collect();
        if !running_items.is_empty() {
            sections.push((
                "top:running".to_string(),
                "Running".to_string(),
                running_items,
                false,
                String::new(),
            ));
        }

        let mut excluded_ids: HashSet<String> =
            attention_ids.union(&running_ids).cloned().collect();
        if self.show_pinned_section {
            let pinned_items: Vec<ConversationItem> = items
                .iter()
                .filter(|it| it.pinned && !excluded_ids.contains(&it.conversation_id))
                .cloned()
                .collect();
            if !pinned_items.is_empty() {
                for it in &pinned_items {
                    excluded_ids.insert(it.conversation_id.clone());
                }
                sections.push((
                    "top:pinned".to_string(),
                    "Pinned".to_string(),
                    pinned_items,
                    false,
                    String::new(),
                ));
            }
        }

        // Preserve insertion order of projects (OrderedDict semantics)
        let mut proj_order: Vec<String> = Vec::new();
        let mut by_project: HashMap<String, (String, Vec<ConversationItem>)> = HashMap::new();
        for it in items {
            if excluded_ids.contains(&it.conversation_id) {
                continue;
            }
            let pkey = format!("proj:{}", it.project_id);
            if !by_project.contains_key(&pkey) {
                proj_order.push(pkey.clone());
                by_project.insert(pkey.clone(), (it.project_name.clone(), Vec::new()));
            }
            if let Some(entry) = by_project.get_mut(&pkey) {
                entry.1.push(it.clone());
            }
        }

        for pkey in proj_order {
            if let Some((pname, pitems)) = by_project.remove(&pkey) {
                sections.push((pkey, pname, pitems, false, String::new()));
            }
        }
        sections
    }

    fn compute_group_summary(
        group_key: &str,
        label: &str,
        group_items: &[ConversationItem],
    ) -> GroupSummary {
        let total = group_items.len();
        let open_count = group_items.iter().filter(|it| it.is_managed_open).count();
        let running_count = group_items
            .iter()
            .filter(|it| it.status == ConversationStatus::Running)
            .count();
        let att_count = group_items
            .iter()
            .filter(|it| it.status == ConversationStatus::Attention)
            .count();
        let unread_count = group_items
            .iter()
            .filter(|it| it.status == ConversationStatus::Unread)
            .count();

        let prefix = if group_key.starts_with("proj:") {
            "Project"
        } else {
            "Group"
        };
        let conv_word = if total == 1 {
            "conversation"
        } else {
            "conversations"
        };
        let header_spans = vec![
            Span::styled(
                format!("{} · {}", prefix, label),
                Style::default().fg(FG_BLUE).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" ({})", total), Style::default().fg(FG_MUTED)),
        ];

        let mut stats = vec![format!("{} {}", total, conv_word)];
        if open_count > 0 {
            stats.push(format!("{} open", open_count));
        }
        if running_count > 0 {
            stats.push(format!("{} running", running_count));
        }
        if att_count > 0 {
            stats.push(format!("{} awaiting attention", att_count));
        }
        if unread_count > 0 {
            stats.push(format!("{} unread", unread_count));
        }

        let mut lines = vec![stats.join(" · ")];
        if let Some(latest) = group_items.iter().max_by_key(|it| {
            it.last_modified_time
                .map(|t| t.timestamp_nanos_opt().unwrap_or(0))
                .unwrap_or(0)
        }) {
            let rel = format_relative_time(latest.last_modified_time, None);
            let rel_part = if rel.is_empty() {
                String::new()
            } else {
                format!(" ({})", rel)
            };
            let title_short: String = latest.title.chars().take(90).collect();
            lines.push(format!("Latest: {}{}", title_short, rel_part));
        }

        GroupSummary {
            header_spans,
            body_text: lines.join("\n"),
        }
    }

    pub fn rebuild_rows(&mut self, force: bool) {
        let visible = self.filter_conversations();
        let sections = self.build_sections(&visible);
        let searching = !self.search_query.trim().is_empty();
        let show_project_sub = self.group_mode == GroupMode::Status;

        let mut new_rows: Vec<ListRow> = Vec::new();
        let mut groups_sig: Vec<(String, bool, Vec<String>)> = Vec::new();

        for (key, label, group_items, is_att, extra) in sections {
            let collapsed = self.collapsed_groups.contains(&key) && !searching;
            let summary = Self::compute_group_summary(&key, &label, &group_items);
            new_rows.push(ListRow::GroupHeader {
                group_key: key.clone(),
                title: label,
                count: group_items.len(),
                collapsed,
                is_attention: is_att,
                extra_badge: extra,
                summary,
            });
            let mut visible_ids = Vec::new();
            if !collapsed {
                let show_proj = show_project_sub
                    || matches!(key.as_str(), "top:attention" | "top:running" | "top:pinned");
                for it in group_items {
                    visible_ids.push(it.conversation_id.clone());
                    new_rows.push(ListRow::Conversation {
                        item: it,
                        show_project: show_proj,
                    });
                }
            }
            groups_sig.push((key, collapsed, visible_ids));
        }

        let new_sig = StructureSig {
            group_mode: self.group_mode,
            show_pinned_section: self.show_pinned_section,
            groups: groups_sig,
        };

        if new_rows.is_empty() {
            self.rows.clear();
            self.cursor_index = 0;
            self.scroll_y = 0;
            self.last_structure_sig = Some(new_sig);
            return;
        }

        let same_structure = !force
            && self.last_structure_sig.as_ref() == Some(&new_sig)
            && self.rows.len() == new_rows.len();

        if same_structure {
            // In-place update: preserve cursor_index and scroll_y without jump!
            self.rows = new_rows;
            self.sync_selected_identity();
            return;
        }

        // Structural rebuild: preserve cursor target (conversation or group header) & scroll_y
        let prev_conv_id = self.selected_conv_id.clone();
        let prev_group_key = self.selected_group_key.clone();
        let prev_index = self.cursor_index;

        let mut new_selected_idx: Option<usize> = None;
        let mut first_conv_idx: Option<usize> = None;

        for (idx, row) in new_rows.iter().enumerate() {
            match row {
                ListRow::GroupHeader { group_key, .. } => {
                    if prev_conv_id.is_none()
                        && prev_group_key.as_deref() == Some(group_key.as_str())
                    {
                        new_selected_idx = Some(idx);
                    }
                }
                ListRow::Conversation { item, .. } => {
                    if first_conv_idx.is_none() {
                        first_conv_idx = Some(idx);
                    }
                    if prev_conv_id.as_deref() == Some(item.conversation_id.as_str()) {
                        new_selected_idx = Some(idx);
                    }
                }
            }
        }

        let total = new_rows.len();
        self.rows = new_rows;
        self.last_structure_sig = Some(new_sig);
        self.cursor_index = if let Some(idx) = new_selected_idx {
            idx
        } else if prev_conv_id.is_none() && prev_group_key.is_none() {
            first_conv_idx.unwrap_or(0)
        } else {
            prev_index.min(total - 1)
        };
        self.sync_selected_identity();
    }

    fn sync_selected_identity(&mut self) {
        match self.rows.get(self.cursor_index) {
            Some(ListRow::Conversation { item, .. }) => {
                self.selected_conv_id = Some(item.conversation_id.clone());
                self.selected_group_key = None;
            }
            Some(ListRow::GroupHeader { group_key, .. }) => {
                self.selected_group_key = Some(group_key.clone());
                self.selected_conv_id = None;
            }
            None => {}
        }
    }

    pub fn highlighted_row(&self) -> Option<&ListRow> {
        self.rows.get(self.cursor_index)
    }

    pub fn highlighted_conversation(&self) -> Option<&ConversationItem> {
        match self.highlighted_row()? {
            ListRow::Conversation { item, .. } => Some(item),
            ListRow::GroupHeader { .. } => None,
        }
    }

    fn current_cursor_project_id(&self) -> Option<String> {
        match self.highlighted_row()? {
            ListRow::Conversation { item, .. } => Some(item.project_id.clone()),
            ListRow::GroupHeader { group_key, .. } => {
                group_key.strip_prefix("proj:").map(ToString::to_string)
            }
        }
    }

    fn can_use_tmux_popup(&self) -> bool {
        self.tmux
            .as_ref()
            .is_some_and(|t| t.supports_popups() && !t.get_client_ttys().is_empty())
    }

    pub fn push_inapp_new_modal(&mut self, preselect_project_id: Option<&str>) {
        let ui_state = load_ui_state(&self.paths.ui_state_path());
        self.last_model = ui_state.last_model;
        self.last_mode = ui_state.last_mode;
        let registered_paths: HashSet<PathBuf> = self
            .snapshot
            .projects
            .iter()
            .filter_map(|p| p.folder_path.clone())
            .collect();
        let extra_repos = list_local_repos(&self.paths.repos_dir, &registered_paths);
        let (model_options, _) = resolve_model_options(&self.paths, &self.app_config);
        let state = NewConversationState::with_models(
            &self.snapshot.projects,
            &extra_repos,
            &self.paths.home,
            preselect_project_id,
            &self.last_model,
            &self.last_mode,
            model_options,
        );
        self.active_modal = Some(ActiveModal::NewConversation(state));
        self.dirty = true;
    }

    pub fn push_inapp_help_modal(&mut self) {
        self.active_modal = Some(ActiveModal::Help(HelpState::new(
            self.paths.config_file_path(),
        )));
        self.dirty = true;
    }

    pub fn push_inapp_quit_modal(&mut self) {
        let open_count = self.snapshot.managed_open_count;
        let active_count = self
            .snapshot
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
        self.active_modal = Some(ActiveModal::Quit(QuitModalState::new(
            open_count,
            active_count,
        )));
        self.dirty = true;
    }

    fn ensure_cursor_visible(&mut self, viewport_height: usize) {
        if self.rows.is_empty() || viewport_height == 0 {
            self.scroll_y = 0;
            return;
        }
        let mut y = 0usize;
        let mut target_top = 0usize;
        let mut target_bottom = 0usize;
        for (i, row) in self.rows.iter().enumerate() {
            let h = row.total_height();
            if i == self.cursor_index {
                // Skip leading margin line for group header when scrolling up
                target_top = match row {
                    ListRow::GroupHeader { .. } => y + 1,
                    ListRow::Conversation { .. } => y,
                };
                target_bottom = y + h;
                break;
            }
            y += h;
        }
        let total_lines: usize = self.rows.iter().map(ListRow::total_height).sum();
        let max_scroll = total_lines.saturating_sub(viewport_height);

        if target_top < self.scroll_y {
            self.scroll_y = target_top;
        } else if target_bottom > self.scroll_y + viewport_height {
            self.scroll_y = target_bottom.saturating_sub(viewport_height);
        }
        self.scroll_y = self.scroll_y.min(max_scroll);
    }

    fn move_cursor(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let max_idx = self.rows.len() - 1;
        let next = (self.cursor_index as isize + delta).clamp(0, max_idx as isize) as usize;
        if next != self.cursor_index {
            self.cursor_index = next;
            self.preview_scroll = 0;
            self.sync_selected_identity();
            let vh = self.hit.list_area.height as usize;
            if vh > 0 {
                self.ensure_cursor_visible(vh);
            }
            self.dirty = true;
        }
    }

    pub fn set_cursor_index(&mut self, idx: usize) {
        if self.rows.is_empty() {
            return;
        }
        self.cursor_index = idx.min(self.rows.len() - 1);
        self.preview_scroll = 0;
        self.sync_selected_identity();
        let vh = self.hit.list_area.height as usize;
        if vh > 0 {
            self.ensure_cursor_visible(vh);
        }
        self.dirty = true;
    }

    fn open_conversation(&mut self, item: ConversationItem) {
        self.selected_conv_id = Some(item.conversation_id.clone());
        self.selected_group_key = None;
        self.collector.mark_viewed(&item.conversation_id);
        if let Some(ref tmux) = self.tmux
            && let Err(err) = tmux
                .open_or_switch_conversation(&item.conversation_id, item.workspace_path.as_deref())
        {
            self.notify(err, true);
            return;
        }
        self.refresh_state_sync(false);
    }

    fn toggle_group(&mut self, group_key: &str) {
        self.selected_group_key = Some(group_key.to_string());
        self.selected_conv_id = None;
        if self.collapsed_groups.contains(group_key) {
            self.collapsed_groups.remove(group_key);
        } else {
            self.collapsed_groups.insert(group_key.to_string());
        }
        self.persist_ui_state();
        self.rebuild_rows(false);
        self.dirty = true;
    }

    fn on_search_changed(&mut self) {
        let q = self.search_query.trim().to_string();
        if q.is_empty() {
            self.fts_match_ids = None;
        } else if self.fulltext_search {
            if self.search_debounce <= 0.0 {
                self.fts_match_ids = Some(search_conversations_fts(&self.paths.db_path(), &q));
            } else {
                self.pending_effects
                    .push(SideEffect::ScheduleFts { query: q });
            }
        } else {
            self.fts_match_ids = None;
        }
        self.rebuild_rows(false);
        self.dirty = true;
    }

    pub fn action_toggle_group_mode(&mut self) {
        self.group_mode = match self.group_mode {
            GroupMode::Project => GroupMode::Status,
            GroupMode::Status => GroupMode::Project,
        };
        self.persist_ui_state();
        self.rebuild_rows(false);
        self.dirty = true;
    }

    pub fn action_toggle_fulltext_search(&mut self) {
        self.fulltext_search = !self.fulltext_search;
        self.persist_ui_state();
        let q = self.search_query.trim().to_string();
        if !q.is_empty() && self.fulltext_search {
            if self.search_debounce <= 0.0 {
                self.fts_match_ids = Some(search_conversations_fts(&self.paths.db_path(), &q));
            } else {
                self.pending_effects
                    .push(SideEffect::ScheduleFts { query: q });
            }
        } else {
            self.fts_match_ids = None;
        }
        self.rebuild_rows(false);
        self.dirty = true;
    }

    pub fn action_toggle_preview(&mut self) {
        self.show_preview = !self.show_preview;
        self.persist_ui_state();
        self.dirty = true;
    }

    pub fn action_toggle_subagents(&mut self) {
        self.show_subagents = !self.show_subagents;
        self.persist_ui_state();
        self.rebuild_rows(false);
        self.dirty = true;
    }

    pub fn action_toggle_pinned_section(&mut self) {
        self.show_pinned_section = !self.show_pinned_section;
        self.persist_ui_state();
        let msg = if self.show_pinned_section {
            "Pinned section visible."
        } else {
            "Pinned conversations shown inside each project."
        };
        self.notify(msg, false);
        self.rebuild_rows(false);
    }

    pub fn action_jump_attention(&mut self) {
        let attention_indices: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| match r {
                ListRow::Conversation { item, .. }
                    if item.status == ConversationStatus::Attention =>
                {
                    Some(i)
                }
                _ => None,
            })
            .collect();
        if attention_indices.is_empty() {
            self.notify("No conversations awaiting attention.", false);
            return;
        }
        let next = attention_indices
            .iter()
            .copied()
            .find(|&i| i > self.cursor_index)
            .unwrap_or(attention_indices[0]);
        self.focus = SidebarFocus::List;
        self.set_cursor_index(next);
    }

    fn resolve_direct_project_target(&self) -> Option<NewConvRequest> {
        match self.highlighted_row()? {
            ListRow::Conversation { item, .. } => {
                let pid = item.project_id.as_str();
                if pid.is_empty() || pid == OUTSIDE_PROJECT_ID || pid == DEFAULT_CLI_PROJECT_ID {
                    return None;
                }
                if let Some(proj) = self.snapshot.projects.iter().find(|p| p.id == pid) {
                    let cwd = proj
                        .folder_path
                        .clone()
                        .or_else(|| item.workspace_path.clone())
                        .unwrap_or_else(|| self.paths.home.clone());
                    return Some(NewConvRequest {
                        cwd,
                        project: Some(proj.id.clone()),
                        project_name: Some(proj.name.clone()),
                        new_project: false,
                        model: None,
                        mode: None,
                    });
                }
                if let Some(folder_name) = pid.strip_prefix("folder:") {
                    let cwd = item
                        .workspace_path
                        .clone()
                        .unwrap_or_else(|| self.paths.repos_dir.join(folder_name));
                    return Some(NewConvRequest {
                        cwd,
                        project: None,
                        project_name: Some(item.project_name.clone()),
                        new_project: false,
                        model: None,
                        mode: None,
                    });
                }
                // Unregistered/deleted project ID -> open selector instead of passing stale --project
                None
            }
            ListRow::GroupHeader {
                group_key, title, ..
            } => {
                let pid = group_key.strip_prefix("proj:")?;
                if pid.is_empty() || pid == OUTSIDE_PROJECT_ID || pid == DEFAULT_CLI_PROJECT_ID {
                    return None;
                }
                if let Some(proj) = self.snapshot.projects.iter().find(|p| p.id == pid) {
                    let cwd = proj
                        .folder_path
                        .clone()
                        .unwrap_or_else(|| self.paths.home.clone());
                    return Some(NewConvRequest {
                        cwd,
                        project: Some(proj.id.clone()),
                        project_name: Some(proj.name.clone()),
                        new_project: false,
                        model: None,
                        mode: None,
                    });
                }
                if let Some(folder_name) = pid.strip_prefix("folder:") {
                    return Some(NewConvRequest {
                        cwd: self.paths.repos_dir.join(folder_name),
                        project: None,
                        project_name: Some(title.clone()),
                        new_project: false,
                        model: None,
                        mode: None,
                    });
                }
                None
            }
        }
    }

    fn start_direct_new_conversation(&mut self, req: NewConvRequest) {
        if let Some(ref tmux) = self.tmux {
            match tmux.start_new_conversation(&req) {
                Ok((_pane_id, pending_id)) => {
                    self.selected_conv_id = Some(pending_id);
                    self.selected_group_key = None;
                }
                Err(err) => {
                    self.notify(err, true);
                    return;
                }
            }
        }
        self.refresh_state_sync(false);
    }

    pub fn action_new_conversation(&mut self) {
        if let Some(req) = self.resolve_direct_project_target() {
            self.start_direct_new_conversation(req);
            return;
        }
        self.action_new_conversation_modal();
    }

    pub fn action_new_conversation_modal(&mut self) {
        let preselect = self.current_cursor_project_id();
        if self.can_use_tmux_popup() {
            self.pending_effects.push(SideEffect::OpenPopup {
                kind: PopupKind::NewConversation,
                preselect_project_id: preselect,
            });
            return;
        }
        self.push_inapp_new_modal(preselect.as_deref());
    }

    pub fn action_show_help(&mut self) {
        if self.can_use_tmux_popup() {
            self.pending_effects.push(SideEffect::OpenPopup {
                kind: PopupKind::Help,
                preselect_project_id: None,
            });
            return;
        }
        self.push_inapp_help_modal();
    }

    pub fn action_quit(&mut self) {
        if self.can_use_tmux_popup() {
            self.pending_effects.push(SideEffect::OpenPopup {
                kind: PopupKind::Quit,
                preselect_project_id: None,
            });
            return;
        }
        self.push_inapp_quit_modal();
    }

    fn finish_quit_modal(&mut self, choice: Option<QuitChoice>) {
        let Some(choice) = choice else {
            return;
        };
        if let Some(ref tmux) = self.tmux {
            match choice {
                QuitChoice::Detach => {
                    if !tmux.detach_client() {
                        self.notify("Could not detach session.", true);
                    }
                }
                QuitChoice::QuitAll => {
                    if !tmux.kill_session() {
                        self.notify("Could not stop agyr session.", true);
                    }
                }
            }
        }
    }

    pub fn action_close_selected(&mut self) {
        let Some(item) = self.highlighted_conversation().cloned() else {
            return;
        };
        if !item.is_managed_open {
            self.notify("This conversation has no open session here.", false);
            return;
        }
        if matches!(
            item.status,
            ConversationStatus::Running | ConversationStatus::Attention
        ) {
            self.active_modal = Some(ActiveModal::Confirm(ConfirmModalState::close_active(item)));
            self.dirty = true;
            return;
        }
        self.perform_close(&item);
    }

    fn perform_close(&mut self, item: &ConversationItem) {
        if let Some(ref tmux) = self.tmux
            && tmux.close_conversation_pane(&item.conversation_id)
        {
            let short: String = item.title.chars().take(32).collect();
            self.notify(format!("Session closed: {}", short), false);
        }
        self.refresh_state_sync(false);
    }

    pub fn action_close_all_open(&mut self) {
        let open_items: Vec<&ConversationItem> = self
            .snapshot
            .conversations
            .iter()
            .filter(|it| it.is_managed_open)
            .collect();
        if open_items.is_empty() {
            self.notify("No open sessions to close.", false);
            return;
        }
        let active_count = open_items
            .iter()
            .filter(|it| {
                matches!(
                    it.status,
                    ConversationStatus::Running | ConversationStatus::Attention
                )
            })
            .count();
        let total = open_items.len();
        let body = if active_count > 0 {
            format!(
                "This will close {} open sessions ({} running or awaiting response).\nContinue?",
                total, active_count
            )
        } else {
            format!(
                "This will close {} open background sessions.\nContinue?",
                total
            )
        };
        self.active_modal = Some(ActiveModal::Confirm(ConfirmModalState::new(
            "Close all sessions".to_string(),
            body,
            "Close all".to_string(),
            ConfirmKind::CloseAll,
        )));
        self.dirty = true;
    }

    fn perform_close_all(&mut self) {
        if let Some(ref tmux) = self.tmux {
            let closed = tmux.close_all_conversation_panes();
            self.notify(format!("Closed {} open sessions.", closed), false);
        }
        self.refresh_state_sync(false);
    }

    pub fn action_unpin_selected(&mut self) {
        let Some(item) = self.highlighted_conversation().cloned() else {
            return;
        };
        if !item.pinned {
            self.notify("This conversation is not pinned.", false);
            return;
        }
        self.collector.unpin_local(&[item.conversation_id]);
        let short: String = item.title.chars().take(32).collect();
        self.notify(format!("Unpinned in sidebar: {}", short), false);
        self.refresh_state_sync(false);
    }

    pub fn action_unpin_all(&mut self) {
        let pinned_ids: Vec<String> = self
            .snapshot
            .conversations
            .iter()
            .filter(|it| it.pinned && !it.archived)
            .map(|it| it.conversation_id.clone())
            .collect();
        if pinned_ids.is_empty() {
            self.notify("No pinned conversations.", false);
            return;
        }
        let count = pinned_ids.len();
        let body = format!(
            "This will unpin {} conversations in this sidebar.\nThey will remain visible inside their projects.",
            count
        );
        self.active_modal = Some(ActiveModal::Confirm(ConfirmModalState::new(
            "Unpin all".to_string(),
            body,
            "Unpin all".to_string(),
            ConfirmKind::UnpinAll(pinned_ids),
        )));
        self.dirty = true;
    }

    fn perform_unpin_all(&mut self, pinned_ids: &[String]) {
        let count = self.collector.unpin_local(pinned_ids);
        self.notify(
            format!("Unpinned {} conversations in sidebar.", count),
            false,
        );
        self.refresh_state_sync(false);
    }

    fn on_new_conversation_chosen(&mut self, choice: NewConversationChoice) {
        self.last_model = choice.model.clone().unwrap_or_default();
        self.last_mode = choice.mode.clone().unwrap_or_default();
        update_ui_state(
            &self.paths.ui_state_path(),
            UIStatePatch {
                last_model: Some(self.last_model.clone()),
                last_mode: Some(self.last_mode.clone()),
                ..Default::default()
            },
        );
        if let Some(ref tmux) = self.tmux {
            let req = NewConvRequest {
                cwd: choice.cwd,
                project: choice.project,
                project_name: (!choice.project_name.is_empty()).then_some(choice.project_name),
                new_project: choice.new_project,
                model: choice.model,
                mode: choice.mode,
            };
            match tmux.start_new_conversation(&req) {
                Ok((_pane_id, pending_id)) => {
                    self.selected_conv_id = Some(pending_id);
                    self.selected_group_key = None;
                }
                Err(err) => {
                    self.notify(err, true);
                    return;
                }
            }
        }
        self.refresh_state_sync(false);
    }

    fn finish_confirm_modal(&mut self, confirmed: bool, kind: ConfirmKind) {
        if !confirmed {
            return;
        }
        match kind {
            ConfirmKind::CloseOne(item) => self.perform_close(&item),
            ConfirmKind::CloseAll => self.perform_close_all(),
            ConfirmKind::UnpinAll(ids) => self.perform_unpin_all(&ids),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }

        // Route keys to active in-app modal first
        if let Some(mut modal) = self.active_modal.take() {
            match &mut modal {
                ActiveModal::Confirm(st) => match st.handle_key(key) {
                    ModalAction::Continue => {
                        self.active_modal = Some(modal);
                    }
                    ModalAction::Dismiss(res) => {
                        let kind = st.kind.clone();
                        self.finish_confirm_modal(res.unwrap_or(false), kind);
                    }
                },
                ActiveModal::NewConversation(st) => match st.handle_key(key, true) {
                    ModalAction::Continue => {
                        self.active_modal = Some(modal);
                    }
                    ModalAction::Dismiss(Some(choice)) => {
                        self.on_new_conversation_chosen(choice);
                    }
                    ModalAction::Dismiss(None) => {}
                },
                ActiveModal::Help(st) => match st.handle_key(key) {
                    ModalAction::Continue => {
                        self.active_modal = Some(modal);
                    }
                    ModalAction::Dismiss(_) => {}
                },
                ActiveModal::Quit(st) => match st.handle_key(key) {
                    ModalAction::Continue => {
                        self.active_modal = Some(modal);
                    }
                    ModalAction::Dismiss(choice) => {
                        self.finish_quit_modal(choice);
                    }
                },
            }
            self.dirty = true;
            return;
        }

        // Global Ctrl+F / Ctrl+Q (Ctrl+C intentionally ignored so accidental Ctrl+C with
        // focus-follows-mouse never kills the sidebar pane)
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('f') => {
                    self.action_toggle_fulltext_search();
                    return;
                }
                KeyCode::Char('q') => {
                    self.action_quit();
                    return;
                }
                _ => {}
            }
        }

        // Search input focused handling
        if self.focus == SidebarFocus::Search {
            match key.code {
                KeyCode::Esc => {
                    if !self.search_query.is_empty() {
                        self.search_query.clear();
                        self.search_cursor = 0;
                        self.fts_match_ids = None;
                        self.rebuild_rows(false);
                    }
                    self.focus = SidebarFocus::List;
                    self.dirty = true;
                }
                KeyCode::Enter => {
                    self.focus = SidebarFocus::List;
                    self.dirty = true;
                }
                KeyCode::Down => {
                    if !self.rows.is_empty() {
                        self.focus = SidebarFocus::List;
                        self.dirty = true;
                    }
                }
                KeyCode::Backspace => {
                    if self.search_cursor > 0 {
                        let start = char_to_byte_idx(&self.search_query, self.search_cursor - 1);
                        let end = char_to_byte_idx(&self.search_query, self.search_cursor);
                        self.search_query.replace_range(start..end, "");
                        self.search_cursor -= 1;
                        self.on_search_changed();
                    }
                }
                KeyCode::Delete => {
                    let len = self.search_query.chars().count();
                    if self.search_cursor < len {
                        let start = char_to_byte_idx(&self.search_query, self.search_cursor);
                        let end = char_to_byte_idx(&self.search_query, self.search_cursor + 1);
                        self.search_query.replace_range(start..end, "");
                        self.on_search_changed();
                    }
                }
                KeyCode::Left => {
                    self.search_cursor = self.search_cursor.saturating_sub(1);
                    self.dirty = true;
                }
                KeyCode::Right => {
                    let len = self.search_query.chars().count();
                    if self.search_cursor < len {
                        self.search_cursor += 1;
                    }
                    self.dirty = true;
                }
                KeyCode::Home => {
                    self.search_cursor = 0;
                    self.dirty = true;
                }
                KeyCode::End => {
                    self.search_cursor = self.search_query.chars().count();
                    self.dirty = true;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.search_query.clear();
                    self.search_cursor = 0;
                    self.on_search_changed();
                }
                KeyCode::Char(ch)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    let pos = char_to_byte_idx(&self.search_query, self.search_cursor);
                    self.search_query.insert(pos, ch);
                    self.search_cursor += 1;
                    self.on_search_changed();
                }
                _ => {}
            }
            return;
        }

        // List focused handling (ignore Ctrl/Alt modified keys so e.g. Ctrl+X never triggers 'x')
        if key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT)
        {
            return;
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::PageDown => self.move_cursor(8),
            KeyCode::PageUp => self.move_cursor(-8),
            KeyCode::Home => self.set_cursor_index(0),
            KeyCode::End => {
                if !self.rows.is_empty() {
                    self.set_cursor_index(self.rows.len() - 1);
                }
            }
            KeyCode::Enter => match self.highlighted_row().cloned() {
                Some(ListRow::GroupHeader { group_key, .. }) => self.toggle_group(&group_key),
                Some(ListRow::Conversation { item, .. }) => self.open_conversation(item),
                None => {}
            },
            KeyCode::Char(' ') => {
                if let Some(ListRow::GroupHeader { group_key, .. }) =
                    self.highlighted_row().cloned()
                {
                    self.toggle_group(&group_key);
                }
            }
            KeyCode::Left => {
                if let Some(ListRow::GroupHeader { group_key, .. }) =
                    self.highlighted_row().cloned()
                    && !self.collapsed_groups.contains(&group_key)
                {
                    self.toggle_group(&group_key);
                }
            }
            KeyCode::Right => {
                if let Some(ListRow::GroupHeader { group_key, .. }) =
                    self.highlighted_row().cloned()
                    && self.collapsed_groups.contains(&group_key)
                {
                    self.toggle_group(&group_key);
                }
            }
            KeyCode::Char('g') => self.action_toggle_group_mode(),
            KeyCode::Char('/') => {
                self.focus = SidebarFocus::Search;
                self.search_cursor = self.search_query.chars().count();
                self.dirty = true;
            }
            KeyCode::Char('n') => self.action_new_conversation(),
            KeyCode::Char('N') => self.action_new_conversation_modal(),
            KeyCode::Char('?') => self.action_show_help(),
            KeyCode::Char('!') => self.action_jump_attention(),
            KeyCode::Char('x') => self.action_close_selected(),
            KeyCode::Char('X') => self.action_close_all_open(),
            KeyCode::Char('u') => self.action_unpin_selected(),
            KeyCode::Char('U') => self.action_unpin_all(),
            KeyCode::Char('f') => self.action_toggle_pinned_section(),
            KeyCode::Char('p') => self.action_toggle_preview(),
            KeyCode::Char('s') => self.action_toggle_subagents(),
            KeyCode::Char('r') => {
                self.pending_effects
                    .push(SideEffect::TriggerPoll { force_render: true });
            }
            KeyCode::Char('q') => self.action_quit(),
            KeyCode::Esc if !self.search_query.is_empty() => {
                self.search_query.clear();
                self.search_cursor = 0;
                self.fts_match_ids = None;
                self.rebuild_rows(false);
                self.dirty = true;
            }
            _ => {}
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        if let Some(mut modal) = self.active_modal.take() {
            match &mut modal {
                ActiveModal::Confirm(st) => match st.handle_mouse(mouse) {
                    ModalAction::Continue => self.active_modal = Some(modal),
                    ModalAction::Dismiss(res) => {
                        let kind = st.kind.clone();
                        self.finish_confirm_modal(res.unwrap_or(false), kind);
                    }
                },
                ActiveModal::NewConversation(st) => match st.handle_mouse(mouse) {
                    ModalAction::Continue => self.active_modal = Some(modal),
                    ModalAction::Dismiss(Some(choice)) => self.on_new_conversation_chosen(choice),
                    ModalAction::Dismiss(None) => {}
                },
                ActiveModal::Help(st) => match st.handle_mouse(mouse) {
                    ModalAction::Continue => self.active_modal = Some(modal),
                    ModalAction::Dismiss(_) => {}
                },
                ActiveModal::Quit(st) => match st.handle_mouse(mouse) {
                    ModalAction::Continue => self.active_modal = Some(modal),
                    ModalAction::Dismiss(choice) => self.finish_quit_modal(choice),
                },
            }
            self.dirty = true;
            return;
        }

        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Moved => {
                let new_hover = if rect_contains(self.hit.list_area, col, row) {
                    let rel_y = (row - self.hit.list_area.y) as usize;
                    self.rendered_line_map.get(rel_y).copied().flatten()
                } else {
                    None
                };
                if new_hover != self.hovered_row_idx {
                    self.hovered_row_idx = new_hover;
                    self.dirty = true;
                }
            }
            MouseEventKind::ScrollDown => {
                if rect_contains(self.hit.preview_area, col, row) {
                    self.preview_scroll = self.preview_scroll.saturating_add(1);
                    self.dirty = true;
                } else {
                    let total_lines: usize = self.rows.iter().map(ListRow::total_height).sum();
                    let vh = self.hit.list_area.height as usize;
                    let max_scroll = total_lines.saturating_sub(vh);
                    let next = (self.scroll_y + 3).min(max_scroll);
                    if next != self.scroll_y {
                        self.scroll_y = next;
                        self.dirty = true;
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                if rect_contains(self.hit.preview_area, col, row) {
                    self.preview_scroll = self.preview_scroll.saturating_sub(1);
                    self.dirty = true;
                } else if self.scroll_y > 0 {
                    self.scroll_y = self.scroll_y.saturating_sub(3);
                    self.dirty = true;
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if rect_contains(self.hit.search_scope_btn, col, row) {
                    self.action_toggle_fulltext_search();
                } else if rect_contains(self.hit.search_input, col, row) {
                    self.focus = SidebarFocus::Search;
                    self.dirty = true;
                } else if rect_contains(self.hit.list_area, col, row) {
                    self.focus = SidebarFocus::List;
                    let rel_y = (row - self.hit.list_area.y) as usize;
                    if let Some(Some(row_idx)) = self.rendered_line_map.get(rel_y).copied() {
                        self.set_cursor_index(row_idx);
                        match self.rows.get(row_idx).cloned() {
                            Some(ListRow::GroupHeader { group_key, .. }) => {
                                self.toggle_group(&group_key);
                            }
                            Some(ListRow::Conversation { item, .. }) => {
                                self.open_conversation(item);
                            }
                            None => {}
                        }
                    }
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    pub fn render(&mut self, frame: &mut Frame) {
        let area = frame.area();
        // Fill full screen background
        frame.render_widget(
            Block::default().style(Style::default().bg(BG_SCREEN).fg(FG_PRIMARY)),
            area,
        );
        if area.width < 4 || area.height < 6 {
            return;
        }

        let preview_h = if self.show_preview && area.height >= 12 {
            Self::adaptive_preview_height(area.height)
        } else {
            0
        };
        let metrics_h = if area.height >= 7 { 2 } else { 0 };
        let hints_h = if area.height >= 8 { 1 } else { 0 };

        let constraints = vec![
            Constraint::Length(1),         // #top-bar
            Constraint::Length(2),         // #search-bar (1 input + 1 border)
            Constraint::Min(1),            // #conv-list
            Constraint::Length(preview_h), // #preview-box
            Constraint::Length(metrics_h), // #metrics-bar (1 border + 1 text)
            Constraint::Length(hints_h),   // #hints-bar
        ];
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints(constraints)
            .split(area);

        self.render_top_bar(frame, chunks[0]);
        self.render_search_bar(frame, chunks[1]);
        self.render_conv_list(frame, chunks[2]);
        if preview_h > 0 && chunks[3].height > 0 {
            self.hit.preview_area = chunks[3];
            self.render_preview_box(frame, chunks[3]);
        } else {
            self.hit.preview_area = Rect::default();
        }
        self.render_metrics_bar(frame, chunks[4]);
        self.render_hints_bar(frame, chunks[5]);

        if let Some(ref mut modal) = self.active_modal {
            match modal {
                ActiveModal::Confirm(st) => st.render(frame, area),
                ActiveModal::NewConversation(st) => st.render_narrow_modal(frame, area),
                ActiveModal::Help(st) => st.render_narrow_modal(frame, area),
                ActiveModal::Quit(st) => st.render_narrow_modal(frame, area),
            }
        }

        if let Some(ref toast) = self.toast {
            self.render_toast(frame, area, toast);
        }
    }

    fn render_top_bar(&self, frame: &mut Frame, area: Rect) {
        if area.height == 0 || area.width == 0 {
            return;
        }
        let buf = frame.buffer_mut();
        for x in area.x..area.x + area.width {
            buf[(x, area.y)]
                .set_symbol(" ")
                .set_style(Style::default().bg(BG_SURFACE).fg(FG_PRIMARY));
        }

        let inner_w = area.width.saturating_sub(2) as usize;
        if inner_w == 0 {
            return;
        }
        let mode_label = match self.group_mode {
            GroupMode::Project => "Projects",
            GroupMode::Status => "Status",
        };
        let alert_text = if self.snapshot.attention_count > 0 {
            Some(format!(" ! {} ", self.snapshot.attention_count))
        } else {
            None
        };

        let mut right_spans: Vec<Span<'static>> = Vec::new();
        let mut right_w = 0usize;
        right_spans.push(Span::styled(
            mode_label,
            Style::default().fg(FG_MUTED).bg(BG_SURFACE),
        ));
        right_w += mode_label.width();
        if let Some(ref alert) = alert_text {
            right_spans.push(Span::styled(" ", Style::default().bg(BG_SURFACE)));
            right_spans.push(Span::styled(
                alert.clone(),
                Style::default()
                    .fg(BG_SCREEN)
                    .bg(FG_ORANGE)
                    .add_modifier(Modifier::BOLD),
            ));
            right_w += 1 + alert.width();
        } else {
            // margin-right: 1 on #mode-pill
            right_spans.push(Span::styled(" ", Style::default().bg(BG_SURFACE)));
            right_w += 1;
        }

        let brand_max = inner_w.saturating_sub(right_w + 1);
        let brand = truncate_str_to_width("Antigravity", brand_max);
        let brand_w = brand.width();
        let gap = inner_w.saturating_sub(brand_w + right_w);

        let mut spans = vec![
            Span::styled(" ", Style::default().bg(BG_SURFACE)),
            Span::styled(
                brand,
                Style::default()
                    .fg(FG_BLUE)
                    .bg(BG_SURFACE)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ".repeat(gap), Style::default().bg(BG_SURFACE)),
        ];
        spans.extend(right_spans);
        spans.push(Span::styled(" ", Style::default().bg(BG_SURFACE)));

        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn render_search_bar(&mut self, frame: &mut Frame, area: Rect) {
        if area.height < 2 {
            return;
        }
        let row_y = area.y;
        let border_y = area.y + 1;
        let buf = frame.buffer_mut();

        // Fill top row with #161b22 and bottom row with solid #21262d line
        for x in area.x..area.x + area.width {
            buf[(x, row_y)]
                .set_symbol(" ")
                .set_style(Style::default().bg(BG_SURFACE));
            buf[(x, border_y)]
                .set_symbol("─")
                .set_style(Style::default().fg(BORDER_SUBTLE).bg(BG_SURFACE));
        }

        if area.width < 12 {
            return;
        }

        let btn_w: u16 = 6;
        let input_x = area.x + 1;
        let btn_x = area.x + area.width - 1 - btn_w;
        let input_w = btn_x.saturating_sub(input_x + 1);

        let input_rect = Rect {
            x: input_x,
            y: row_y,
            width: input_w,
            height: 1,
        };
        let btn_rect = Rect {
            x: btn_x,
            y: row_y,
            width: btn_w,
            height: 1,
        };
        self.hit.search_input = input_rect;
        self.hit.search_scope_btn = btn_rect;

        let input_focused = self.focus == SidebarFocus::Search && self.active_modal.is_none();
        let input_bg = if input_focused {
            BG_INPUT_FOCUS
        } else {
            BG_SCREEN
        };

        let max_text_w = input_w.saturating_sub(2) as usize;
        let (input_line, cursor_off) = if self.search_query.is_empty() {
            (
                Line::from(vec![
                    Span::styled(" ", Style::default().bg(input_bg)),
                    Span::styled(
                        truncate_str_to_width("Search (/)...", max_text_w),
                        Style::default().fg(FG_DIM).bg(input_bg),
                    ),
                ]),
                0u16,
            )
        } else {
            let (visible, cur_off) =
                visible_input_window(&self.search_query, self.search_cursor, max_text_w);
            (
                Line::from(vec![
                    Span::styled(" ", Style::default().bg(input_bg)),
                    Span::styled(visible, Style::default().fg(FG_PRIMARY).bg(input_bg)),
                ]),
                cur_off,
            )
        };
        frame.render_widget(
            Paragraph::new(input_line).style(Style::default().bg(input_bg)),
            input_rect,
        );

        if input_focused {
            let cx = input_rect.x + 1 + cursor_off.min(input_rect.width.saturating_sub(2));
            frame.set_cursor_position((cx, input_rect.y));
        }

        let (btn_label, btn_style) = if self.fulltext_search {
            (
                " All  ",
                Style::default()
                    .fg(FG_BLUE)
                    .bg(BG_BTN_FULLTEXT)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            ("Title ", Style::default().fg(FG_MUTED).bg(BG_BTN))
        };
        frame.render_widget(
            Paragraph::new(btn_label)
                .alignment(Alignment::Center)
                .style(btn_style),
            btn_rect,
        );
    }

    fn render_conv_list(&mut self, frame: &mut Frame, area: Rect) {
        self.hit.list_area = area;
        self.rendered_line_map.clear();
        if area.height == 0 || area.width == 0 {
            return;
        }

        if self.rows.is_empty() {
            let msg_y = area.y + area.height / 2;
            let msg_area = Rect {
                x: area.x + 2,
                y: msg_y,
                width: area.width.saturating_sub(4),
                height: 2.min(area.height),
            };
            frame.render_widget(
                Paragraph::new("No matching conversations.")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(FG_MUTED).bg(BG_SCREEN))
                    .wrap(Wrap { trim: true }),
                msg_area,
            );
            return;
        }

        let viewport_h = area.height as usize;
        let total_lines: usize = self.rows.iter().map(ListRow::total_height).sum();
        let max_scroll = total_lines.saturating_sub(viewport_h);
        if self.scroll_y > max_scroll {
            self.scroll_y = max_scroll;
        }

        self.rendered_line_map.resize(viewport_h, None);
        let list_focused = self.focus == SidebarFocus::List
            && self.terminal_focused
            && self.active_modal.is_none();
        let animate = self.app_config.animations_enabled;

        let mut virtual_y = 0usize;
        for (row_idx, row) in self.rows.iter().enumerate() {
            let h = row.total_height();
            let row_end = virtual_y + h;

            if row_end <= self.scroll_y {
                virtual_y = row_end;
                continue;
            }
            if virtual_y >= self.scroll_y + viewport_h {
                break;
            }

            let is_highlighted = row_idx == self.cursor_index;
            let is_hovered = !is_highlighted && self.hovered_row_idx == Some(row_idx);

            match row {
                ListRow::GroupHeader {
                    title,
                    count,
                    collapsed,
                    is_attention,
                    extra_badge,
                    ..
                } => {
                    // Line 0: margin-top blank line (virtual_y)
                    // Line 1: header bar (virtual_y + 1)
                    let header_vy = virtual_y + 1;
                    if header_vy >= self.scroll_y && header_vy < self.scroll_y + viewport_h {
                        let screen_row = header_vy - self.scroll_y;
                        self.rendered_line_map[screen_row] = Some(row_idx);
                        let y = area.y + screen_row as u16;
                        self.render_group_header_line(
                            frame,
                            area,
                            y,
                            title,
                            *count,
                            *collapsed,
                            *is_attention,
                            extra_badge,
                            is_highlighted,
                            is_hovered,
                            list_focused,
                        );
                    }
                }
                ListRow::Conversation { item, show_project } => {
                    let (row_bg, border_fg, default_fg, bold_row) =
                        Self::conv_row_colors(item, is_highlighted, is_hovered, list_focused);

                    // Main line at virtual_y
                    if virtual_y >= self.scroll_y && virtual_y < self.scroll_y + viewport_h {
                        let screen_row = virtual_y - self.scroll_y;
                        self.rendered_line_map[screen_row] = Some(row_idx);
                        let y = area.y + screen_row as u16;
                        self.render_conv_main_line(
                            frame,
                            area,
                            y,
                            item,
                            row_bg,
                            border_fg,
                            default_fg,
                            bold_row,
                            is_highlighted,
                            animate,
                        );
                    }

                    // Subline at virtual_y + 1
                    if row.has_subline() {
                        let sub_vy = virtual_y + 1;
                        if sub_vy >= self.scroll_y && sub_vy < self.scroll_y + viewport_h {
                            let screen_row = sub_vy - self.scroll_y;
                            self.rendered_line_map[screen_row] = Some(row_idx);
                            let y = area.y + screen_row as u16;
                            self.render_conv_sub_line(
                                frame,
                                area,
                                y,
                                item,
                                *show_project,
                                row_bg,
                                border_fg,
                                is_highlighted,
                            );
                        }
                    }
                }
            }

            virtual_y = row_end;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_group_header_line(
        &self,
        frame: &mut Frame,
        area: Rect,
        y: u16,
        title: &str,
        count: usize,
        collapsed: bool,
        is_attention: bool,
        extra_badge: &str,
        is_highlighted: bool,
        is_hovered: bool,
        list_focused: bool,
    ) {
        let (bg, border_fg, fg) = if is_highlighted {
            if is_attention {
                if list_focused {
                    (BG_ATT_HL_FOCUSED, FG_ORANGE_LIGHT, FG_WHITE)
                } else {
                    (BG_ATT_HL_UNFOCUSED, FG_ORANGE, FG_WHITE)
                }
            } else if list_focused {
                (BG_HL_FOCUSED, FG_BLUE_LIGHT, FG_WHITE)
            } else {
                (BG_HL_UNFOCUSED, FG_BLUE, FG_HL_TEXT)
            }
        } else if is_hovered {
            if is_attention {
                (BG_HOVER, FG_ORANGE, FG_ORANGE)
            } else {
                (BG_HOVER, BG_GROUP, FG_MUTED)
            }
        } else if is_attention {
            (BG_ATT_GROUP, FG_ORANGE, FG_ORANGE)
        } else {
            (BG_GROUP, BG_GROUP, FG_MUTED)
        };

        let buf = frame.buffer_mut();
        for x in area.x..area.x + area.width {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(Style::default().bg(bg));
        }
        buf[(area.x, y)]
            .set_symbol("▌")
            .set_style(Style::default().fg(border_fg).bg(bg));

        let content_x = area.x + 2;
        let avail = area.width.saturating_sub(3) as usize;
        if avail == 0 {
            return;
        }
        let chevron = if collapsed { "▸" } else { "▾" };
        let base_style = Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD);
        let mut spans = vec![Span::styled(
            format!("{} {} ({})", chevron, title, count),
            base_style,
        )];
        if !extra_badge.is_empty() {
            spans.push(Span::styled(
                format!(" {}", extra_badge),
                Style::default()
                    .fg(if is_highlighted { FG_HL_SUB } else { FG_MUTED })
                    .bg(bg),
            ));
        }
        let (trunc, _) = truncate_spans_to_width(spans, avail, base_style);
        frame.render_widget(
            Paragraph::new(Line::from(trunc)).style(Style::default().bg(bg)),
            Rect {
                x: content_x,
                y,
                width: avail as u16,
                height: 1,
            },
        );
    }

    fn conv_row_colors(
        item: &ConversationItem,
        is_highlighted: bool,
        is_hovered: bool,
        list_focused: bool,
    ) -> (Color, Color, Color, bool) {
        let is_att = item.status == ConversationStatus::Attention;
        if is_highlighted {
            if is_att {
                if list_focused {
                    (BG_ATT_HL_FOCUSED, FG_ORANGE_LIGHT, FG_WHITE, true)
                } else {
                    (BG_ATT_HL_UNFOCUSED, FG_ORANGE, FG_WHITE, false)
                }
            } else if list_focused {
                (BG_HL_FOCUSED, FG_BLUE_LIGHT, FG_WHITE, true)
            } else {
                (BG_HL_UNFOCUSED, FG_BLUE, FG_HL_TEXT, false)
            }
        } else {
            let bg = if is_hovered {
                BG_HOVER
            } else if is_att {
                BG_ATT_ROW
            } else {
                BG_SCREEN
            };
            let border = match item.status {
                ConversationStatus::Attention => FG_ORANGE,
                ConversationStatus::Running => FG_GREEN_BORDER,
                _ => BG_SCREEN,
            };
            let fg = if item.is_active_right_pane {
                FG_GREEN_BRIGHT
            } else {
                FG_PRIMARY
            };
            (bg, border, fg, item.is_active_right_pane)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_conv_main_line(
        &self,
        frame: &mut Frame,
        area: Rect,
        y: u16,
        item: &ConversationItem,
        row_bg: Color,
        border_fg: Color,
        default_fg: Color,
        bold_row: bool,
        is_highlighted: bool,
        animate: bool,
    ) {
        let buf = frame.buffer_mut();
        for x in area.x..area.x + area.width {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(Style::default().bg(row_bg));
        }
        buf[(area.x, y)]
            .set_symbol("▌")
            .set_style(Style::default().fg(border_fg).bg(row_bg));

        let content_x = area.x + 2;
        let avail = area.width.saturating_sub(3) as usize;
        if avail == 0 {
            return;
        }

        // Build right-pinned badges first so they are ALWAYS visible
        let mut badge_spans: Vec<Span<'static>> = Vec::new();
        let mut badge_w = 0usize;
        let push_badge =
            |spans: &mut Vec<Span<'static>>, w: &mut usize, text: String, style: Style| {
                if !spans.is_empty() {
                    spans.push(Span::styled(" ", Style::default().bg(row_bg)));
                    *w += 1;
                }
                *w += text.width();
                spans.push(Span::styled(text, style.bg(row_bg)));
            };

        if item.is_managed_open && !item.is_active_right_pane {
            push_badge(
                &mut badge_spans,
                &mut badge_w,
                "▪".to_string(),
                Style::default().fg(FG_GREEN),
            );
        }
        if item.is_external_open {
            push_badge(
                &mut badge_spans,
                &mut badge_w,
                "ext".to_string(),
                Style::default().fg(FG_YELLOW),
            );
        }
        if item.pinned {
            push_badge(
                &mut badge_spans,
                &mut badge_w,
                "★".to_string(),
                Style::default().fg(FG_STAR),
            );
        }
        let rel = format_relative_time(item.last_modified_time, None);
        if !rel.is_empty() {
            let rel_fg = if is_highlighted { FG_HL_SUB } else { FG_MUTED };
            push_badge(
                &mut badge_spans,
                &mut badge_w,
                rel,
                Style::default().fg(rel_fg),
            );
        }

        // Build title spans
        let mut title_spans: Vec<Span<'static>> = Vec::new();
        if item.is_active_right_pane {
            title_spans.push(Span::styled(
                "▸ ",
                Style::default()
                    .fg(FG_GREEN_BRIGHT)
                    .bg(row_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            title_spans.push(Span::styled("  ", Style::default().bg(row_bg)));
        }

        let (glyph, glyph_style) = status_icon_parts(item, self.spinner_frame, animate);
        title_spans.push(Span::styled(glyph, glyph_style.bg(row_bg)));
        title_spans.push(Span::styled(" ", Style::default().bg(row_bg)));

        let mut fallback_title_style = Style::default().fg(default_fg).bg(row_bg);
        if bold_row {
            fallback_title_style = fallback_title_style.add_modifier(Modifier::BOLD);
        }

        if item.status == ConversationStatus::Running && animate {
            for mut sp in
                render_shimmer_title(&item.title, self.spinner_frame, item.is_active_right_pane)
            {
                sp.style = sp.style.bg(row_bg);
                if bold_row {
                    sp.style = sp.style.add_modifier(Modifier::BOLD);
                }
                title_spans.push(sp);
            }
        } else if item.is_active_right_pane {
            title_spans.push(Span::styled(
                item.title.clone(),
                Style::default()
                    .fg(FG_GREEN_BRIGHT)
                    .bg(row_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        } else if matches!(
            item.status,
            ConversationStatus::Attention | ConversationStatus::Unread
        ) {
            title_spans.push(Span::styled(
                item.title.clone(),
                fallback_title_style.add_modifier(Modifier::BOLD),
            ));
        } else {
            title_spans.push(Span::styled(item.title.clone(), fallback_title_style));
        }

        let reserve = if badge_w > 0 { badge_w + 1 } else { 0 };
        let title_max = avail.saturating_sub(reserve);
        let (mut final_spans, title_w) =
            truncate_spans_to_width(title_spans, title_max, fallback_title_style);

        if badge_w > 0 && avail > badge_w {
            let gap = avail.saturating_sub(title_w + badge_w);
            final_spans.push(Span::styled(" ".repeat(gap), Style::default().bg(row_bg)));
            final_spans.extend(badge_spans);
        }

        frame.render_widget(
            Paragraph::new(Line::from(final_spans)).style(Style::default().bg(row_bg)),
            Rect {
                x: content_x,
                y,
                width: avail as u16,
                height: 1,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_conv_sub_line(
        &self,
        frame: &mut Frame,
        area: Rect,
        y: u16,
        item: &ConversationItem,
        show_project: bool,
        row_bg: Color,
        border_fg: Color,
        is_highlighted: bool,
    ) {
        let buf = frame.buffer_mut();
        for x in area.x..area.x + area.width {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(Style::default().bg(row_bg));
        }
        buf[(area.x, y)]
            .set_symbol("▌")
            .set_style(Style::default().fg(border_fg).bg(row_bg));

        let content_x = area.x + 2;
        let avail = area.width.saturating_sub(3) as usize;
        if avail == 0 {
            return;
        }

        let muted_fg = if is_highlighted { FG_HL_SUB } else { FG_MUTED };
        let mut spans: Vec<Span<'static>> = vec![Span::styled("    ", Style::default().bg(row_bg))];
        if show_project && !item.project_name.is_empty() {
            let proj_fg = if item.is_active_right_pane {
                FG_GREEN
            } else {
                muted_fg
            };
            spans.push(Span::styled(
                item.project_name.clone(),
                Style::default().fg(proj_fg).bg(row_bg),
            ));
            if item.status == ConversationStatus::Attention {
                spans.push(Span::styled(
                    format!(" · {}", attention_label(item.attention_reason)),
                    Style::default().fg(FG_ORANGE).bg(row_bg),
                ));
            }
        } else if item.status == ConversationStatus::Attention {
            spans.push(Span::styled(
                attention_label(item.attention_reason),
                Style::default().fg(FG_ORANGE).bg(row_bg),
            ));
        }

        let (trunc, _) =
            truncate_spans_to_width(spans, avail, Style::default().fg(muted_fg).bg(row_bg));
        frame.render_widget(
            Paragraph::new(Line::from(trunc)).style(Style::default().bg(row_bg)),
            Rect {
                x: content_x,
                y,
                width: avail as u16,
                height: 1,
            },
        );
    }

    fn render_preview_box(&self, frame: &mut Frame, area: Rect) {
        if area.height < 2 || area.width < 4 {
            return;
        }
        let buf = frame.buffer_mut();
        // Top border line
        for x in area.x..area.x + area.width {
            buf[(x, area.y)]
                .set_symbol("─")
                .set_style(Style::default().fg(BORDER_DEFAULT).bg(BG_PREVIEW));
        }
        // Fill remaining rows with BG_PREVIEW
        for y in area.y + 1..area.y + area.height {
            for x in area.x..area.x + area.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(Style::default().bg(BG_PREVIEW));
            }
        }

        let inner_x = area.x + 1;
        let inner_w = area.width.saturating_sub(2);
        if inner_w == 0 {
            return;
        }

        let (header_spans, body_text): (Vec<Span<'static>>, String) = match self.highlighted_row() {
            Some(ListRow::GroupHeader { summary, .. }) => {
                (summary.header_spans.clone(), summary.body_text.clone())
            }
            Some(ListRow::Conversation { item, .. }) => {
                if item.status == ConversationStatus::Attention {
                    let lbl = attention_label(item.attention_reason);
                    let hdr = vec![
                        Span::styled(
                            lbl,
                            Style::default().fg(FG_ORANGE).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(" · {}", item.project_name),
                            Style::default().fg(FG_PRIMARY),
                        ),
                    ];
                    let detail = if !item.attention_detail.is_empty() {
                        item.attention_detail.clone()
                    } else if !item.last_message_text.is_empty() {
                        item.last_message_text.clone()
                    } else if !item.preview.is_empty() {
                        item.preview.clone()
                    } else {
                        "Review this conversation to continue.".to_string()
                    };
                    (hdr, detail)
                } else {
                    let role_part = if !item.last_message_role.is_empty() {
                        format!("Latest ({})", item.last_message_role)
                    } else {
                        "Summary".to_string()
                    };
                    let hdr = vec![
                        Span::styled(
                            item.project_name.clone(),
                            Style::default().fg(FG_BLUE).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(" · ", Style::default().fg(FG_MUTED)),
                        Span::styled(role_part, Style::default().fg(FG_MUTED)),
                    ];
                    let raw_text = if !item.last_message_text.is_empty() {
                        item.last_message_text.as_str()
                    } else if !item.preview.is_empty() {
                        item.preview.as_str()
                    } else {
                        "No recent messages."
                    };
                    (hdr, raw_text.chars().take(320).collect())
                }
            }
            None => (
                vec![Span::styled(
                    "Preview",
                    Style::default().fg(FG_BLUE).add_modifier(Modifier::BOLD),
                )],
                "Select a conversation to preview its latest message.".to_string(),
            ),
        };

        let (trunc_hdr, _) = truncate_spans_to_width(
            header_spans,
            inner_w as usize,
            Style::default().fg(FG_BLUE).bg(BG_PREVIEW),
        );
        frame.render_widget(
            Paragraph::new(Line::from(trunc_hdr)).style(Style::default().bg(BG_PREVIEW)),
            Rect {
                x: inner_x,
                y: area.y + 1,
                width: inner_w,
                height: 1,
            },
        );

        let body_h = area.height.saturating_sub(2);
        if body_h > 0 {
            frame.render_widget(
                Paragraph::new(body_text)
                    .style(Style::default().fg(FG_BODY).bg(BG_PREVIEW))
                    .wrap(Wrap { trim: true })
                    .scroll((self.preview_scroll, 0)),
                Rect {
                    x: inner_x,
                    y: area.y + 2,
                    width: inner_w,
                    height: body_h,
                },
            );
        }
    }

    fn render_metrics_bar(&self, frame: &mut Frame, area: Rect) {
        if area.height < 2 {
            return;
        }
        let buf = frame.buffer_mut();
        for x in area.x..area.x + area.width {
            buf[(x, area.y)]
                .set_symbol("─")
                .set_style(Style::default().fg(BORDER_SUBTLE).bg(BG_SURFACE));
            buf[(x, area.y + 1)]
                .set_symbol(" ")
                .set_style(Style::default().bg(BG_SURFACE));
        }

        let ram_str = format_ram_mb(self.snapshot.managed_total_rss_kb);
        let mut parts = vec![format!(
            "{} open · {}",
            self.snapshot.managed_open_count, ram_str
        )];
        if self.snapshot.running_count > 0 {
            parts.push(format!("●{}", self.snapshot.running_count));
        }
        if self.show_subagents {
            parts.push("+sub".to_string());
        }
        let text = truncate_str_to_width(&parts.join(" · "), area.width.saturating_sub(2) as usize);
        frame.render_widget(
            Paragraph::new(text).style(Style::default().fg(FG_MUTED).bg(BG_SURFACE)),
            Rect {
                x: area.x + 1,
                y: area.y + 1,
                width: area.width.saturating_sub(2),
                height: 1,
            },
        );
    }

    fn render_hints_bar(&self, frame: &mut Frame, area: Rect) {
        if area.height == 0 || area.width < 3 {
            return;
        }
        let avail = area.width.saturating_sub(2) as usize;
        let raw = if avail >= 36 {
            "Enter open · n new · ? help · q quit"
        } else if avail >= 23 {
            "n new · ? help · q quit"
        } else {
            "? help · q quit"
        };
        let text = truncate_str_to_width(raw, avail);
        frame.render_widget(
            Paragraph::new(text).style(Style::default().fg(FG_DIM).bg(BG_SCREEN)),
            Rect {
                x: area.x + 1,
                y: area.y,
                width: area.width.saturating_sub(2),
                height: 1,
            },
        );
    }

    fn render_toast(&self, frame: &mut Frame, area: Rect, toast: &ToastMessage) {
        let max_w = area.width.saturating_sub(4).min(42);
        if max_w < 10 || area.height < 6 {
            return;
        }
        let text = truncate_str_to_width(&toast.text, max_w.saturating_sub(4) as usize);
        let box_w = (text.width() as u16 + 4).min(max_w).max(12);
        let box_h = 3u16;
        let x = area.x + area.width.saturating_sub(box_w + 1);
        let y = area.y + area.height.saturating_sub(box_h + 2);
        let rect = Rect {
            x,
            y,
            width: box_w,
            height: box_h,
        };
        let border_fg = if toast.is_error { FG_ORANGE } else { FG_BLUE };
        frame.render_widget(Clear, rect);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_fg).bg(BG_SURFACE))
            .style(Style::default().bg(BG_SURFACE).fg(FG_PRIMARY));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        frame.render_widget(
            Paragraph::new(text)
                .alignment(Alignment::Center)
                .style(Style::default().fg(FG_PRIMARY).bg(BG_SURFACE)),
            inner,
        );
    }
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(i, _)| i)
        .unwrap_or(s.len())
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

struct PollJob {
    seq: u64,
    selected_conv_id: Option<String>,
    query: String,
    fulltext: bool,
    force_render: bool,
}

enum WorkerMsg {
    Snapshot {
        seq: u64,
        snapshot: DashboardSnapshot,
        fts_ids: Option<HashSet<String>>,
        fts_query: String,
        force_render: bool,
    },
    FtsHits {
        query: String,
        hits: HashSet<String>,
    },
    PopupClosed {
        kind: PopupKind,
        opened: bool,
        preselect_project_id: Option<String>,
    },
}

struct SidebarTerminalGuard;

impl SidebarTerminalGuard {
    fn enter() -> io::Result<Terminal<CrosstermBackend<io::Stdout>>> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableFocusChange
        )?;
        let backend = CrosstermBackend::new(stdout);
        Terminal::new(backend)
    }
}

impl Drop for SidebarTerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(
            stdout,
            LeaveAlternateScreen,
            DisableMouseCapture,
            DisableFocusChange
        );
    }
}

/// Run the interactive sidebar TUI loop.
pub fn run_sidebar_tui(
    paths: AppPaths,
    tmux: Option<Arc<dyn TmuxBackend>>,
    app_config: AppConfig,
) -> io::Result<()> {
    let mut terminal = SidebarTerminalGuard::enter()?;
    let _guard = SidebarTerminalGuard;

    let mut app = SidebarApp::new(
        paths.clone(),
        tmux.clone(),
        Some(app_config.clone()),
        None,
        None,
        0.12,
    );
    app.refresh_state_sync(true);

    // Warm the `agy models` cache in the background if missing or stale.
    let _ = spawn_models_refresh(&paths, &app_config);

    let (msg_tx, msg_rx): (Sender<WorkerMsg>, Receiver<WorkerMsg>) = mpsc::channel();
    let (poll_tx, poll_rx): (Sender<PollJob>, Receiver<PollJob>) = mpsc::channel();

    // Dedicated background poll worker thread (coalesces queued jobs to latest)
    {
        let collector = Arc::clone(&app.collector);
        let db_path = paths.db_path();
        let tx = msg_tx.clone();
        thread::spawn(move || {
            while let Ok(mut job) = poll_rx.recv() {
                while let Ok(newer) = poll_rx.try_recv() {
                    job = newer;
                }
                let snapshot = collector.collect(job.selected_conv_id.as_deref());
                let fts_ids = if job.fulltext && !job.query.is_empty() {
                    Some(search_conversations_fts(&db_path, &job.query))
                } else {
                    None
                };
                if tx
                    .send(WorkerMsg::Snapshot {
                        seq: job.seq,
                        snapshot,
                        fts_ids,
                        fts_query: job.query,
                        force_render: job.force_render,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
    }

    let poll_interval = Duration::from_secs_f64(app.poll_interval);
    let anim_interval = Duration::from_secs_f64(1.0 / app.app_config.animation_fps.max(1.0));
    let mut next_poll = Instant::now() + poll_interval;
    let mut next_anim = Instant::now() + anim_interval;
    let mut pending_fts: Option<(Instant, String)> = None;

    let trigger_bg_poll = |app: &mut SidebarApp, force_render: bool| {
        app.snapshot_seq += 1;
        let _ = poll_tx.send(PollJob {
            seq: app.snapshot_seq,
            selected_conv_id: app.selected_conv_id.clone(),
            query: app.search_query.trim().to_string(),
            fulltext: app.fulltext_search,
            force_render,
        });
    };

    loop {
        // 1. Drain worker messages
        while let Ok(msg) = msg_rx.try_recv() {
            match msg {
                WorkerMsg::Snapshot {
                    seq,
                    snapshot,
                    fts_ids,
                    fts_query,
                    force_render,
                } => {
                    app.apply_collected_snapshot(seq, snapshot, fts_ids, &fts_query, force_render);
                }
                WorkerMsg::FtsHits { query, hits } => {
                    app.apply_fts_hits(&query, hits);
                }
                WorkerMsg::PopupClosed {
                    kind,
                    opened,
                    preselect_project_id,
                } => {
                    app.popup_active = false;
                    if opened {
                        if kind == PopupKind::NewConversation {
                            trigger_bg_poll(&mut app, false);
                        }
                    } else {
                        match kind {
                            PopupKind::NewConversation => {
                                app.push_inapp_new_modal(preselect_project_id.as_deref());
                            }
                            PopupKind::Help => app.push_inapp_help_modal(),
                            PopupKind::Quit => {
                                let has_client = app
                                    .tmux
                                    .as_ref()
                                    .is_none_or(|t| !t.get_client_ttys().is_empty());
                                if has_client {
                                    app.push_inapp_quit_modal();
                                }
                            }
                        }
                    }
                    app.dirty = true;
                }
            }
        }

        // 2. Execute pending side effects from user actions
        let effects: Vec<SideEffect> = std::mem::take(&mut app.pending_effects);
        for eff in effects {
            match eff {
                SideEffect::TriggerPoll { force_render } => {
                    trigger_bg_poll(&mut app, force_render);
                }
                SideEffect::ScheduleFts { query } => {
                    pending_fts = Some((
                        Instant::now() + Duration::from_secs_f64(app.search_debounce),
                        query,
                    ));
                }
                SideEffect::OpenPopup {
                    kind,
                    preselect_project_id,
                } => {
                    if !app.popup_active
                        && let Some(ref tmux_arc) = app.tmux
                    {
                        app.popup_active = true;
                        let tmux_clone = Arc::clone(tmux_arc);
                        let tx = msg_tx.clone();
                        let pre = preselect_project_id.clone();
                        thread::spawn(move || {
                            let opened = match kind {
                                PopupKind::NewConversation => {
                                    tmux_clone.open_new_conversation_popup(pre.as_deref())
                                }
                                PopupKind::Help => tmux_clone.open_help_popup(),
                                PopupKind::Quit => tmux_clone.open_quit_popup(),
                            };
                            let _ = tx.send(WorkerMsg::PopupClosed {
                                kind,
                                opened,
                                preselect_project_id: pre,
                            });
                        });
                    }
                }
            }
        }

        // 3. Timers: FTS debounce, animation tick, poll tick, toast expiry
        let now = Instant::now();
        app.clear_expired_toast();

        if let Some((deadline, ref q)) = pending_fts
            && now >= deadline
        {
            let query = q.clone();
            pending_fts = None;
            let db_path = paths.db_path();
            let tx = msg_tx.clone();
            thread::spawn(move || {
                let hits = search_conversations_fts(&db_path, &query);
                let _ = tx.send(WorkerMsg::FtsHits { query, hits });
            });
        }

        if app.app_config.animations_enabled && now >= next_anim {
            app.tick_animation();
            next_anim = now + anim_interval;
        }

        if now >= next_poll {
            if app.active_modal.is_none() && !app.popup_active {
                trigger_bg_poll(&mut app, false);
            }
            next_poll = now + poll_interval;
        }

        // 4. Render only when dirty (0% CPU when idle!)
        if app.dirty {
            terminal.draw(|f| app.render(f))?;
            app.dirty = false;
        }

        // 5. Compute optimal poll sleep duration
        let mut timeout = Duration::from_millis(100);
        let now2 = Instant::now();
        if let Some(d) = next_poll.checked_duration_since(now2) {
            timeout = timeout.min(d);
        }
        if app.app_config.animations_enabled
            && app.has_running_rows()
            && app.active_modal.is_none()
            && !app.popup_active
            && let Some(d) = next_anim.checked_duration_since(now2)
        {
            timeout = timeout.min(d);
        }
        if let Some((deadline, _)) = &pending_fts
            && let Some(d) = deadline.checked_duration_since(now2)
        {
            timeout = timeout.min(d);
        }
        if let Some(ref t) = app.toast
            && let Some(d) = t.expires_at.checked_duration_since(now2)
        {
            timeout = timeout.min(d);
        }

        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) => app.handle_key(key),
                Event::Mouse(mouse) => app.handle_mouse(mouse),
                Event::Resize(_, _) => app.dirty = true,
                Event::FocusGained => {
                    app.terminal_focused = true;
                    app.dirty = true;
                }
                Event::FocusLost => {
                    app.terminal_focused = false;
                    app.dirty = true;
                }
                _ => {}
            }
        }
    }
}
