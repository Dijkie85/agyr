//! Modal dialogs and centered tmux display-popup apps for agyr.

use crate::config::ModelOption;
use crate::models::{ConversationItem, ProjectInfo};
use crate::readers::models_list::{default_model_options, with_default_model_option};
use crate::ui::theme::{
    BG_BTN, BG_BTN_PRIMARY, BG_BTN_WARNING, BG_HL_FOCUSED, BG_HL_UNFOCUSED, BG_INPUT_FOCUS,
    BG_PREVIEW, BG_SCREEN, BG_SURFACE, BORDER_DEFAULT, BORDER_SUBTLE, FG_BLUE, FG_BLUE_LIGHT,
    FG_BODY, FG_DIM, FG_MUTED, FG_ORANGE, FG_PRIMARY, FG_WHITE, truncate_str_to_width,
    visible_input_window,
};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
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
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

/// Result returned by NewConversationModal or NewConversationPopupApp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewConversationChoice {
    pub cwd: PathBuf,
    pub project: Option<String>,
    pub new_project: bool,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub project_name: String,
}

#[derive(Debug, Clone)]
pub struct TargetOption {
    pub key: String,
    pub label: String,
    pub subtitle: String,
    pub cwd: PathBuf,
    pub project: Option<String>,
    pub new_project: bool,
}

pub const MODE_OPTIONS: [(&str, &str); 4] = [
    ("Mode: default", ""),
    ("Auto", "auto"),
    ("Accept edits", "accept-edits"),
    ("Plan", "plan"),
];

fn sanitize_option_index(value: &str, options: &[(&str, &str)]) -> usize {
    let cleaned = value.trim();
    options.iter().position(|(_, v)| *v == cleaned).unwrap_or(0)
}

fn sanitize_model_index(value: &str, options: &[ModelOption]) -> usize {
    let cleaned = value.trim();
    options
        .iter()
        .position(|opt| opt.value == cleaned)
        .unwrap_or(0)
}

/// Return a match score (higher is better) or None if query doesn't match text.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let t = text.to_lowercase();
    if let Some(byte_idx) = t.find(&q) {
        let char_idx = t[..byte_idx].chars().count() as i32;
        return Some(1000 - char_idx);
    }
    let q_chars: Vec<char> = q.chars().collect();
    let mut qi = 0;
    let mut score = 0;
    let mut consecutive = 0;
    for ch in t.chars() {
        if qi < q_chars.len() && ch == q_chars[qi] {
            qi += 1;
            consecutive += 1;
            score += 10 + consecutive * 5;
        } else {
            consecutive = 0;
        }
    }
    if qi == q_chars.len() {
        Some(score)
    } else {
        None
    }
}

pub fn build_target_options(
    projects: &[ProjectInfo],
    extra_repos: &[PathBuf],
    home_dir: &Path,
) -> Vec<TargetOption> {
    let mut options = Vec::with_capacity(projects.len() + extra_repos.len() + 1);
    for proj in projects {
        let folder = proj
            .folder_path
            .clone()
            .unwrap_or_else(|| home_dir.to_path_buf());
        options.push(TargetOption {
            key: format!("proj:{}", proj.id),
            label: proj.name.clone(),
            subtitle: "Project".to_string(),
            cwd: folder,
            project: Some(proj.id.clone()),
            new_project: false,
        });
    }
    options.push(TargetOption {
        key: "outside".to_string(),
        label: "No project (~)".to_string(),
        subtitle: "Home directory".to_string(),
        cwd: home_dir.to_path_buf(),
        project: None,
        new_project: false,
    });
    for repo in extra_repos {
        let name = repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        options.push(TargetOption {
            key: format!("repo:{}", name),
            label: name,
            subtitle: "Local repository".to_string(),
            cwd: repo.clone(),
            project: None,
            new_project: false,
        });
    }
    options
}

