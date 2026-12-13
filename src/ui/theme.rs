//! Exact GitHub Dark palette, typography helpers, shimmer animation, and width-safe truncation.

use crate::models::{AttentionReason, ConversationItem, ConversationStatus};
use chrono::{DateTime, Utc};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

// GitHub Dark color palette
pub const BG_SCREEN: Color = Color::Rgb(0x0d, 0x11, 0x17); // #0d1117
pub const BG_SURFACE: Color = Color::Rgb(0x16, 0x1b, 0x22); // #161b22
pub const BG_INPUT_FOCUS: Color = Color::Rgb(0x1c, 0x24, 0x33); // #1c2433
pub const BG_GROUP: Color = Color::Rgb(0x13, 0x18, 0x20); // #131820
pub const BG_ATT_GROUP: Color = Color::Rgb(0x2b, 0x1d, 0x12); // #2b1d12
pub const BG_ATT_ROW: Color = Color::Rgb(0x22, 0x17, 0x0f); // #22170f
pub const BG_PREVIEW: Color = Color::Rgb(0x12, 0x17, 0x1f); // #12171f
pub const BG_BTN: Color = Color::Rgb(0x21, 0x26, 0x2d); // #21262d
pub const BG_BTN_FULLTEXT: Color = Color::Rgb(0x1f, 0x3b, 0x5c); // #1f3b5c
pub const BG_HOVER: Color = Color::Rgb(0x16, 0x22, 0x35); // #162235
pub const BG_HL_UNFOCUSED: Color = Color::Rgb(0x1a, 0x3a, 0x6c); // #1a3a6c
pub const BG_HL_FOCUSED: Color = Color::Rgb(0x1d, 0x4e, 0xd8); // #1d4ed8
pub const BG_ATT_HL_UNFOCUSED: Color = Color::Rgb(0x6e, 0x31, 0x12); // #6e3112
pub const BG_ATT_HL_FOCUSED: Color = Color::Rgb(0x9a, 0x34, 0x12); // #9a3412
pub const BG_BTN_PRIMARY: Color = Color::Rgb(0x1f, 0x6f, 0xeb); // primary button
pub const BG_BTN_WARNING: Color = Color::Rgb(0xb4, 0x53, 0x09); // warning button

pub const FG_PRIMARY: Color = Color::Rgb(0xe6, 0xed, 0xf3); // #e6edf3
pub const FG_BODY: Color = Color::Rgb(0xc9, 0xd1, 0xd9); // #c9d1d9
pub const FG_MUTED: Color = Color::Rgb(0x8b, 0x94, 0x9e); // #8b949e
pub const FG_DIM: Color = Color::Rgb(0x6e, 0x76, 0x81); // #6e7681
pub const FG_BLUE: Color = Color::Rgb(0x58, 0xa6, 0xff); // #58a6ff
pub const FG_BLUE_LIGHT: Color = Color::Rgb(0x93, 0xc5, 0xfd); // #93c5fd
pub const FG_HL_SUB: Color = Color::Rgb(0xdb, 0xea, 0xfe); // #dbeafe
pub const FG_HL_TEXT: Color = Color::Rgb(0xf0, 0xf6, 0xfc); // #f0f6fc
pub const FG_WHITE: Color = Color::Rgb(0xff, 0xff, 0xff); // #ffffff
pub const FG_ORANGE: Color = Color::Rgb(0xf0, 0x88, 0x3e); // #f0883e
pub const FG_ORANGE_LIGHT: Color = Color::Rgb(0xfd, 0xba, 0x74); // #fdba74
pub const FG_GREEN: Color = Color::Rgb(0x3f, 0xb9, 0x50); // #3fb950
pub const FG_GREEN_BRIGHT: Color = Color::Rgb(0x56, 0xd3, 0x64); // #56d364
pub const FG_GREEN_BORDER: Color = Color::Rgb(0x23, 0x86, 0x36); // #238636
pub const FG_SHIMMER_EDGE_ACTIVE: Color = Color::Rgb(0x69, 0xdb, 0x7c); // #69db7c
pub const FG_SHIMMER_EDGE: Color = Color::Rgb(0x8c, 0xe9, 0x9a); // #8ce99a
pub const FG_SHIMMER_PEAK_ACTIVE: Color = Color::Rgb(0xb2, 0xf2, 0xbb); // #b2f2bb
pub const FG_YELLOW: Color = Color::Rgb(0xd2, 0x99, 0x22); // #d29922
pub const FG_STAR: Color = Color::Rgb(0xe3, 0xb3, 0x41); // #e3b341

