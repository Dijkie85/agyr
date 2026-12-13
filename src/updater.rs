//! GitHub Releases binary self-updater with SHA-256 verification and atomic installation.

use crate::config::{AppConfig, AppPaths, atomic_write_json, expand_tilde};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_RELEASE_API_URL: &str =
    "https://api.github.com/repos/Dijkie85/agyr/releases/latest";
pub const DEFAULT_CHECK_TIMEOUT: Duration = Duration::from_secs(6);
pub const DEFAULT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);
pub const UPDATE_CHECK_INTERVAL_SECS: i64 = 24 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    Disabled,
    AlreadyInProgress,
    UnsupportedPlatform,
    NoReleaseAsset,
    OfflineOrTimeout(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    UpToDate,
    Updated {
        previous_version: String,
        new_version: String,
        installed_path: PathBuf,
    },
    Skipped(SkipReason),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAssetInfo {
    pub tag_name: String,
    pub asset_name: String,
    pub asset_url: String,
    pub checksums_url: String,
}

#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub release_api_url: String,
    pub target_triple: Option<String>,
    pub current_version: String,
    pub target_bin: PathBuf,
    pub lock_path: Option<PathBuf>,
    pub cache_path: Option<PathBuf>,
    pub check_timeout: Duration,
    pub download_timeout: Duration,
}

impl UpdateOptions {
    pub fn from_app(paths: &AppPaths, _config: &AppConfig) -> Self {
        let release_api_url = env::var("AGYR_RELEASE_API_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_RELEASE_API_URL.to_string());
        Self {
            release_api_url,
            target_triple: release_target_triple().map(ToString::to_string),
            current_version: CURRENT_VERSION.to_string(),
            target_bin: resolve_target_bin(paths),
            lock_path: Some(paths.cache_dir.join("update.lock")),
            cache_path: Some(paths.update_check_cache_path()),
            check_timeout: DEFAULT_CHECK_TIMEOUT,
            download_timeout: DEFAULT_DOWNLOAD_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UpdateCheckCache {
    checked_at: DateTime<Utc>,
    latest_tag: String,
}

/// Return the release target triple for the current platform, if prebuilt binaries are published.
pub fn release_target_triple() -> Option<&'static str> {
    match (env::consts::OS, env::consts::ARCH) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        _ => None,
    }
}

/// Returns true if an environment variable explicitly disables update checks / auto-updates.
pub fn env_disables_update() -> bool {
    for key in ["AGYR_NO_UPDATE", "AGYR_SKIP_UPDATE"] {
        if let Ok(val) = env::var(key) {
            let norm = val.trim().to_ascii_lowercase();
            if matches!(norm.as_str(), "1" | "true" | "yes" | "on") {
                return true;
            }
        }
    }
    false
}

/// Parse a stable semantic version (`v0.1.0` or `0.1.0`). Returns `None` for invalid or
/// pre-release strings so auto-updates only install stable releases.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if stripped.contains('-') || stripped.contains('+') {
        return None;
    }
    let mut parts = stripped.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Return true strictly when `candidate` is a newer stable release than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let Some(cur) = parse_semver(current) else {
        return false;
    };
    let Some(cand) = parse_semver(candidate) else {
        return false;
    };
    cand > cur
}

/// Resolve the installed binary path to replace upon update.
pub fn resolve_target_bin(paths: &AppPaths) -> PathBuf {
    if let Ok(raw) = env::var("AGYR_UPDATE_TARGET_BIN") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return expand_tilde(trimmed, &paths.home);
        }
    }
    if let Ok(exe) = env::current_exe()
        && exe
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "agyr")
        && !is_cargo_target_binary(&exe)
    {
        return exe;
    }
    paths.home.join(".local").join("bin").join("agyr")
}

fn is_cargo_target_binary(exe: &Path) -> bool {
    if let Some(parent) = exe.parent()
        && let Some(profile) = parent.file_name().and_then(|n| n.to_str())
        && matches!(profile, "debug" | "release")
        && let Some(grandparent) = parent.parent()
        && grandparent.file_name().and_then(|n| n.to_str()) == Some("target")
    {
        return true;
    }
    false
}