pub fn filter_target_options(
    all_options: &[TargetOption],
    query: &str,
    preselect_project_id: Option<&str>,
) -> (Vec<TargetOption>, usize) {
    let mut scored: Vec<(i32, isize, TargetOption)> = Vec::new();
    for (idx, opt) in all_options.iter().enumerate() {
        let cwd_name = opt
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let haystack = format!("{} {} {}", opt.label, opt.subtitle, cwd_name);
        if let Some(sc) = fuzzy_score(query, &haystack) {
            scored.push((sc, -(idx as isize), opt.clone()));
        }
    }
    if !query.trim().is_empty() {
        scored.sort_by_key(|b| (std::cmp::Reverse(b.0), std::cmp::Reverse(b.1)));
    }
    let filtered: Vec<TargetOption> = scored.into_iter().map(|(_, _, opt)| opt).collect();

    let mut selected_index = 0;
    if query.trim().is_empty()
        && let Some(pid) = preselect_project_id
    {
        let target_key = format!("proj:{}", pid);
        if let Some(pos) = filtered.iter().position(|o| o.key == target_key) {
            selected_index = pos;
        }
    }
    (filtered, selected_index)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewConvFocus {
    Filter,
    Options,
    ModelSelect,
    ModeSelect,
    BtnCancel,
    BtnStart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenDropdown {
    None,
    Model,
    Mode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalAction<T> {
    Continue,
    Dismiss(Option<T>),
}

#[derive(Debug, Default, Clone, Copy)]
struct NewConvHitAreas {
    filter: Rect,
    options_inner: Rect,
    model_select: Rect,
    mode_select: Rect,
    btn_cancel: Rect,
    btn_start: Rect,
    dropdown: Rect,
}

#[derive(Debug, Clone)]
pub struct NewConversationState {
    pub filter: String,
    pub filter_cursor: usize,
    pub all_options: Vec<TargetOption>,
    pub filtered_options: Vec<TargetOption>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub preselect_project_id: Option<String>,
    pub model_options: Vec<ModelOption>,
    pub model_idx: usize,
    pub mode_idx: usize,
    pub user_touched_model: bool,
    pub focus: NewConvFocus,
    pub dropdown: OpenDropdown,
    pub dropdown_cursor: usize,
    pub dropdown_scroll: usize,
    hit: NewConvHitAreas,
}

impl NewConversationState {
    pub fn new(
        projects: &[ProjectInfo],
        extra_repos: &[PathBuf],
        home_dir: &Path,
        preselect_project_id: Option<&str>,
        initial_model: &str,
        initial_mode: &str,
    ) -> Self {
        Self::with_models(
            projects,
            extra_repos,
            home_dir,
            preselect_project_id,
            initial_model,
            initial_mode,
            with_default_model_option(default_model_options()),
        )
    }

    pub fn with_models(
        projects: &[ProjectInfo],
        extra_repos: &[PathBuf],
        home_dir: &Path,
        preselect_project_id: Option<&str>,
        initial_model: &str,
        initial_mode: &str,
        model_options: Vec<ModelOption>,
    ) -> Self {
        let all_options = build_target_options(projects, extra_repos, home_dir);
        let (filtered_options, selected_index) =
            filter_target_options(&all_options, "", preselect_project_id);
        let normalized_models = if model_options.first().is_some_and(|m| m.value.is_empty()) {
            model_options
        } else {
            with_default_model_option(model_options)
        };
        let model_idx = sanitize_model_index(initial_model, &normalized_models);
        Self {
            filter: String::new(),
            filter_cursor: 0,
            all_options,
            filtered_options,
            selected_index,
            scroll_offset: 0,
            preselect_project_id: preselect_project_id.map(ToString::to_string),
            model_options: normalized_models,
            model_idx,
            mode_idx: sanitize_option_index(initial_mode, &MODE_OPTIONS),
            user_touched_model: false,
            focus: NewConvFocus::Filter,
            dropdown: OpenDropdown::None,
            dropdown_cursor: 0,
            dropdown_scroll: 0,
            hit: NewConvHitAreas::default(),
        }
    }

    /// Replace available model options live (e.g., when background `agy models` finishes),
    /// preserving the currently selected (and highlighted) model values cleanly.
    pub fn set_model_options(&mut self, options: Vec<ModelOption>, fallback_value: &str) {
        let current_val = self
            .model_options
            .get(self.model_idx)
            .map(|m| m.value.clone())
            .unwrap_or_default();
        let desired_val = if !current_val.is_empty() || self.user_touched_model {
            current_val
        } else {
            fallback_value.to_string()
        };
        let highlighted_val = if self.dropdown == OpenDropdown::Model {
            self.model_options
                .get(self.dropdown_cursor)
                .map(|m| m.value.clone())
        } else {
            None
        };

        let normalized = if options.first().is_some_and(|m| m.value.is_empty()) {
            options
        } else {
            with_default_model_option(options)
        };
        self.model_idx = sanitize_model_index(&desired_val, &normalized);
        self.model_options = normalized;
        if let Some(hl_val) = highlighted_val {
            self.dropdown_cursor = sanitize_model_index(&hl_val, &self.model_options);
        }
    }

    fn current_model_label(&self) -> &str {
        self.model_options
            .get(self.model_idx)
            .map(|m| m.label.as_str())
            .unwrap_or("Model: default")
    }

    pub fn refresh_list(&mut self) {
        let (filtered, selected) = filter_target_options(
            &self.all_options,
            &self.filter,
            self.preselect_project_id.as_deref(),
        );
        self.filtered_options = filtered;
        self.selected_index = selected;
        self.scroll_offset = 0;
    }

    pub fn confirm(&self) -> Option<NewConversationChoice> {
        let opt = self.filtered_options.get(self.selected_index)?;
        let model_raw = self
            .model_options
            .get(self.model_idx)
            .map(|m| m.value.as_str())
            .unwrap_or("");
        let mode_raw = MODE_OPTIONS[self.mode_idx].1;
        Some(NewConversationChoice {
            cwd: opt.cwd.clone(),
            project: opt.project.clone(),
            new_project: opt.new_project,
            model: (!model_raw.is_empty()).then(|| model_raw.to_string()),
            mode: (!mode_raw.is_empty()).then(|| mode_raw.to_string()),
            project_name: if opt.key == "outside" {
                String::new()
            } else {
                opt.label.clone()
            },
        })
    }

    fn move_option(&mut self, delta: isize) {
        if self.filtered_options.is_empty() {
            self.selected_index = 0;
            return;
        }
        let max_idx = self.filtered_options.len() - 1;
        let next = (self.selected_index as isize + delta).clamp(0, max_idx as isize) as usize;
        self.selected_index = next;
    }

    fn cycle_focus(&mut self, reverse: bool, narrow: bool) {
        let order: &[NewConvFocus] = if narrow {
            &[
                NewConvFocus::Filter,
                NewConvFocus::Options,
                NewConvFocus::ModelSelect,
                NewConvFocus::ModeSelect,
                NewConvFocus::BtnStart,
                NewConvFocus::BtnCancel,
            ]
        } else {
            &[
                NewConvFocus::Filter,
                NewConvFocus::Options,
                NewConvFocus::ModelSelect,
                NewConvFocus::ModeSelect,
                NewConvFocus::BtnCancel,
                NewConvFocus::BtnStart,
            ]
        };
        let cur = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if reverse {
            if cur == 0 { order.len() - 1 } else { cur - 1 }
        } else {
            (cur + 1) % order.len()
        };
        self.focus = order[next];
    }

    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        narrow: bool,
    ) -> ModalAction<NewConversationChoice> {
        if key.kind == KeyEventKind::Release {
            return ModalAction::Continue;
        }

        // Handle open select dropdown first
        if self.dropdown != OpenDropdown::None {
            let count = match self.dropdown {
                OpenDropdown::Model => self.model_options.len(),
                OpenDropdown::Mode => MODE_OPTIONS.len(),
                OpenDropdown::None => 0,
            };
            match key.code {
                KeyCode::Esc => {
                    self.dropdown = OpenDropdown::None;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.dropdown_cursor = self.dropdown_cursor.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.dropdown_cursor + 1 < count {
                        self.dropdown_cursor += 1;
                    }
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    match self.dropdown {
                        OpenDropdown::Model => {
                            self.model_idx = self.dropdown_cursor;
                            self.user_touched_model = true;
                        }
                        OpenDropdown::Mode => self.mode_idx = self.dropdown_cursor,
                        OpenDropdown::None => {}
                    }
                    self.dropdown = OpenDropdown::None;
                }
                _ => {}
            }
            return ModalAction::Continue;
        }

        match key.code {
            KeyCode::Esc => return ModalAction::Dismiss(None),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return ModalAction::Dismiss(None);
            }
            KeyCode::Tab => {
                self.cycle_focus(false, narrow);
                return ModalAction::Continue;
            }
            KeyCode::BackTab => {
                self.cycle_focus(true, narrow);
                return ModalAction::Continue;
            }
            _ => {}
        }

        match self.focus {
            NewConvFocus::Filter => match key.code {
                KeyCode::Down => self.move_option(1),
                KeyCode::Up => self.move_option(-1),
                KeyCode::Enter => {
                    if let Some(choice) = self.confirm() {
                        return ModalAction::Dismiss(Some(choice));
                    }
                }
                KeyCode::Backspace => {
                    if self.filter_cursor > 0 {
                        let byte_pos = char_to_byte_idx(&self.filter, self.filter_cursor - 1);
                        let end_pos = char_to_byte_idx(&self.filter, self.filter_cursor);
                        self.filter.replace_range(byte_pos..end_pos, "");
                        self.filter_cursor -= 1;
                        self.refresh_list();
                    }
                }
                KeyCode::Delete => {
                    let len = self.filter.chars().count();
                    if self.filter_cursor < len {
                        let byte_pos = char_to_byte_idx(&self.filter, self.filter_cursor);
                        let end_pos = char_to_byte_idx(&self.filter, self.filter_cursor + 1);
                        self.filter.replace_range(byte_pos..end_pos, "");
                        self.refresh_list();
                    }
                }
                KeyCode::Left => {
                    self.filter_cursor = self.filter_cursor.saturating_sub(1);
                }
                KeyCode::Right => {
                    let len = self.filter.chars().count();
                    if self.filter_cursor < len {
                        self.filter_cursor += 1;
                    }
                }
                KeyCode::Home => self.filter_cursor = 0,
                KeyCode::End => self.filter_cursor = self.filter.chars().count(),
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter.clear();
                    self.filter_cursor = 0;
                    self.refresh_list();
                }
                KeyCode::Char(ch)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    let byte_pos = char_to_byte_idx(&self.filter, self.filter_cursor);
                    self.filter.insert(byte_pos, ch);
                    self.filter_cursor += 1;
                    self.refresh_list();
                }
                _ => {}
            },
            NewConvFocus::Options => match key.code {
                KeyCode::Down | KeyCode::Char('j') => self.move_option(1),
                KeyCode::Up | KeyCode::Char('k') => self.move_option(-1),
                KeyCode::Enter => {
                    if let Some(choice) = self.confirm() {
                        return ModalAction::Dismiss(Some(choice));
                    }
                }
                _ => {}
            },
            NewConvFocus::ModelSelect => match key.code {
                KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Down => {
                    self.dropdown = OpenDropdown::Model;
                    self.dropdown_cursor = self.model_idx;
                    self.dropdown_scroll = 0;
                }
                KeyCode::Left => {
                    if !self.model_options.is_empty() {
                        self.model_idx = if self.model_idx == 0 {
                            self.model_options.len() - 1
                        } else {
                            self.model_idx - 1
                        };
                        self.user_touched_model = true;
                    }
                }
                KeyCode::Right if !self.model_options.is_empty() => {
                    self.model_idx = (self.model_idx + 1) % self.model_options.len();
                    self.user_touched_model = true;
                }
                _ => {}
            },
            NewConvFocus::ModeSelect => match key.code {
                KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Down => {
                    self.dropdown = OpenDropdown::Mode;
                    self.dropdown_cursor = self.mode_idx;
                    self.dropdown_scroll = 0;
                }
                KeyCode::Left => {
                    self.mode_idx = if self.mode_idx == 0 {
                        MODE_OPTIONS.len() - 1
                    } else {
                        self.mode_idx - 1
                    };
                }
                KeyCode::Right => {
                    self.mode_idx = (self.mode_idx + 1) % MODE_OPTIONS.len();
                }
                _ => {}
            },
            NewConvFocus::BtnCancel => match key.code {
                KeyCode::Enter | KeyCode::Char(' ') => return ModalAction::Dismiss(None),
                KeyCode::Right | KeyCode::Left => self.focus = NewConvFocus::BtnStart,
                _ => {}
            },
            NewConvFocus::BtnStart => match key.code {
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if let Some(choice) = self.confirm() {
                        return ModalAction::Dismiss(Some(choice));
                    }
                }
                KeyCode::Left | KeyCode::Right => self.focus = NewConvFocus::BtnCancel,
                _ => {}
            },
        }
        ModalAction::Continue
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> ModalAction<NewConversationChoice> {
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                if self.dropdown != OpenDropdown::None {
                    let count = match self.dropdown {
                        OpenDropdown::Model => self.model_options.len(),
                        OpenDropdown::Mode => MODE_OPTIONS.len(),
                        OpenDropdown::None => 0,
                    };
                    if self.dropdown_cursor + 1 < count {
                        self.dropdown_cursor += 1;
                    }
                } else {
                    self.move_option(1);
                }
                ModalAction::Continue
            }
            MouseEventKind::ScrollUp => {
                if self.dropdown != OpenDropdown::None {
                    self.dropdown_cursor = self.dropdown_cursor.saturating_sub(1);
                } else {
                    self.move_option(-1);
                }
                ModalAction::Continue
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.dropdown != OpenDropdown::None {
                    let dd = self.hit.dropdown;
                    let inner = Rect {
                        x: dd.x.saturating_add(1),
                        y: dd.y.saturating_add(1),
                        width: dd.width.saturating_sub(2),
                        height: dd.height.saturating_sub(2),
                    };
                    if rect_contains(inner, col, row) {
                        let inner_y = (row - inner.y) as usize;
                        let idx = self.dropdown_scroll + inner_y;
                        match self.dropdown {
                            OpenDropdown::Model if idx < self.model_options.len() => {
                                self.model_idx = idx;
                                self.user_touched_model = true;
                            }
                            OpenDropdown::Mode if idx < MODE_OPTIONS.len() => {
                                self.mode_idx = idx;
                            }
                            _ => {}
                        }
                    }
                    self.dropdown = OpenDropdown::None;
                    return ModalAction::Continue;
                }

                if rect_contains(self.hit.btn_start, col, row) {
                    if let Some(choice) = self.confirm() {
                        return ModalAction::Dismiss(Some(choice));
                    }
                } else if rect_contains(self.hit.btn_cancel, col, row) {
                    return ModalAction::Dismiss(None);
                } else if rect_contains(self.hit.filter, col, row) {
                    self.focus = NewConvFocus::Filter;
                } else if rect_contains(self.hit.model_select, col, row) {
                    self.focus = NewConvFocus::ModelSelect;
                    self.dropdown = OpenDropdown::Model;
                    self.dropdown_cursor = self.model_idx;
                    self.dropdown_scroll = 0;
                } else if rect_contains(self.hit.mode_select, col, row) {
                    self.focus = NewConvFocus::ModeSelect;
                    self.dropdown = OpenDropdown::Mode;
                    self.dropdown_cursor = self.mode_idx;
                    self.dropdown_scroll = 0;
                } else if rect_contains(self.hit.options_inner, col, row) {
                    let idx = self.scroll_offset + (row - self.hit.options_inner.y) as usize;
                    if idx < self.filtered_options.len() {
                        if self.selected_index == idx && self.focus == NewConvFocus::Options {
                            if let Some(choice) = self.confirm() {
                                return ModalAction::Dismiss(Some(choice));
                            }
                        } else {
                            self.selected_index = idx;
                            self.focus = NewConvFocus::Options;
                        }
                    }
                }
                ModalAction::Continue
            }
            _ => ModalAction::Continue,
        }
    }

    /// Render full-width centered popup (for `tmux display-popup`).
    pub fn render_popup(&mut self, frame: &mut Frame, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let bg_block = Block::default().style(Style::default().bg(BG_SCREEN).fg(FG_PRIMARY));
        frame.render_widget(bg_block, area);

        let pad_x = if area.width >= 16 { 2 } else { 0 };
        let pad_y = if area.height >= 12 { 1 } else { 0 };
        let inner = Rect {
            x: area.x.saturating_add(pad_x),
            y: area.y.saturating_add(pad_y),
            width: area.width.saturating_sub(pad_x * 2),
            height: area.height.saturating_sub(pad_y * 2),
        };
        if inner.width < 10 || inner.height < 8 {
            return;
        }

        let compact = inner.height < 18;
        let gap_h = if compact { 0 } else { 1 };
        let subtitle_h = if compact { 1 } else { 2 };
        let action_h = if inner.height < 13 { 1 } else { 3 };
        let select_h = if inner.height < 12 { 1 } else { 3 };

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(subtitle_h), // 0: subtitle
                Constraint::Length(3),          // 1: filter input
                Constraint::Length(gap_h),      // 2: gap
                Constraint::Min(3),             // 3: options list
                Constraint::Length(gap_h),      // 4: gap
                Constraint::Length(select_h),   // 5: model + mode selects
                Constraint::Length(gap_h),      // 6: gap
                Constraint::Length(action_h),   // 7: hint + cancel + start
            ])
            .split(inner);

        if chunks[0].height > 0 {
            let subtitle = Paragraph::new(truncate_str_to_width(
                "Choose where to start the new conversation",
                chunks[0].width as usize,
            ))
            .style(Style::default().fg(FG_MUTED).bg(BG_SCREEN));
            frame.render_widget(subtitle, chunks[0]);
        }

        self.render_filter_box(frame, chunks[1], BG_SCREEN);
        self.render_options_list(frame, chunks[3], BG_PREVIEW);

        if chunks[5].height > 0 {
            let param_cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(50),
                    Constraint::Length(1),
                    Constraint::Percentage(50),
                ])
                .split(chunks[5]);
            let model_label = self.current_model_label().to_string();
            self.render_select_box(
                frame,
                param_cols[0],
                &model_label,
                self.focus == NewConvFocus::ModelSelect,
            );
            self.hit.model_select = param_cols[0];
            self.render_select_box(
                frame,
                param_cols[2],
                MODE_OPTIONS[self.mode_idx].0,
                self.focus == NewConvFocus::ModeSelect,
            );
            self.hit.mode_select = param_cols[2];
        } else {
            self.hit.model_select = Rect::default();
            self.hit.mode_select = Rect::default();
        }

        if chunks[7].height > 0 {
            let btn_width = 14u16
                .min(chunks[7].width / 4)
                .max(8.min(chunks[7].width / 2));
            let action_cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Min(0),
                    Constraint::Length(btn_width),
                    Constraint::Length(1),
                    Constraint::Length(btn_width),
                ])
                .split(chunks[7]);

            if action_cols[0].width > 0 && action_cols[0].height > 0 {
                let hint_y_offset = if action_cols[0].height >= 3 { 1 } else { 0 };
                let hint_area = Rect {
                    y: action_cols[0].y + hint_y_offset,
                    height: action_cols[0].height.saturating_sub(hint_y_offset),
                    ..action_cols[0]
                };
                let hint = Paragraph::new(Line::from(Span::styled(
                    "Enter start · ↑/↓ navigate · Tab controls · Esc cancel",
                    Style::default().fg(FG_DIM),
                )))
                .style(Style::default().bg(BG_SCREEN))
                .wrap(Wrap { trim: true });
                frame.render_widget(hint, hint_area);
            }

            if chunks[7].height >= 3 {
                self.render_button(
                    frame,
                    action_cols[1],
                    "Cancel",
                    BG_BTN,
                    FG_PRIMARY,
                    self.focus == NewConvFocus::BtnCancel,
                );
                self.render_button(
                    frame,
                    action_cols[3],
                    "Start",
                    BG_BTN_PRIMARY,
                    FG_WHITE,
                    self.focus == NewConvFocus::BtnStart,
                );
            } else {
                self.render_compact_button(
                    frame,
                    action_cols[1],
                    "Cancel",
                    BG_BTN,
                    FG_PRIMARY,
                    self.focus == NewConvFocus::BtnCancel,
                );
                self.render_compact_button(
                    frame,
                    action_cols[3],
                    "Start",
                    BG_BTN_PRIMARY,
                    FG_WHITE,
                    self.focus == NewConvFocus::BtnStart,
                );
            }
            self.hit.btn_cancel = action_cols[1];
            self.hit.btn_start = action_cols[3];
        } else {
            self.hit.btn_cancel = Rect::default();
            self.hit.btn_start = Rect::default();
        }

        self.render_dropdown_overlay(frame, area);
    }

    /// Render compact centered overlay card inside the narrow sidebar (fallback when no tmux popup).
    pub fn render_narrow_modal(&mut self, frame: &mut Frame, area: Rect) {
        let card_w = ((area.width as f32 * 0.96).round() as u16)
            .min(64)
            .min(area.width)
            .max(20.min(area.width));
        let card_h = ((area.height as f32 * 0.92).round() as u16)
            .min(28)
            .min(area.height)
            .max(16.min(area.height));
        let card = centered_rect(area, card_w, card_h);

        frame.render_widget(Clear, card);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(FG_BLUE).bg(BG_SURFACE))
            .style(Style::default().bg(BG_SURFACE).fg(FG_PRIMARY));
        frame.render_widget(block, card);

        let inner = Rect {
            x: card.x + 2,
            y: card.y + 1,
            width: card.width.saturating_sub(4),
            height: card.height.saturating_sub(2),
        };
        if inner.width < 8 || inner.height < 12 {
            return;
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2), // title
                Constraint::Length(3), // filter
                Constraint::Min(4),    // options
                Constraint::Length(3), // model select
                Constraint::Length(3), // mode select
                Constraint::Length(1), // start btn
                Constraint::Length(1), // gap
                Constraint::Length(1), // cancel btn
            ])
            .split(inner);

        frame.render_widget(
            Paragraph::new("New conversation").style(
                Style::default()
                    .fg(FG_PRIMARY)
                    .bg(BG_SURFACE)
                    .add_modifier(Modifier::BOLD),
            ),
            chunks[0],
        );
        self.render_filter_box(frame, chunks[1], BG_SURFACE);
        self.render_options_list(frame, chunks[2], BG_SCREEN);

        let model_label = self.current_model_label().to_string();
        self.render_select_box(
            frame,
            chunks[3],
            &model_label,
            self.focus == NewConvFocus::ModelSelect,
        );
        self.hit.model_select = chunks[3];

        self.render_select_box(
            frame,
            chunks[4],
            MODE_OPTIONS[self.mode_idx].0,
            self.focus == NewConvFocus::ModeSelect,
        );
        self.hit.mode_select = chunks[4];

        self.render_compact_button(
            frame,
            chunks[5],
            "Start",
            BG_BTN_PRIMARY,
            FG_WHITE,
            self.focus == NewConvFocus::BtnStart,
        );
        self.hit.btn_start = chunks[5];

        self.render_compact_button(
            frame,
            chunks[7],
            "Cancel",
            BG_BTN,
            FG_PRIMARY,
            self.focus == NewConvFocus::BtnCancel,
        );
        self.hit.btn_cancel = chunks[7];

        self.render_dropdown_overlay(frame, area);
    }

    fn render_filter_box(&mut self, frame: &mut Frame, area: Rect, outer_bg: Color) {
        self.hit.filter = area;
        if area.width < 3 || area.height < 3 {
            return;
        }
        let focused = self.focus == NewConvFocus::Filter;
        let border_fg = if focused { FG_BLUE } else { BORDER_DEFAULT };
        let input_bg = if focused { BG_INPUT_FOCUS } else { BG_SCREEN };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_fg).bg(outer_bg))
            .style(Style::default().bg(input_bg));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let max_w = inner.width.saturating_sub(2) as usize;
        let (line, cursor_off) = if self.filter.is_empty() {
            (
                Line::from(vec![
                    Span::raw(" "),
                    Span::styled(
                        truncate_str_to_width("Filter project or folder...", max_w),
                        Style::default().fg(FG_DIM),
                    ),
                ]),
                0u16,
            )
        } else {
            let (visible, cur_off) = visible_input_window(&self.filter, self.filter_cursor, max_w);
            (
                Line::from(vec![
                    Span::raw(" "),
                    Span::styled(visible, Style::default().fg(FG_PRIMARY)),
                ]),
                cur_off,
            )
        };
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(input_bg)),
            inner,
        );

        if focused {
            let cx = inner.x + 1 + cursor_off.min(inner.width.saturating_sub(2));
            frame.set_cursor_position((cx, inner.y));
        }
    }

    fn render_options_list(&mut self, frame: &mut Frame, area: Rect, list_bg: Color) {
        let focused = self.focus == NewConvFocus::Options || self.focus == NewConvFocus::Filter;
        let border_fg = if self.focus == NewConvFocus::Options {
            FG_BLUE
        } else {
            BORDER_DEFAULT
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_fg).bg(list_bg))
            .style(Style::default().bg(list_bg));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.hit.options_inner = inner;

        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let visible_h = inner.height as usize;
        if self.selected_index < self.scroll_offset {
            self.scroll_offset = self.selected_index;
        } else if self.selected_index >= self.scroll_offset + visible_h {
            self.scroll_offset = self.selected_index + 1 - visible_h;
        }

        let buf = frame.buffer_mut();
        for row_idx in 0..visible_h {
            let opt_idx = self.scroll_offset + row_idx;
            let y = inner.y + row_idx as u16;
            let Some(opt) = self.filtered_options.get(opt_idx) else {
                break;
            };
            let selected = opt_idx == self.selected_index;
            let (row_bg, border_fg, label_fg, sub_fg) = if selected {
                if focused {
                    (
                        BG_HL_FOCUSED,
                        FG_BLUE_LIGHT,
                        FG_WHITE,
                        Color::Rgb(0xdb, 0xea, 0xfe),
                    )
                } else {
                    (BG_HL_UNFOCUSED, FG_BLUE, FG_PRIMARY, FG_MUTED)
                }
            } else {
                (list_bg, list_bg, FG_PRIMARY, FG_MUTED)
            };

            // Fill background across row
            for x in inner.x..inner.x + inner.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(Style::default().bg(row_bg));
            }
            // Left outer border glyph ▌
            buf[(inner.x, y)]
                .set_symbol("▌")
                .set_style(Style::default().fg(border_fg).bg(row_bg));

            let content_x = inner.x + 2;
            let avail = inner.width.saturating_sub(3) as usize;
            if avail == 0 {
                continue;
            }
            let combined = if opt.subtitle.is_empty() {
                truncate_str_to_width(&opt.label, avail)
            } else {
                let full = format!("{} {}", opt.label, opt.subtitle);
                truncate_str_to_width(&full, avail)
            };
            let label_chars = opt.label.chars().count();
            let mut cur_x = content_x;
            for (ci, ch) in combined.chars().enumerate() {
                let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
                if cur_x + cw > inner.x + inner.width - 1 {
                    break;
                }
                let style = if ci < label_chars {
                    Style::default()
                        .fg(label_fg)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(sub_fg).bg(row_bg)
                };
                let mut tmp = [0u8; 4];
                buf[(cur_x, y)]
                    .set_symbol(ch.encode_utf8(&mut tmp))
                    .set_style(style);
                cur_x += cw.max(1);
            }
        }
    }

    fn render_select_box(&self, frame: &mut Frame, area: Rect, label: &str, focused: bool) {
        if area.width < 3 || area.height == 0 {
            return;
        }
        let border_fg = if focused { FG_BLUE } else { BORDER_DEFAULT };
        let bg = if focused { BG_INPUT_FOCUS } else { BG_SURFACE };
        let inner = if area.height >= 3 {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_fg).bg(bg))
                .style(Style::default().bg(bg).fg(FG_PRIMARY));
            let inner = block.inner(area);
            frame.render_widget(block, area);
            inner
        } else {
            area
        };

        if inner.width < 3 || inner.height == 0 {
            return;
        }
        let max_label = inner.width.saturating_sub(4) as usize;
        let trunc = truncate_str_to_width(label, max_label);
        let pad = inner.width.saturating_sub(trunc.width() as u16 + 3) as usize;
        let line = Line::from(vec![
            Span::raw(" "),
            Span::styled(trunc, Style::default().fg(FG_PRIMARY)),
            Span::raw(" ".repeat(pad)),
            Span::styled("▼ ", Style::default().fg(FG_MUTED)),
        ]);
        frame.render_widget(Paragraph::new(line).style(Style::default().bg(bg)), inner);
    }

    fn render_button(
        &self,
        frame: &mut Frame,
        area: Rect,
        label: &str,
        bg: Color,
        fg: Color,
        focused: bool,
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let border_fg = if focused { FG_BLUE_LIGHT } else { bg };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_fg).bg(bg))
            .style(Style::default().bg(bg));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let style = Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD);
        frame.render_widget(
            Paragraph::new(label)
                .alignment(Alignment::Center)
                .style(style),
            inner,
        );
    }

    fn render_compact_button(
        &self,
        frame: &mut Frame,
        area: Rect,
        label: &str,
        bg: Color,
        fg: Color,
        focused: bool,
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let effective_bg = if focused { BG_HL_FOCUSED } else { bg };
        let effective_fg = if focused { FG_WHITE } else { fg };
        let text = if focused {
            format!("▸ {} ◂", label)
        } else {
            label.to_string()
        };
        frame.render_widget(
            Paragraph::new(text).alignment(Alignment::Center).style(
                Style::default()
                    .fg(effective_fg)
                    .bg(effective_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            area,
        );
    }

    fn render_dropdown_overlay(&mut self, frame: &mut Frame, bounds: Rect) {
        if self.dropdown == OpenDropdown::None {
            self.hit.dropdown = Rect::default();
            return;
        }
        let (anchor, labels): (Rect, Vec<String>) = match self.dropdown {
            OpenDropdown::Model => (
                self.hit.model_select,
                self.model_options.iter().map(|m| m.label.clone()).collect(),
            ),
            OpenDropdown::Mode => (
                self.hit.mode_select,
                MODE_OPTIONS.iter().map(|(l, _)| (*l).to_string()).collect(),
            ),
            OpenDropdown::None => return,
        };
        if labels.is_empty() {
            self.hit.dropdown = Rect::default();
            return;
        }
        let max_popup_h = bounds.height.min(14).max(3.min(bounds.height));
        let popup_h = (labels.len() as u16 + 2).min(max_popup_h);
        let popup_w = anchor.width.max(24).min(bounds.width);
        let y = if anchor.y >= popup_h {
            anchor.y - popup_h
        } else {
            (anchor.y + anchor.height).min(bounds.height.saturating_sub(popup_h))
        };
        let x = anchor.x.min(bounds.width.saturating_sub(popup_w));
        let rect = Rect {
            x,
            y,
            width: popup_w,
            height: popup_h,
        };
        self.hit.dropdown = rect;

        frame.render_widget(Clear, rect);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(FG_BLUE).bg(BG_SURFACE))
            .style(Style::default().bg(BG_SURFACE));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);

        let visible_h = inner.height as usize;
        if visible_h == 0 {
            return;
        }
        if self.dropdown_cursor < self.dropdown_scroll {
            self.dropdown_scroll = self.dropdown_cursor;
        } else if self.dropdown_cursor >= self.dropdown_scroll + visible_h {
            self.dropdown_scroll = self.dropdown_cursor + 1 - visible_h;
        }
        let max_scroll = labels.len().saturating_sub(visible_h);
        self.dropdown_scroll = self.dropdown_scroll.min(max_scroll);

        let lines: Vec<Line> = labels
            .iter()
            .enumerate()
            .skip(self.dropdown_scroll)
            .take(visible_h)
            .map(|(i, lbl)| {
                let selected = i == self.dropdown_cursor;
                let style = if selected {
                    Style::default()
                        .fg(FG_WHITE)
                        .bg(BG_HL_FOCUSED)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(FG_PRIMARY).bg(BG_SURFACE)
                };
                let padded = format!(
                    " {}",
                    truncate_str_to_width(lbl, inner.width.saturating_sub(2) as usize)
                );
                Line::from(Span::styled(padded, style))
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

/// Build user-facing shortcuts and configuration cheatsheet lines.
pub fn build_help_lines(config_path: &Path) -> Vec<Line<'static>> {
    let hdr = Style::default().fg(FG_BLUE).add_modifier(Modifier::BOLD);
    let key = Style::default().fg(FG_PRIMARY).add_modifier(Modifier::BOLD);
    let txt = Style::default().fg(FG_PRIMARY);
    let dim = Style::default().fg(FG_MUTED);

    let row = |k: &'static str, pad: &'static str, desc: &'static str| -> Line<'static> {
        Line::from(vec![
            Span::raw("  "),
            Span::styled(k, key),
            Span::raw(pad),
            Span::styled(desc, txt),
        ])
    };

    vec![
        Line::from(Span::styled("Navigation", hdr)),
        row(
            "Enter",
            "            ",
            "Open or focus conversation in the right pane",
        ),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("↑ / ↓", key),
            Span::styled(" or ", txt),
            Span::styled("j / k", key),
            Span::raw("   "),
            Span::styled("Move through the list", txt),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("Space", key),
            Span::styled(" / ", txt),
            Span::styled("← →", key),
            Span::raw("      "),
            Span::styled("Collapse or expand a group", txt),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("/", key),
            Span::raw("                "),
            Span::styled("Search (", txt),
            Span::styled("Ctrl+f", key),
            Span::styled(" toggles title / full-text)", txt),
        ]),
        row(
            "!",
            "                ",
            "Jump to next conversation needing attention",
        ),
        row("Esc", "              ", "Clear search or exit search input"),
        Line::from(""),
        Line::from(Span::styled("Conversations & view", hdr)),
        row(
            "n",
            "                ",
            "New conversation in current project (or picker)",
        ),
        row(
            "N",
            "                ",
            "Open project, model, and mode picker",
        ),
        row("g", "                ", "Toggle grouping: Project ↔ Status"),
        row("p", "                ", "Show or hide quick preview"),
        row("f", "                ", "Show or hide top Pinned section"),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("u", key),
            Span::styled(" / ", txt),
            Span::styled("U", key),
            Span::raw("            "),
            Span::styled("Unpin one or all conversations in this sidebar", txt),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("x", key),
            Span::styled(" / ", txt),
            Span::styled("X", key),
            Span::raw("            "),
            Span::styled("Close open session (or all open sessions)", txt),
        ]),
        row(
            "s",
            "                ",
            "Show or hide subagent conversations",
        ),
        row("r", "                ", "Refresh now"),
        row(
            "q",
            "                ",
            "Open quit dialog (detach or quit all)",
        ),
        Line::from(""),
        Line::from(Span::styled("Panes & session (works from any pane)", hdr)),
        row(
            "Alt+← / Alt+→",
            "    ",
            "Switch focus between sidebar and conversation",
        ),
        row("Alt+h / Alt+l", "    ", "Alternative keys to switch panes"),
        row("Alt+b", "            ", "Hide or show the sidebar"),
        row("Alt+[ / Alt+]", "    ", "Shrink or widen the sidebar"),
        row(
            "Ctrl+q",
            "           ",
            "Open quit dialog (detach or close all sessions)",
        ),
        Line::from(""),
        Line::from(Span::styled("Preferences", hdr)),
        Line::from(vec![
            Span::styled("  Optional config: ", txt),
            Span::styled(config_path.display().to_string(), dim),
        ]),
    ]
}

