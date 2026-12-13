//! Cross-platform Unix process inspector for running `agy` processes, RSS memory, and presence locks.
//!
//! - On Linux, reads `/proc/<pid>/{stat,status,fd}` directly with zero subprocess overhead.
//! - On macOS, queries `ps` for the process tree/RSS and `lsof` (only for matching `agy` PIDs) for
//!   open `.lock` file descriptors.

use crate::models::AgyProcessInfo;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

fn extract_lock_conv_id(target: &str, presence_prefix: &str) -> Option<String> {
    if !target.ends_with(".lock") {
        return None;
    }
    if !(target.starts_with(presence_prefix) || target.contains("/presence/")) {
        return None;
    }
    let name = Path::new(target).file_name()?.to_str()?;
    let conv_id = name.strip_suffix(".lock")?;
    (!conv_id.is_empty()).then(|| conv_id.to_string())
}

/// Read process comm name and ppid from `/proc/<pid>/stat` in a single read.
fn read_comm_and_ppid(proc_dir: &Path) -> (String, i32) {
    let Ok(bytes) = fs::read(proc_dir.join("stat")) else {
        return (String::new(), 0);
    };
    let stat_text = String::from_utf8_lossy(&bytes);
    let Some(lparen) = stat_text.find('(') else {
        return (String::new(), 0);
    };
    let Some(rparen) = stat_text.rfind(')') else {
        return (String::new(), 0);
    };
    if rparen <= lparen {
        return (String::new(), 0);
    }
    let comm = stat_text[lparen + 1..rparen].to_string();
    let rest = stat_text.get(rparen + 2..).unwrap_or("");
    let ppid = rest
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(0);
    (comm, ppid)
}

fn read_rss_kb(proc_dir: &Path) -> u64 {
    let Ok(bytes) = fs::read(proc_dir.join("status")) else {
        return 0;
    };
    let status_text = String::from_utf8_lossy(&bytes);
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn read_presence_locks(proc_dir: &Path, presence_prefix: &str) -> Vec<String> {
    let fd_dir = proc_dir.join("fd");
    let Ok(entries) = fs::read_dir(&fd_dir) else {
        return Vec::new();
    };
    let mut locks = Vec::new();
    for entry in entries.flatten() {
        let Ok(target_path) = fs::read_link(entry.path()) else {
            continue;
        };
        let target = target_path.to_string_lossy();
        if let Some(conv_id) = extract_lock_conv_id(&target, presence_prefix)
            && !locks.iter().any(|existing| existing == &conv_id)
        {
            locks.push(conv_id);
        }
    }
    locks
}

/// Scan a `/proc`-style filesystem in a single pass for running `agy` processes and the global
/// `pid -> ppid` map.
pub fn scan_processes_and_ppids(
    presence_dir: &Path,
    proc_root: &Path,
) -> (Vec<AgyProcessInfo>, HashMap<i32, i32>) {
    let Ok(entries) = fs::read_dir(proc_root) else {
        return (Vec::new(), HashMap::new());
    };

    let resolved_presence =
        fs::canonicalize(presence_dir).unwrap_or_else(|_| presence_dir.to_path_buf());
    let presence_prefix = format!("{}/", resolved_presence.to_string_lossy());

    let mut processes = Vec::new();
    let mut ppid_map = HashMap::new();

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name_str.parse::<i32>() else {
            continue;
        };
        let path = entry.path();
        let (comm, ppid) = read_comm_and_ppid(&path);
        if ppid != 0 {
            ppid_map.insert(pid, ppid);
        }
        if comm != "agy" {
            continue;
        }
        let rss_kb = read_rss_kb(&path);
        let locked_conversation_ids = read_presence_locks(&path, &presence_prefix);
        processes.push(AgyProcessInfo {
            pid,
            ppid,
            rss_kb,
            locked_conversation_ids,
        });
    }

    (processes, ppid_map)
}

