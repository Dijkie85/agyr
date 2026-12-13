//! Terminal bell and Kitty OSC 9 desktop notifications via tmux client TTY.

use std::ffi::CString;

/// Strip control characters that could break OSC escape sequences.
pub fn sanitize_osc_text(text: &str) -> String {
    text.chars()
        .filter(|&ch| ch >= ' ' && ch != '\x7f')
        .take(140)
        .collect()
}

/// Emit bell + OSC 9 notification to attached tmux client TTYs.
pub fn send_terminal_alert(ttys: &[String], title: &str, message: &str) -> bool {
    let clean_title = sanitize_osc_text(title);
    let clean_msg = sanitize_osc_text(message);
    let body = if clean_msg.is_empty() {
        clean_title
    } else {
        format!("{}: {}", clean_title, clean_msg)
    };
    // Bell + OSC 9 (supported by Kitty, iTerm2, Ghostty, WezTerm)
    let seq = format!("\x07\x1b]9;{}\x07", body);
    let bytes = seq.as_bytes();

    let mut sent = false;
    for tty_path in ttys {
        if tty_path.is_empty() {
            continue;
        }
        let Ok(cpath) = CString::new(tty_path.as_str()) else {
            continue;
        };
        // Non-blocking open/write so a stuck TTY can never stall the UI.
        unsafe {
            let fd = libc::open(cpath.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK);
            if fd < 0 {
                continue;
            }
            let written = libc::write(fd, bytes.as_ptr() as *const libc::c_void, bytes.len());
            libc::close(fd);
            if written > 0 {
                sent = true;
            }
        }
    }
    sent
}