#[derive(Debug, Clone)]
pub struct HelpState {
    pub config_path: PathBuf,
    pub scroll: u16,
    btn_close: Rect,
}

impl HelpState {
    pub fn new(config_path: PathBuf) -> Self {
        Self {
            config_path,
            scroll: 0,
            btn_close: Rect::default(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ModalAction<()> {
        if key.kind == KeyEventKind::Release {
            return ModalAction::Continue;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Enter => {
                ModalAction::Dismiss(None)
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                ModalAction::Dismiss(None)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll = self.scroll.saturating_add(1);
                ModalAction::Continue
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll = self.scroll.saturating_sub(1);
                ModalAction::Continue
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(6);
                ModalAction::Continue
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(6);
                ModalAction::Continue
            }
            _ => ModalAction::Continue,
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> ModalAction<()> {
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                self.scroll = self.scroll.saturating_add(2);
                ModalAction::Continue
            }
            MouseEventKind::ScrollUp => {
                self.scroll = self.scroll.saturating_sub(2);
                ModalAction::Continue
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if rect_contains(self.btn_close, mouse.column, mouse.row) {
                    return ModalAction::Dismiss(None);
                }
                ModalAction::Continue
            }
            _ => ModalAction::Continue,
        }
    }

    pub fn render_popup(&mut self, frame: &mut Frame, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        frame.render_widget(
            Block::default().style(Style::default().bg(BG_SCREEN).fg(FG_PRIMARY)),
            area,
        );
        let pad_x = if area.width >= 16 { 2 } else { 0 };
        let pad_y = if area.height >= 10 { 1 } else { 0 };
        let inner = Rect {
            x: area.x.saturating_add(pad_x),
            y: area.y.saturating_add(pad_y),
            width: area.width.saturating_sub(pad_x * 2),
            height: area.height.saturating_sub(pad_y * 2),
        };
        if inner.width < 10 || inner.height < 6 {
            return;
        }
        let action_h = if inner.height < 10 { 1 } else { 3 };
        let gap_h = if inner.height < 10 { 0 } else { 1 };
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(3),
                Constraint::Length(gap_h),
                Constraint::Length(action_h),
            ])
            .split(inner);

        let scroll_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(BORDER_SUBTLE).bg(BG_PREVIEW))
            .style(Style::default().bg(BG_PREVIEW));
        let text_area = scroll_block.inner(chunks[0]);
        frame.render_widget(scroll_block, chunks[0]);

        let text_pad_x = if text_area.width >= 12 { 2 } else { 0 };
        let text_pad_y = if text_area.height >= 6 { 1 } else { 0 };
        let padded = Rect {
            x: text_area.x.saturating_add(text_pad_x),
            y: text_area.y.saturating_add(text_pad_y),
            width: text_area.width.saturating_sub(text_pad_x * 2),
            height: text_area.height.saturating_sub(text_pad_y * 2),
        };
        if padded.width > 0 && padded.height > 0 {
            let lines = build_help_lines(&self.config_path);
            let max_scroll = lines.len().saturating_sub(padded.height as usize) as u16;
            self.scroll = self.scroll.min(max_scroll);
            frame.render_widget(
                Paragraph::new(lines)
                    .style(Style::default().bg(BG_PREVIEW).fg(FG_PRIMARY))
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll, 0)),
                padded,
            );
        }

        if chunks[2].height > 0 {
            let btn_w = 14u16.min(chunks[2].width);
            let action_cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(0), Constraint::Length(btn_w)])
                .split(chunks[2]);
            if action_cols[0].width > 0 && action_cols[0].height > 0 {
                let y_off = if action_cols[0].height >= 3 { 1 } else { 0 };
                let hint_area = Rect {
                    y: action_cols[0].y + y_off,
                    height: 1,
                    ..action_cols[0]
                };
                frame.render_widget(
                    Paragraph::new("Esc, q, or Enter to close")
                        .style(Style::default().fg(FG_DIM).bg(BG_SCREEN)),
                    hint_area,
                );
            }

            if chunks[2].height >= 3 {
                let btn_block = Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(FG_BLUE_LIGHT).bg(BG_BTN_PRIMARY))
                    .style(Style::default().bg(BG_BTN_PRIMARY));
                let btn_inner = btn_block.inner(action_cols[1]);
                frame.render_widget(btn_block, action_cols[1]);
                if btn_inner.width > 0 && btn_inner.height > 0 {
                    frame.render_widget(
                        Paragraph::new("Close").alignment(Alignment::Center).style(
                            Style::default()
                                .fg(FG_WHITE)
                                .bg(BG_BTN_PRIMARY)
                                .add_modifier(Modifier::BOLD),
                        ),
                        btn_inner,
                    );
                }
            } else {
                frame.render_widget(
                    Paragraph::new("Close").alignment(Alignment::Center).style(
                        Style::default()
                            .fg(FG_WHITE)
                            .bg(BG_BTN_PRIMARY)
                            .add_modifier(Modifier::BOLD),
                    ),
                    action_cols[1],
                );
            }
            self.btn_close = action_cols[1];
        } else {
            self.btn_close = Rect::default();
        }
    }

    pub fn render_narrow_modal(&mut self, frame: &mut Frame, area: Rect) {
        let card_w = ((area.width as f32 * 0.96).round() as u16)
            .min(64)
            .min(area.width)
            .max(20.min(area.width));
        let card_h = ((area.height as f32 * 0.92).round() as u16)
            .min(area.height)
            .max(10.min(area.height));
        let card = centered_rect(area, card_w, card_h);

        frame.render_widget(Clear, card);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(FG_BLUE).bg(BG_SURFACE))
            .style(Style::default().bg(BG_SURFACE).fg(FG_PRIMARY));
        frame.render_widget(block, card);

        let inner = Rect {
            x: card.x + 2,
            y: card.y + 1,
            width: card.width.saturating_sub(4),
            height: card.height.saturating_sub(2),
        };
        if inner.width < 8 || inner.height < 6 {
            return;
        }
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Min(3),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(inner);

        frame.render_widget(
            Paragraph::new("Shortcuts & help").style(
                Style::default()
                    .fg(FG_PRIMARY)
                    .bg(BG_SURFACE)
                    .add_modifier(Modifier::BOLD),
            ),
            chunks[0],
        );

        let lines = build_help_lines(&self.config_path);
        let max_scroll = lines.len().saturating_sub(chunks[1].height as usize) as u16;
        self.scroll = self.scroll.min(max_scroll);
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::default().bg(BG_PREVIEW).fg(FG_PRIMARY))
                .wrap(Wrap { trim: false })
                .scroll((self.scroll, 0)),
            chunks[1],
        );

        frame.render_widget(
            Paragraph::new("▸ Close ◂")
                .alignment(Alignment::Center)
                .style(
                    Style::default()
                        .fg(FG_WHITE)
                        .bg(BG_BTN_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ),
            chunks[3],
        );
        self.btn_close = chunks[3];
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitChoice {
    Detach,
    QuitAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitFocus {
    Detach,
    QuitAll,
    Cancel,
}

impl QuitFocus {
    fn next(self) -> Self {
        match self {
            Self::Detach => Self::QuitAll,
            Self::QuitAll => Self::Cancel,
            Self::Cancel => Self::Detach,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::Detach => Self::Cancel,
            Self::QuitAll => Self::Detach,
            Self::Cancel => Self::QuitAll,
        }
    }
}

#[derive(Debug, Clone)]
pub struct QuitModalState {
    pub open_count: usize,
    pub active_count: usize,
    /// Defaults to Detach so pressing Enter never closes running sessions unexpectedly.
    pub focus: QuitFocus,
    btn_detach: Rect,
    btn_quit_all: Rect,
    btn_cancel: Rect,
}

impl QuitModalState {
    pub fn new(open_count: usize, active_count: usize) -> Self {
        Self {
            open_count,
            active_count: active_count.min(open_count),
            focus: QuitFocus::Detach,
            btn_detach: Rect::default(),
            btn_quit_all: Rect::default(),
            btn_cancel: Rect::default(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ModalAction<QuitChoice> {
        if key.kind == KeyEventKind::Release {
            return ModalAction::Continue;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') | KeyCode::Char('q') => ModalAction::Dismiss(None),
                _ => ModalAction::Continue,
            };
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            return ModalAction::Continue;
        }
        match key.code {
            KeyCode::Esc => ModalAction::Dismiss(None),
            KeyCode::Char('d') | KeyCode::Char('D') => {
                ModalAction::Dismiss(Some(QuitChoice::Detach))
            }
            KeyCode::Tab
            | KeyCode::Down
            | KeyCode::Right
            | KeyCode::Char('j')
            | KeyCode::Char('l') => {
                self.focus = self.focus.next();
                ModalAction::Continue
            }
            KeyCode::BackTab
            | KeyCode::Up
            | KeyCode::Left
            | KeyCode::Char('k')
            | KeyCode::Char('h') => {
                self.focus = self.focus.prev();
                ModalAction::Continue
            }
            KeyCode::Enter | KeyCode::Char(' ') => match self.focus {
                QuitFocus::Detach => ModalAction::Dismiss(Some(QuitChoice::Detach)),
                QuitFocus::QuitAll => ModalAction::Dismiss(Some(QuitChoice::QuitAll)),
                QuitFocus::Cancel => ModalAction::Dismiss(None),
            },
            _ => ModalAction::Continue,
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> ModalAction<QuitChoice> {
        if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
            if rect_contains(self.btn_detach, mouse.column, mouse.row) {
                return ModalAction::Dismiss(Some(QuitChoice::Detach));
            }
            if rect_contains(self.btn_quit_all, mouse.column, mouse.row) {
                return ModalAction::Dismiss(Some(QuitChoice::QuitAll));
            }
            if rect_contains(self.btn_cancel, mouse.column, mouse.row) {
                return ModalAction::Dismiss(None);
            }
        }
        ModalAction::Continue
    }

    fn summary_lines(&self, bg: Color) -> Vec<Line<'static>> {
        let noun = if self.open_count == 1 {
            "conversation"
        } else {
            "conversations"
        };
        if self.open_count == 0 {
            vec![
                Line::from(Span::styled(
                    "No open conversations.",
                    Style::default()
                        .fg(FG_PRIMARY)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    "Detach to leave agyr ready, or quit completely.",
                    Style::default().fg(FG_BODY).bg(bg),
                )),
            ]
        } else if self.active_count > 0 {
            vec![
                Line::from(Span::styled(
                    format!(
                        "{} open {} ({} active).",
                        self.open_count, noun, self.active_count
                    ),
                    Style::default()
                        .fg(FG_ORANGE)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    "Detach keeps them running in the background.",
                    Style::default().fg(FG_BODY).bg(bg),
                )),
                Line::from(Span::styled(
                    "Run agyr anytime to return where you left off.",
                    Style::default().fg(FG_MUTED).bg(bg),
                )),
            ]
        } else {
            vec![
                Line::from(Span::styled(
                    format!("{} open {}.", self.open_count, noun),
                    Style::default()
                        .fg(FG_PRIMARY)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    "Detach keeps them open in the background.",
                    Style::default().fg(FG_BODY).bg(bg),
                )),
                Line::from(Span::styled(
                    "Run agyr anytime to return where you left off.",
                    Style::default().fg(FG_MUTED).bg(bg),
                )),
            ]
        }
    }

    fn render_action_row(
        frame: &mut Frame,
        area: Rect,
        label: &str,
        focused: bool,
        colors: (Color, Color),
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let (bg, fg) = colors;
        let text = if focused {
            format!("▸ {} ◂", label)
        } else {
            label.to_string()
        };
        let shown = truncate_str_to_width(&text, area.width as usize);
        frame.render_widget(
            Paragraph::new(shown)
                .alignment(Alignment::Center)
                .style(Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD)),
            area,
        );
    }

    fn render_buttons(
        &mut self,
        frame: &mut Frame,
        detach_area: Rect,
        quit_area: Rect,
        cancel_area: Rect,
    ) {
        let narrow = detach_area.width < 26;
        let detach_label = if narrow {
            "Detach"
        } else if self.open_count > 0 {
            "Detach (keep running)"
        } else {
            "Detach (stay ready)"
        };
        let quit_label = if self.open_count == 0 {
            if narrow { "Quit" } else { "Quit agyr" }
        } else if narrow {
            "Quit all"
        } else {
            "Quit & close all"
        };

        let detach_focused = self.focus == QuitFocus::Detach;
        Self::render_action_row(
            frame,
            detach_area,
            detach_label,
            detach_focused,
            if detach_focused {
                (BG_BTN_PRIMARY, FG_WHITE)
            } else {
                (BG_HL_UNFOCUSED, FG_PRIMARY)
            },
        );
        self.btn_detach = detach_area;

        let quit_focused = self.focus == QuitFocus::QuitAll;
        Self::render_action_row(
            frame,
            quit_area,
            quit_label,
            quit_focused,
            if quit_focused {
                (FG_ORANGE, BG_SCREEN)
            } else {
                (BG_BTN_WARNING, FG_WHITE)
            },
        );
        self.btn_quit_all = quit_area;

        let cancel_focused = self.focus == QuitFocus::Cancel;
        Self::render_action_row(
            frame,
            cancel_area,
            "Cancel",
            cancel_focused,
            if cancel_focused {
                (BG_HL_FOCUSED, FG_WHITE)
            } else {
                (BG_BTN, FG_PRIMARY)
            },
        );
        self.btn_cancel = cancel_area;
    }

    pub fn render_popup(&mut self, frame: &mut Frame, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        frame.render_widget(
            Block::default().style(Style::default().bg(BG_SCREEN).fg(FG_PRIMARY)),
            area,
        );
        let pad_x = if area.width >= 20 { 2 } else { 0 };
        let pad_y = if area.height >= 10 { 1 } else { 0 };
        let inner = Rect {
            x: area.x.saturating_add(pad_x),
            y: area.y.saturating_add(pad_y),
            width: area.width.saturating_sub(pad_x * 2),
            height: area.height.saturating_sub(pad_y * 2),
        };
        if inner.width < 10 || inner.height < 6 {
            self.btn_detach = Rect::default();
            self.btn_quit_all = Rect::default();
            self.btn_cancel = Rect::default();
            return;
        }

        let roomy = inner.height >= 11;
        let gap = if roomy { 1 } else { 0 };
        let hint_h = if inner.height >= 9 { 1 } else { 0 };
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(2),         // summary
                Constraint::Length(gap),    // gap
                Constraint::Length(1),      // detach btn
                Constraint::Length(gap),    // gap
                Constraint::Length(1),      // quit all btn
                Constraint::Length(gap),    // gap
                Constraint::Length(1),      // cancel btn
                Constraint::Length(gap),    // gap
                Constraint::Length(hint_h), // hints
            ])
            .split(inner);

        frame.render_widget(
            Paragraph::new(self.summary_lines(BG_SCREEN))
                .style(Style::default().bg(BG_SCREEN).fg(FG_PRIMARY))
                .wrap(Wrap { trim: true }),
            chunks[0],
        );

        self.render_buttons(frame, chunks[2], chunks[4], chunks[6]);

        if chunks[8].height > 0 {
            let hint = truncate_str_to_width(
                "d detach · ↑/↓ select · Enter confirm · Esc cancel",
                chunks[8].width as usize,
            );
            frame.render_widget(
                Paragraph::new(hint)
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(FG_DIM).bg(BG_SCREEN)),
                chunks[8],
            );
        }
    }

    pub fn render_narrow_modal(&mut self, frame: &mut Frame, area: Rect) {
        let card_w = ((area.width as f32 * 0.94).round() as u16)
            .min(48)
            .min(area.width)
            .max(20.min(area.width));
        let card_h = 13u16.min(area.height).max(9.min(area.height));
        let card = centered_rect(area, card_w, card_h);

        frame.render_widget(Clear, card);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(FG_BLUE).bg(BG_SURFACE))
            .style(Style::default().bg(BG_SURFACE).fg(FG_PRIMARY));
        frame.render_widget(block, card);

        let inner = Rect {
            x: card.x + 2,
            y: card.y + 1,
            width: card.width.saturating_sub(4),
            height: card.height.saturating_sub(2),
        };
        if inner.width < 6 || inner.height < 6 {
            self.btn_detach = Rect::default();
            self.btn_quit_all = Rect::default();
            self.btn_cancel = Rect::default();
            return;
        }

        let gap = if inner.height >= 10 { 1 } else { 0 };
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),   // title
                Constraint::Min(2),      // summary
                Constraint::Length(1),   // detach
                Constraint::Length(gap), // gap
                Constraint::Length(1),   // quit all
                Constraint::Length(gap), // gap
                Constraint::Length(1),   // cancel
            ])
            .split(inner);

        frame.render_widget(
            Paragraph::new("Quit agyr").style(
                Style::default()
                    .fg(FG_BLUE)
                    .bg(BG_SURFACE)
                    .add_modifier(Modifier::BOLD),
            ),
            chunks[0],
        );
        frame.render_widget(
            Paragraph::new(self.summary_lines(BG_SURFACE))
                .style(Style::default().bg(BG_SURFACE).fg(FG_PRIMARY))
                .wrap(Wrap { trim: true }),
            chunks[1],
        );

        self.render_buttons(frame, chunks[2], chunks[4], chunks[6]);
    }
}