/// Parse `ps -ax -o pid=,ppid=,rss=,comm=` output into matching `agy` processes (without locks yet)
/// and the full `pid -> ppid` map.
pub fn parse_ps_output(stdout: &str) -> (Vec<AgyProcessInfo>, HashMap<i32, i32>) {
    let mut processes = Vec::new();
    let mut ppid_map = HashMap::new();

    for raw_line in stdout.lines() {
        let line = raw_line.trim_start();
        if line.is_empty() {
            continue;
        }

        // Extract first 3 whitespace-delimited integers (pid, ppid, rss), preserving spaces in comm.
        let mut rest = line;
        let Some((pid_str, after_pid)) = split_first_token(rest) else {
            continue;
        };
        rest = after_pid;
        let Some((ppid_str, after_ppid)) = split_first_token(rest) else {
            continue;
        };
        rest = after_ppid;
        let Some((rss_str, comm_raw)) = split_first_token(rest) else {
            continue;
        };

        let Ok(pid) = pid_str.parse::<i32>() else {
            continue;
        };
        let Ok(ppid) = ppid_str.parse::<i32>() else {
            continue;
        };
        let rss_kb = rss_str.parse::<u64>().unwrap_or(0);

        if ppid != 0 {
            ppid_map.insert(pid, ppid);
        }

        let comm_trimmed = comm_raw.trim();
        let basename = Path::new(comm_trimmed)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(comm_trimmed);
        if basename != "agy" {
            continue;
        }

        processes.push(AgyProcessInfo {
            pid,
            ppid,
            rss_kb,
            locked_conversation_ids: Vec::new(),
        });
    }

    (processes, ppid_map)
}

fn split_first_token(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(char::is_whitespace) {
        Some(idx) => Some((&trimmed[..idx], trimmed[idx..].trim_start())),
        None => Some((trimmed, "")),
    }
}

/// Parse `lsof -nP -F fn -p <pids>` output into a `pid -> Vec<conv_id>` map of open presence locks.
pub fn parse_lsof_presence_locks(stdout: &str, presence_prefix: &str) -> HashMap<i32, Vec<String>> {
    let mut by_pid: HashMap<i32, Vec<String>> = HashMap::new();
    let mut current_pid: Option<i32> = None;

    for line in stdout.lines() {
        if let Some(pid_str) = line.strip_prefix('p') {
            current_pid = pid_str.trim().parse::<i32>().ok();
        } else if let Some(path_str) = line.strip_prefix('n')
            && let Some(pid) = current_pid
            && let Some(conv_id) = extract_lock_conv_id(path_str.trim(), presence_prefix)
        {
            let entry = by_pid.entry(pid).or_default();
            if !entry.iter().any(|existing| existing == &conv_id) {
                entry.push(conv_id);
            }
        }
    }

    by_pid
}

#[cfg(target_os = "macos")]
fn scan_macos_processes(presence_dir: &Path) -> (Vec<AgyProcessInfo>, HashMap<i32, i32>) {
    let Ok(ps_out) = Command::new("ps")
        .args(["-ax", "-o", "pid=,ppid=,rss=,comm="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return (Vec::new(), HashMap::new());
    };
    if !ps_out.status.success() {
        return (Vec::new(), HashMap::new());
    }

    let (mut processes, ppid_map) = parse_ps_output(&String::from_utf8_lossy(&ps_out.stdout));
    if processes.is_empty() {
        return (processes, ppid_map);
    }

    let pid_list = processes
        .iter()
        .map(|p| p.pid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    if let Ok(lsof_out) = Command::new("lsof")
        .args(["-nP", "-F", "fn", "-p", &pid_list])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    {
        // Note: lsof may exit non-zero if one PID exited mid-scan while still outputting valid data.
        let resolved_presence =
            fs::canonicalize(presence_dir).unwrap_or_else(|_| presence_dir.to_path_buf());
        let presence_prefix = format!("{}/", resolved_presence.to_string_lossy());
        let mut locks_by_pid =
            parse_lsof_presence_locks(&String::from_utf8_lossy(&lsof_out.stdout), &presence_prefix);
        for proc_info in &mut processes {
            if let Some(locks) = locks_by_pid.remove(&proc_info.pid) {
                proc_info.locked_conversation_ids = locks;
            }
        }
    }

    (processes, ppid_map)
}

/// Scan live local `agy` processes using the native OS backend.
pub fn scan_live_processes(presence_dir: &Path) -> (Vec<AgyProcessInfo>, HashMap<i32, i32>) {
    #[cfg(target_os = "macos")]
    {
        scan_macos_processes(presence_dir)
    }
    #[cfg(not(target_os = "macos"))]
    {
        scan_processes_and_ppids(presence_dir, Path::new("/proc"))
    }
}

/// Return true if `pid` equals `ancestor_pid` or has `ancestor_pid` as an ancestor.
pub fn is_descendant_of(pid: i32, ancestor_pid: i32, ppid_map: &HashMap<i32, i32>) -> bool {
    if pid <= 0 || ancestor_pid <= 0 {
        return false;
    }
    let mut cur = pid;
    let mut visited = HashSet::new();
    while cur > 1 && !visited.contains(&cur) {
        if cur == ancestor_pid {
            return true;
        }
        visited.insert(cur);
        cur = *ppid_map.get(&cur).unwrap_or(&0);
    }
    cur == ancestor_pid
}