/// Parse GitHub's `/releases/latest` JSON payload for the matching platform tarball and `checksums.txt`.
pub fn parse_release_metadata(
    json_text: &str,
    target_triple: &str,
) -> Result<ReleaseAssetInfo, String> {
    let val: serde_json::Value = serde_json::from_str(json_text)
        .map_err(|e| format!("invalid release metadata JSON: {}", e))?;
    let tag_name = val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "release metadata missing tag_name".to_string())?
        .to_string();

    let expected_asset = format!("agyr-{}-{}.tar.gz", tag_name, target_triple);
    let assets = val
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "release metadata missing assets array".to_string())?;

    let mut asset_url: Option<String> = None;
    let mut checksums_url: Option<String> = None;

    for asset in assets {
        let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let url = asset
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if name == expected_asset && !url.is_empty() {
            asset_url = Some(url.to_string());
        } else if name == "checksums.txt" && !url.is_empty() {
            checksums_url = Some(url.to_string());
        }
    }

    let asset_url = asset_url
        .ok_or_else(|| format!("release {} has no asset named {}", tag_name, expected_asset))?;
    let checksums_url =
        checksums_url.ok_or_else(|| format!("release {} has no checksums.txt asset", tag_name))?;

    Ok(ReleaseAssetInfo {
        tag_name,
        asset_name: expected_asset,
        asset_url,
        checksums_url,
    })
}

/// Extract the expected lowercase SHA-256 hex digest for `asset_name` from `checksums.txt`.
pub fn parse_checksum_for_asset(checksums_text: &str, asset_name: &str) -> Option<String> {
    for line in checksums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let raw_name = parts.next()?;
        let normalized_name = raw_name.trim_start_matches('*').trim_start_matches("./");
        if normalized_name == asset_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Compute lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

/// Verify that `bytes` matches `expected_hex` (case-insensitive 64-char SHA-256 hex digest).
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> bool {
    let expected = expected_hex.trim().to_ascii_lowercase();
    expected.len() == 64 && sha256_hex(bytes) == expected
}

enum LockResult {
    Acquired(UpdateLock),
    Busy,
    Error(String),
}

struct UpdateLock {
    _file: File,
}

impl UpdateLock {
    fn try_acquire(path: &Path) -> LockResult {
        if let Some(parent) = path.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            return LockResult::Error(format!("failed to create lock directory: {}", e));
        }
        let file = match OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
        {
            Ok(f) => f,
            Err(e) => return LockResult::Error(format!("failed to open update lock: {}", e)),
        };
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.kind() == std::io::ErrorKind::WouldBlock
            {
                return LockResult::Busy;
            }
            return LockResult::Error(format!("failed to lock update file: {}", err));
        }
        LockResult::Acquired(Self { _file: file })
    }
}

fn check_target_bin_writable(target_bin: &Path) -> Result<(), String> {
    let parent = target_bin
        .parent()
        .ok_or_else(|| "invalid installation path".to_string())?;
    fs::create_dir_all(parent).map_err(|e| {
        format!(
            "destination directory {} is not writable: {}",
            parent.display(),
            e
        )
    })?;
    let probe = parent.join(format!(".agyr-write-probe-{}.tmp", std::process::id()));
    match OpenOptions::new().create_new(true).write(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(format!(
            "destination directory {} is not writable: {}",
            parent.display(),
            e
        )),
    }
}

fn verify_binary_executable(bin_path: &Path) -> Result<(), String> {
    let mut cmd = Command::new(bin_path);
    cmd.arg("--version");
    let out = run_command_with_timeout(&mut cmd, Duration::from_secs(5)).map_err(|e| match e {
        CmdError::Timeout => "downloaded binary timed out during self-check".to_string(),
        CmdError::Spawn(msg) => format!(
            "downloaded binary failed to start on this system ({}); keeping current binary",
            msg
        ),
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!(
                "downloaded binary exited with {} during self-check (possible glibc/platform mismatch); keeping current binary",
                out.status
            )
        } else {
            format!(
                "downloaded binary failed self-check ({}); keeping current binary",
                stderr
            )
        });
    }
    Ok(())
}

#[derive(Debug)]
enum CmdError {
    Spawn(String),
    Timeout,
}

fn terminate_process_group_pid(pid: libc::pid_t) {
    if pid > 0 {
        unsafe {
            let _ = libc::kill(-pid, libc::SIGKILL);
        }
    }
}

fn terminate_process_group(child: &mut std::process::Child) {
    terminate_process_group_pid(child.id() as libc::pid_t);
    let _ = child.kill();
    let _ = child.wait();
}