#[derive(Debug, Clone)]
pub enum ConfirmKind {
    CloseOne(Box<ConversationItem>),
    CloseAll,
    UnpinAll(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct ConfirmModalState {
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub kind: ConfirmKind,
    /// false = Cancel focused (default safe), true = Confirm focused
    pub confirm_focused: bool,
    btn_confirm: Rect,
    btn_cancel: Rect,
}

impl ConfirmModalState {
    pub fn new(title: String, body: String, confirm_label: String, kind: ConfirmKind) -> Self {
        Self {
            title,
            body,
            confirm_label,
            kind,
            confirm_focused: false,
            btn_confirm: Rect::default(),
            btn_cancel: Rect::default(),
        }
    }

    pub fn close_active(item: ConversationItem) -> Self {
        let body = format!(
            "\"{}\" is still running or awaiting a response.\nClose its background session anyway?",
            item.title
        );
        Self::new(
            "Active conversation".to_string(),
            body,
            "Close session".to_string(),
            ConfirmKind::CloseOne(Box::new(item)),
        )
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ModalAction<bool> {
        if key.kind == KeyEventKind::Release {
            return ModalAction::Continue;
        }
        match key.code {
            KeyCode::Esc => ModalAction::Dismiss(Some(false)),
            KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Char('j')
            | KeyCode::Char('k') => {
                self.confirm_focused = !self.confirm_focused;
                ModalAction::Continue
            }
            KeyCode::Enter | KeyCode::Char(' ') => ModalAction::Dismiss(Some(self.confirm_focused)),
            _ => ModalAction::Continue,
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> ModalAction<bool> {
        if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
            if rect_contains(self.btn_confirm, mouse.column, mouse.row) {
                return ModalAction::Dismiss(Some(true));
            }
            if rect_contains(self.btn_cancel, mouse.column, mouse.row) {
                return ModalAction::Dismiss(Some(false));
            }
        }
        ModalAction::Continue
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        let card_w = ((area.width as f32 * 0.94).round() as u16)
            .min(48)
            .min(area.width)
            .max(22.min(area.width));
        let body_lines_est =
            ((self.body.len() as u16) / card_w.saturating_sub(6).max(1) + 3).min(8);
        let card_h = (body_lines_est + 7)
            .min(area.height)
            .max(9.min(area.height));
        let card = centered_rect(area, card_w, card_h);

        frame.render_widget(Clear, card);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(FG_ORANGE).bg(BG_SURFACE))
            .style(Style::default().bg(BG_SURFACE).fg(FG_PRIMARY));
        frame.render_widget(block, card);

        let inner = Rect {
            x: card.x + 2,
            y: card.y + 1,
            width: card.width.saturating_sub(4),
            height: card.height.saturating_sub(2),
        };
        if inner.width < 6 || inner.height < 6 {
            return;
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2), // title
                Constraint::Min(2),    // body
                Constraint::Length(1), // confirm btn
                Constraint::Length(1), // gap
                Constraint::Length(1), // cancel btn
            ])
            .split(inner);

        frame.render_widget(
            Paragraph::new(self.title.as_str()).style(
                Style::default()
                    .fg(FG_ORANGE)
                    .bg(BG_SURFACE)
                    .add_modifier(Modifier::BOLD),
            ),
            chunks[0],
        );
        frame.render_widget(
            Paragraph::new(self.body.as_str())
                .style(Style::default().fg(FG_BODY).bg(BG_SURFACE))
                .wrap(Wrap { trim: true }),
            chunks[1],
        );

        let confirm_bg = if self.confirm_focused {
            FG_ORANGE
        } else {
            BG_BTN_WARNING
        };
        let confirm_fg = if self.confirm_focused {
            BG_SCREEN
        } else {
            FG_WHITE
        };
        let confirm_text = if self.confirm_focused {
            format!("▸ {} ◂", self.confirm_label)
        } else {
            self.confirm_label.clone()
        };
        frame.render_widget(
            Paragraph::new(confirm_text)
                .alignment(Alignment::Center)
                .style(
                    Style::default()
                        .fg(confirm_fg)
                        .bg(confirm_bg)
                        .add_modifier(Modifier::BOLD),
                ),
            chunks[2],
        );
        self.btn_confirm = chunks[2];

        let cancel_bg = if !self.confirm_focused {
            BG_HL_FOCUSED
        } else {
            BG_BTN
        };
        let cancel_fg = if !self.confirm_focused {
            FG_WHITE
        } else {
            FG_PRIMARY
        };
        let cancel_text = if !self.confirm_focused {
            "▸ Cancel ◂"
        } else {
            "Cancel"
        };
        frame.render_widget(
            Paragraph::new(cancel_text)
                .alignment(Alignment::Center)
                .style(
                    Style::default()
                        .fg(cancel_fg)
                        .bg(cancel_bg)
                        .add_modifier(Modifier::BOLD),
                ),
            chunks[4],
        );
        self.btn_cancel = chunks[4];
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

pub fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect {
        x,
        y,
        width: width.min(area.width),
        height: height.min(area.height),
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Terminal<CrosstermBackend<io::Stdout>>> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        let backend = CrosstermBackend::new(stdout);
        Terminal::new(backend)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture);
    }
}

/// Run the standalone full-width `New conversation` popup inside `tmux display-popup`.
pub fn run_new_conversation_popup(
    mut state: NewConversationState,
    initial_model: &str,
    models_rx: Option<Receiver<Vec<ModelOption>>>,
) -> Option<NewConversationChoice> {
    let Ok(mut terminal) = TerminalGuard::enter() else {
        return None;
    };
    let _guard = TerminalGuard;

    loop {
        if let Some(ref rx) = models_rx
            && let Ok(updated) = rx.try_recv()
        {
            state.set_model_options(updated, initial_model);
        }
        if terminal
            .draw(|f| {
                let area = f.area();
                state.render_popup(f, area);
            })
            .is_err()
        {
            return None;
        }
        if event::poll(Duration::from_millis(100)).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(key)) => {
                    if let ModalAction::Dismiss(res) = state.handle_key(key, false) {
                        return res;
                    }
                }
                Ok(Event::Mouse(mouse)) => {
                    if let ModalAction::Dismiss(res) = state.handle_mouse(mouse) {
                        return res;
                    }
                }
                _ => {}
            }
        }
    }
}