pub const BORDER_SUBTLE: Color = Color::Rgb(0x21, 0x26, 0x2d); // #21262d
pub const BORDER_DEFAULT: Color = Color::Rgb(0x30, 0x36, 0x3d); // #30363d

/// Format a compact relative timestamp (e.g. `now`, `5m`, `2h`, `3d`, `2mo`).
pub fn format_relative_time(dt: Option<DateTime<Utc>>, now: Option<DateTime<Utc>>) -> String {
    let Some(dt) = dt else {
        return String::new();
    };
    let ref_time = now.unwrap_or_else(Utc::now);
    let delta = ((ref_time - dt).num_milliseconds() as f64 / 1000.0).max(0.0);
    if delta < 60.0 {
        return "now".to_string();
    }
    if delta < 3600.0 {
        return format!("{}m", (delta / 60.0) as i64);
    }
    if delta < 86400.0 {
        return format!("{}h", (delta / 3600.0) as i64);
    }
    let days = (delta / 86400.0) as i64;
    if days < 30 {
        return format!("{}d", days);
    }
    format!("{}mo", days / 30)
}

/// Format RSS kilobytes into human-friendly MB / GB.
pub fn format_ram_mb(rss_kb: u64) -> String {
    if rss_kb == 0 {
        return "0 MB".to_string();
    }
    let mb = rss_kb as f64 / 1024.0;
    if mb >= 1024.0 {
        return format!("{:.1} GB", mb / 1024.0);
    }
    format!("{} MB", mb.round() as u64)
}

pub fn attention_label(reason: AttentionReason) -> &'static str {
    match reason {
        AttentionReason::Question => "Question pending",
        AttentionReason::Approval => "Awaiting approval",
        AttentionReason::Error => "Needs review (error)",
        AttentionReason::None => "Needs attention",
    }
}

pub fn status_icon_parts(
    item: &ConversationItem,
    spinner_frame: usize,
    animate: bool,
) -> (&'static str, Style) {
    match item.status {
        ConversationStatus::Attention => (
            "▲",
            Style::default().fg(FG_ORANGE).add_modifier(Modifier::BOLD),
        ),
        ConversationStatus::Running => {
            if animate {
                let glyph = SPINNER_FRAMES[spinner_frame % SPINNER_FRAMES.len()];
                (
                    glyph,
                    Style::default()
                        .fg(FG_GREEN_BRIGHT)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                (
                    "●",
                    Style::default().fg(FG_GREEN).add_modifier(Modifier::BOLD),
                )
            }
        }
        ConversationStatus::Unread => (
            "◉",
            Style::default().fg(FG_BLUE).add_modifier(Modifier::BOLD),
        ),
        ConversationStatus::Idle => ("○", Style::default().fg(FG_DIM)),
    }
}

/// Render a subtle traveling highlight shimmer across a running conversation title.
/// Returns styled Ratatui spans (completely immune to markup characters like `[/admin]`).
pub fn render_shimmer_title(title: &str, frame: usize, active: bool) -> Vec<Span<'static>> {
    let base_style = if active {
        Style::default().fg(FG_GREEN).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(FG_BODY)
    };
    let chars: Vec<char> = title.chars().collect();
    let n = chars.len();
    if n == 0 {
        return Vec::new();
    }

    let sweep_len = n + 8;
    let pos = ((frame / 2) % sweep_len) as isize - 2;
    let p_start = (pos - 1).max(0) as usize;
    let p_end = (pos + 2).min(n as isize).max(0) as usize;
    if p_start >= n || p_end == 0 {
        return vec![Span::styled(title.to_string(), base_style)];
    }

    let edge_style = if active {
        Style::default()
            .fg(FG_SHIMMER_EDGE_ACTIVE)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(FG_SHIMMER_EDGE)
    };
    let peak_style = if active {
        Style::default()
            .fg(FG_SHIMMER_PEAK_ACTIVE)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(FG_GREEN_BRIGHT)
            .add_modifier(Modifier::BOLD)
    };

    let mut spans = Vec::with_capacity(5);
    let push_slice = |out: &mut Vec<Span<'static>>, a: usize, b: usize, style: Style| {
        if a < b {
            let s: String = chars[a..b].iter().collect();
            out.push(Span::styled(s, style));
        }
    };

    let peak_idx = if pos >= 0 && (pos as usize) < n {
        Some(pos as usize)
    } else {
        None
    };

    push_slice(&mut spans, 0, p_start, base_style);
    if let Some(pk) = peak_idx {
        push_slice(&mut spans, p_start, pk, edge_style);
        push_slice(&mut spans, pk, pk + 1, peak_style);
        push_slice(&mut spans, pk + 1, p_end, edge_style);
    } else {
        push_slice(&mut spans, p_start, p_end, edge_style);
    }
    push_slice(&mut spans, p_end, n, base_style);
    spans
}