fn run_command_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<Output, CmdError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| CmdError::Spawn(format!("failed to spawn process: {}", e)))?;
    let pgid = child.id() as libc::pid_t;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();

    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout_pipe.take() {
            let _ = s.read_to_end(&mut buf);
        }
        let _ = stdout_tx.send(buf);
    });
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr_pipe.take() {
            let _ = s.read_to_end(&mut buf);
        }
        let _ = stderr_tx.send(buf);
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    terminate_process_group(&mut child);
                    return Err(CmdError::Timeout);
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                terminate_process_group(&mut child);
                return Err(CmdError::Spawn(e.to_string()));
            }
        }
    };

    let stdout = match stdout_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(buf) => buf,
        Err(_) => {
            terminate_process_group_pid(pgid);
            return Err(CmdError::Timeout);
        }
    };
    let stderr = match stderr_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(buf) => buf,
        Err(_) => {
            terminate_process_group_pid(pgid);
            return Err(CmdError::Timeout);
        }
    };
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Fetch a URL over HTTPS via `curl` with a strict timeout.
pub fn fetch_url_bytes(url: &str, timeout: Duration, accept_json: bool) -> Result<Vec<u8>, String> {
    if !url.starts_with("https://") {
        return Err(format!("refusing non-HTTPS download URL: {}", url));
    }
    let max_time = timeout.as_secs().max(1).to_string();
    let user_agent = format!("agyr/{}", CURRENT_VERSION);
    let mut cmd = Command::new("curl");
    cmd.args([
        "-fsSL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--connect-timeout",
        "5",
        "--max-time",
        &max_time,
        "-H",
        &format!("User-Agent: {}", user_agent),
    ]);
    if accept_json {
        cmd.args(["-H", "Accept: application/vnd.github+json"]);
    }
    cmd.arg(url);

    let out = run_command_with_timeout(&mut cmd, timeout + Duration::from_secs(2)).map_err(
        |e| match e {
            CmdError::Timeout => "request timed out".to_string(),
            CmdError::Spawn(msg) => msg,
        },
    )?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("curl exited with status {}", out.status)
        } else {
            err
        });
    }
    Ok(out.stdout)
}