/// Run the standalone `Quit agyr` popup inside `tmux display-popup`.
pub fn run_quit_popup(open_count: usize, active_count: usize) -> Option<QuitChoice> {
    let Ok(mut terminal) = TerminalGuard::enter() else {
        return None;
    };
    let _guard = TerminalGuard;
    let mut state = QuitModalState::new(open_count, active_count);

    loop {
        if terminal
            .draw(|f| {
                let area = f.area();
                state.render_popup(f, area);
            })
            .is_err()
        {
            return None;
        }
        if event::poll(Duration::from_millis(100)).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(key)) => {
                    if let ModalAction::Dismiss(choice) = state.handle_key(key) {
                        return choice;
                    }
                }
                Ok(Event::Mouse(mouse)) => {
                    if let ModalAction::Dismiss(choice) = state.handle_mouse(mouse) {
                        return choice;
                    }
                }
                _ => {}
            }
        }
    }
}

/// Run the standalone full-width `Shortcuts & help` popup inside `tmux display-popup`.
pub fn run_help_popup(config_path: PathBuf) {
    let Ok(mut terminal) = TerminalGuard::enter() else {
        return;
    };
    let _guard = TerminalGuard;
    let mut state = HelpState::new(config_path);

    loop {
        if terminal
            .draw(|f| {
                let area = f.area();
                state.render_popup(f, area);
            })
            .is_err()
        {
            return;
        }
        if event::poll(Duration::from_millis(100)).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(key)) => {
                    if let ModalAction::Dismiss(_) = state.handle_key(key) {
                        return;
                    }
                }
                Ok(Event::Mouse(mouse)) => {
                    if let ModalAction::Dismiss(_) = state.handle_mouse(mouse) {
                        return;
                    }
                }
                _ => {}
            }
        }
    }
}