/// Compute the horizontally scrolled window of a text input keeping the cursor visible.
/// Returns `(visible_slice, cursor_column_offset)` within `max_width` terminal cells.
pub fn visible_input_window(text: &str, cursor_char_idx: usize, max_width: usize) -> (String, u16) {
    if max_width == 0 || text.is_empty() {
        return (String::new(), 0);
    }
    let chars: Vec<char> = text.chars().collect();
    let clamped_cursor = cursor_char_idx.min(chars.len());
    let widths: Vec<usize> = chars.iter().map(|c| c.width().unwrap_or(0)).collect();

    // Prefix width up to cursor
    let mut prefix = Vec::with_capacity(chars.len() + 1);
    prefix.push(0usize);
    for w in &widths {
        prefix.push(prefix.last().copied().unwrap_or(0) + w);
    }
    let cursor_col = prefix[clamped_cursor];

    // Choose start char index so cursor_col - start_col < max_width (leaving 1 cell for cursor at end)
    let scroll_target = cursor_col.saturating_sub(max_width.saturating_sub(1));
    let mut start_idx = 0;
    while start_idx < clamped_cursor && prefix[start_idx] < scroll_target {
        start_idx += 1;
    }

    let mut out = String::new();
    let mut used_w = 0usize;
    for i in start_idx..chars.len() {
        let cw = widths[i];
        if used_w + cw > max_width {
            break;
        }
        out.push(chars[i]);
        used_w += cw;
    }

    let rel_cursor =
        (cursor_col.saturating_sub(prefix[start_idx])).min(max_width.saturating_sub(1)) as u16;
    (out, rel_cursor)
}

/// Truncate a plain string to fit within `max_width` terminal cells, appending `…` if cut.
pub fn truncate_str_to_width(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if s.width() <= max_width {
        return s.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let target = max_width - 1;
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > target {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Truncate a list of styled spans to fit within `max_width` cells, appending `…` if cut.
pub fn truncate_spans_to_width(
    spans: Vec<Span<'static>>,
    max_width: usize,
    ellipsis_style: Style,
) -> (Vec<Span<'static>>, usize) {
    if max_width == 0 {
        return (Vec::new(), 0);
    }
    let total_w: usize = spans.iter().map(|s| s.content.width()).sum();
    if total_w <= max_width {
        return (spans, total_w);
    }
    if max_width == 1 {
        return (vec![Span::styled("…", ellipsis_style)], 1);
    }

    let target = max_width - 1;
    let mut out = Vec::new();
    let mut cur_w = 0;
    for span in spans {
        let sw = span.content.width();
        if cur_w + sw <= target {
            cur_w += sw;
            out.push(span);
        } else {
            let mut partial = String::new();
            for ch in span.content.chars() {
                let cw = ch.width().unwrap_or(0);
                if cur_w + cw > target {
                    break;
                }
                partial.push(ch);
                cur_w += cw;
            }
            if !partial.is_empty() {
                out.push(Span::styled(partial, span.style));
            }
            break;
        }
    }
    out.push(Span::styled("…", ellipsis_style));
    cur_w += 1;
    (out, cur_w)
}