/// Atomically install `source_bin` to `target_bin` with mode `0755` (avoids ETXTBSY).
pub fn atomic_install_binary(source_bin: &Path, target_bin: &Path) -> Result<(), String> {
    let parent = target_bin
        .parent()
        .ok_or_else(|| "invalid installation path".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create destination directory: {}", e))?;

    let file_name = target_bin
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("agyr");
    let tmp_path = parent.join(format!(".{}.update.{}.tmp", file_name, std::process::id()));

    let install_result = (|| -> Result<(), String> {
        fs::copy(source_bin, &tmp_path).map_err(|e| format!("failed to copy new binary: {}", e))?;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(&tmp_path, perms)
            .map_err(|e| format!("failed to set executable permissions: {}", e))?;
        fs::rename(&tmp_path, target_bin)
            .map_err(|e| format!("failed to replace binary: {}", e))?;
        Ok(())
    })();

    if install_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    install_result
}

/// Extract the `agyr` binary from a verified `.tar.gz` archive into a staging directory
/// and install it atomically to `target_bin`.
pub fn extract_and_install_tarball(tarball_bytes: &[u8], target_bin: &Path) -> Result<(), String> {
    let parent = target_bin
        .parent()
        .ok_or_else(|| "invalid installation path".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create destination directory: {}", e))?;

    let staging_dir = parent.join(format!(".agyr-update-stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging_dir);
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("failed to create staging directory: {}", e))?;

    let result = (|| -> Result<(), String> {
        let archive_path = staging_dir.join("release.tar.gz");
        fs::write(&archive_path, tarball_bytes)
            .map_err(|e| format!("failed to write downloaded archive: {}", e))?;

        let mut tar_cmd = Command::new("tar");
        tar_cmd
            .arg("-xzf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&staging_dir)
            .arg("agyr");

        let out =
            run_command_with_timeout(&mut tar_cmd, Duration::from_secs(20)).map_err(
                |e| match e {
                    CmdError::Timeout => "archive extraction timed out".to_string(),
                    CmdError::Spawn(msg) => msg,
                },
            )?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if err.is_empty() {
                "failed to extract agyr from release archive".to_string()
            } else {
                format!("failed to extract release archive: {}", err)
            });
        }

        let extracted = staging_dir.join("agyr");
        let meta = fs::symlink_metadata(&extracted)
            .map_err(|_| "extracted archive did not contain an agyr binary".to_string())?;
        if !meta.file_type().is_file() {
            return Err("extracted agyr entry is not a regular file".to_string());
        }
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(&extracted, perms)
            .map_err(|e| format!("failed to set executable permissions: {}", e))?;

        verify_binary_executable(&extracted)?;

        atomic_install_binary(&extracted, target_bin)
    })();

    let _ = fs::remove_dir_all(&staging_dir);
    result
}

fn write_update_check_cache(cache_path: &Path, latest_tag: &str) {
    let payload = UpdateCheckCache {
        checked_at: Utc::now(),
        latest_tag: latest_tag.to_string(),
    };
    let _ = atomic_write_json(cache_path, &payload);
}

/// Read the cached update-available tag without hitting the network.
/// Returns `Some(latest_tag)` if a newer release is known and cached.
pub fn cached_available_update(paths: &AppPaths, current_version: &str) -> Option<String> {
    let content = fs::read_to_string(paths.update_check_cache_path()).ok()?;
    let cached: UpdateCheckCache = serde_json::from_str(&content).ok()?;
    if is_newer_version(current_version, &cached.latest_tag) {
        Some(cached.latest_tag)
    } else {
        None
    }
}

/// If the cached update check is missing or older than 24 hours, spawn a detached background
/// thread to refresh `~/.cache/agyr/update_check.json` without delaying startup.
pub fn spawn_background_update_check_if_stale(paths: &AppPaths, config: &AppConfig) {
    if !config.check_updates || env_disables_update() {
        return;
    }
    let cache_path = paths.update_check_cache_path();
    let is_fresh = fs::read_to_string(&cache_path)
        .ok()
        .and_then(|s| serde_json::from_str::<UpdateCheckCache>(&s).ok())
        .is_some_and(|c| {
            let age = (Utc::now() - c.checked_at).num_seconds();
            (0..UPDATE_CHECK_INTERVAL_SECS).contains(&age)
        });
    if is_fresh {
        return;
    }

    let opts = UpdateOptions::from_app(paths, config);
    thread::spawn(move || {
        let Some(ref target) = opts.target_triple else {
            return;
        };
        if let Ok(bytes) = fetch_url_bytes(&opts.release_api_url, opts.check_timeout, true)
            && let Ok(text) = String::from_utf8(bytes)
            && let Ok(info) = parse_release_metadata(&text, target)
        {
            write_update_check_cache(&cache_path, &info.tag_name);
        }
    });
}

/// Check GitHub Releases for a newer version, download & verify SHA-256, and install atomically.
pub fn check_and_update<F, C>(
    opts: &UpdateOptions,
    mut fetcher: F,
    mut on_updating: C,
) -> UpdateOutcome
where
    F: FnMut(&str, Duration, bool) -> Result<Vec<u8>, String>,
    C: FnMut(&str),
{
    let _lock = if let Some(lock_path) = &opts.lock_path {
        match UpdateLock::try_acquire(lock_path) {
            LockResult::Acquired(l) => Some(l),
            LockResult::Busy => return UpdateOutcome::Skipped(SkipReason::AlreadyInProgress),
            LockResult::Error(e) => return UpdateOutcome::Failed(e),
        }
    } else {
        None
    };

    let Some(ref target) = opts.target_triple else {
        return UpdateOutcome::Skipped(SkipReason::UnsupportedPlatform);
    };

    let meta_bytes = match fetcher(&opts.release_api_url, opts.check_timeout, true) {
        Ok(b) => b,
        Err(msg) => return UpdateOutcome::Skipped(SkipReason::OfflineOrTimeout(msg)),
    };
    let meta_text = String::from_utf8_lossy(&meta_bytes);
    let release = match parse_release_metadata(&meta_text, target) {
        Ok(r) => r,
        Err(_) => return UpdateOutcome::Skipped(SkipReason::NoReleaseAsset),
    };

    if let Some(ref cache_path) = opts.cache_path {
        write_update_check_cache(cache_path, &release.tag_name);
    }

    if !is_newer_version(&opts.current_version, &release.tag_name) {
        return UpdateOutcome::UpToDate;
    }

    if let Err(e) = check_target_bin_writable(&opts.target_bin) {
        return UpdateOutcome::Failed(e);
    }

    on_updating(&release.tag_name);

    let checksums_bytes = match fetcher(&release.checksums_url, opts.download_timeout, false) {
        Ok(b) => b,
        Err(e) => return UpdateOutcome::Failed(format!("failed to download checksums: {}", e)),
    };
    let checksums_text = String::from_utf8_lossy(&checksums_bytes);
    let Some(expected_hash) = parse_checksum_for_asset(&checksums_text, &release.asset_name) else {
        return UpdateOutcome::Failed(format!(
            "checksums.txt did not contain a valid SHA-256 entry for {}",
            release.asset_name
        ));
    };

    let tarball_bytes = match fetcher(&release.asset_url, opts.download_timeout, false) {
        Ok(b) => b,
        Err(e) => return UpdateOutcome::Failed(format!("failed to download release: {}", e)),
    };

    if !verify_sha256(&tarball_bytes, &expected_hash) {
        return UpdateOutcome::Failed(
            "SHA-256 checksum verification failed; aborting update".to_string(),
        );
    }

    if let Err(e) = extract_and_install_tarball(&tarball_bytes, &opts.target_bin) {
        return UpdateOutcome::Failed(e);
    }

    UpdateOutcome::Updated {
        previous_version: opts.current_version.clone(),
        new_version: release.tag_name,
        installed_path: opts.target_bin.clone(),
    }
}

/// Convenience wrapper using HTTPS `curl` fetcher.
pub fn check_and_update_default<C: FnMut(&str)>(
    opts: &UpdateOptions,
    on_updating: C,
) -> UpdateOutcome {
    check_and_update(opts, fetch_url_bytes, on_updating)
}
