//! Tests for the GitHub Releases self-updater (semver, metadata, SHA-256, extraction, locks, config).

use agyr::cli::{Cli, Commands};
use agyr::config::{AppPaths, ModelOption, load_app_config};
use agyr::updater::{
    SkipReason, UpdateOptions, UpdateOutcome, atomic_install_binary, cached_available_update,
    check_and_update, is_newer_version, parse_checksum_for_asset, parse_release_metadata,
    parse_semver, sha256_hex, verify_sha256,
};
use clap::Parser;
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use tempfile::tempdir;

fn build_tarball_with_agyr(tmp: &Path, binary_contents: &[u8]) -> Vec<u8> {
    let src_dir = tmp.join("tar-src");
    fs::create_dir_all(&src_dir).unwrap();
    let bin_path = src_dir.join("agyr");
    fs::write(&bin_path, binary_contents).unwrap();
    fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).unwrap();

    let archive_path = tmp.join("agyr.tar.gz");
    let status = Command::new("tar")
        .args(["-czf"])
        .arg(&archive_path)
        .arg("-C")
        .arg(&src_dir)
        .arg("agyr")
        .status()
        .unwrap();
    assert!(status.success(), "tar -czf failed");
    fs::read(&archive_path).unwrap()
}

fn sample_release_json(tag: &str, target: &str) -> String {
    let asset = format!("agyr-{}-{}.tar.gz", tag, target);
    json!({
        "tag_name": tag,
        "assets": [
            {
                "name": asset,
                "browser_download_url": format!("https://example.invalid/releases/{}/{}", tag, asset)
            },
            {
                "name": "checksums.txt",
                "browser_download_url": format!("https://example.invalid/releases/{}/checksums.txt", tag)
            }
        ]
    })
    .to_string()
}

#[test]
fn test_semver_parsing_and_upgrade_comparison() {
    assert_eq!(parse_semver("0.1.0"), Some((0, 1, 0)));
    assert_eq!(parse_semver("v1.2.3"), Some((1, 2, 3)));
    assert_eq!(parse_semver("V2.0.10"), Some((2, 0, 10)));
    assert_eq!(parse_semver("0.2.0-rc.1"), None);
    assert_eq!(parse_semver("invalid"), None);

    assert!(is_newer_version("0.1.0", "v0.2.0"));
    assert!(is_newer_version("0.1.0", "0.1.1"));
    assert!(is_newer_version("0.9.9", "1.0.0"));
    assert!(!is_newer_version("0.2.0", "v0.2.0"));
    assert!(!is_newer_version("0.2.0", "v0.1.9"));
    assert!(!is_newer_version("0.1.0", "v0.2.0-beta.1"));
}

#[test]
fn test_parse_release_metadata_and_checksums() {
    let target = "x86_64-unknown-linux-gnu";
    let meta = parse_release_metadata(&sample_release_json("v0.2.0", target), target).unwrap();
    assert_eq!(meta.tag_name, "v0.2.0");
    assert_eq!(
        meta.asset_name,
        "agyr-v0.2.0-x86_64-unknown-linux-gnu.tar.gz"
    );
    assert!(meta.asset_url.ends_with(&meta.asset_name));
    assert!(meta.checksums_url.ends_with("checksums.txt"));

    let digest = sha256_hex(b"hello world");
    let checksums = format!(
        "# sha256 checksums\n0000000000000000000000000000000000000000000000000000000000000000  other.tar.gz\n{}  ./{}\n",
        digest.to_uppercase(),
        meta.asset_name
    );
    let parsed = parse_checksum_for_asset(&checksums, &meta.asset_name).unwrap();
    assert_eq!(parsed, digest);
    assert!(verify_sha256(b"hello world", &parsed));
    assert!(!verify_sha256(b"tampered", &parsed));
}

#[test]
fn test_updater_downloads_verifies_sha256_and_installs_atomically() {
    let tmp = tempdir().unwrap();
    let target_bin = tmp.path().join("bin").join("agyr");
    let cache_path = tmp.path().join("cache").join("update_check.json");
    let target = "x86_64-unknown-linux-gnu";

    let binary_payload = b"#!/bin/sh\necho agyr-v0.2.0\n";
    let tarball = build_tarball_with_agyr(tmp.path(), binary_payload);
    let asset_name = format!("agyr-v0.2.0-{}.tar.gz", target);
    let checksums_text = format!("{}  {}\n", sha256_hex(&tarball), asset_name);
    let release_json = sample_release_json("v0.2.0", target);

    let opts = UpdateOptions {
        release_api_url: "https://example.invalid/api/latest".to_string(),
        target_triple: Some(target.to_string()),
        current_version: "0.1.0".to_string(),
        target_bin: target_bin.clone(),
        lock_path: Some(tmp.path().join("update.lock")),
        cache_path: Some(cache_path.clone()),
        check_timeout: Duration::from_secs(5),
        download_timeout: Duration::from_secs(10),
    };

    let mut notified_tag = String::new();
    let outcome = check_and_update(
        &opts,
        |url, _timeout, _json| {
            if url.ends_with("/api/latest") {
                Ok(release_json.as_bytes().to_vec())
            } else if url.ends_with("checksums.txt") {
                Ok(checksums_text.as_bytes().to_vec())
            } else if url.ends_with(&asset_name) {
                Ok(tarball.clone())
            } else {
                Err(format!("unexpected URL: {}", url))
            }
        },
        |tag| notified_tag = tag.to_string(),
    );

    assert_eq!(notified_tag, "v0.2.0");
    assert_eq!(
        outcome,
        UpdateOutcome::Updated {
            previous_version: "0.1.0".to_string(),
            new_version: "v0.2.0".to_string(),
            installed_path: target_bin.clone(),
        }
    );
    assert_eq!(fs::read(&target_bin).unwrap(), binary_payload);
    let mode = fs::metadata(&target_bin).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    assert!(cache_path.is_file());
}

#[test]
fn test_updater_rejects_checksum_mismatch_and_never_touches_existing_binary() {
    let tmp = tempdir().unwrap();
    let target_bin = tmp.path().join("bin").join("agyr");
    fs::create_dir_all(target_bin.parent().unwrap()).unwrap();
    fs::write(&target_bin, b"original-binary").unwrap();

    let target = "x86_64-unknown-linux-gnu";
    let tarball = build_tarball_with_agyr(tmp.path(), b"evil-binary");
    let asset_name = format!("agyr-v0.2.0-{}.tar.gz", target);
    let bad_checksums = format!(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  {}\n",
        asset_name
    );
    let release_json = sample_release_json("v0.2.0", target);

    let opts = UpdateOptions {
        release_api_url: "https://example.invalid/api/latest".to_string(),
        target_triple: Some(target.to_string()),
        current_version: "0.1.0".to_string(),
        target_bin: target_bin.clone(),
        lock_path: Some(tmp.path().join("update.lock")),
        cache_path: None,
        check_timeout: Duration::from_secs(5),
        download_timeout: Duration::from_secs(10),
    };

    let outcome = check_and_update(
        &opts,
        |url, _, _| {
            if url.ends_with("/api/latest") {
                Ok(release_json.as_bytes().to_vec())
            } else if url.ends_with("checksums.txt") {
                Ok(bad_checksums.as_bytes().to_vec())
            } else {
                Ok(tarball.clone())
            }
        },
        |_| {},
    );

    assert!(matches!(outcome, UpdateOutcome::Failed(msg) if msg.contains("SHA-256")));
    assert_eq!(fs::read(&target_bin).unwrap(), b"original-binary");
}

#[test]
fn test_updater_rejects_unrunnable_binary_and_preserves_existing() {
    let tmp = tempdir().unwrap();
    let target_bin = tmp.path().join("bin").join("agyr");
    fs::create_dir_all(target_bin.parent().unwrap()).unwrap();
    fs::write(&target_bin, b"working-binary").unwrap();

    let target = "x86_64-unknown-linux-gnu";
    // Valid tarball + valid SHA-256, but binary fails `--version` self-check (simulates glibc/musl mismatch)
    let broken_bin = b"#!/bin/sh\necho 'GLIBC_2.39 not found' >&2\nexit 127\n";
    let tarball = build_tarball_with_agyr(tmp.path(), broken_bin);
    let asset_name = format!("agyr-v0.2.0-{}.tar.gz", target);
    let checksums_text = format!("{}  {}\n", sha256_hex(&tarball), asset_name);
    let release_json = sample_release_json("v0.2.0", target);

    let opts = UpdateOptions {
        release_api_url: "https://example.invalid/api/latest".to_string(),
        target_triple: Some(target.to_string()),
        current_version: "0.1.0".to_string(),
        target_bin: target_bin.clone(),
        lock_path: Some(tmp.path().join("update.lock")),
        cache_path: None,
        check_timeout: Duration::from_secs(5),
        download_timeout: Duration::from_secs(10),
    };

    let outcome = check_and_update(
        &opts,
        |url, _, _| {
            if url.ends_with("/api/latest") {
                Ok(release_json.as_bytes().to_vec())
            } else if url.ends_with("checksums.txt") {
                Ok(checksums_text.as_bytes().to_vec())
            } else {
                Ok(tarball.clone())
            }
        },
        |_| {},
    );

    assert!(
        matches!(outcome, UpdateOutcome::Failed(msg) if msg.contains("keeping current binary"))
    );
    assert_eq!(fs::read(&target_bin).unwrap(), b"working-binary");
}

#[test]
fn test_updater_reports_up_to_date_and_prevents_downgrade() {
    let tmp = tempdir().unwrap();
    let target = "aarch64-apple-darwin";
    let release_json = sample_release_json("v0.1.0", target);

    let opts = UpdateOptions {
        release_api_url: "https://example.invalid/api/latest".to_string(),
        target_triple: Some(target.to_string()),
        current_version: "0.2.0".to_string(),
        target_bin: tmp.path().join("agyr"),
        lock_path: None,
        cache_path: None,
        check_timeout: Duration::from_secs(5),
        download_timeout: Duration::from_secs(10),
    };

    let mut called = false;
    let outcome = check_and_update(
        &opts,
        |_, _, _| Ok(release_json.as_bytes().to_vec()),
        |_| called = true,
    );
    assert_eq!(outcome, UpdateOutcome::UpToDate);
    assert!(!called);
}

#[test]
fn test_updater_skips_offline_and_unsupported_platform() {
    let tmp = tempdir().unwrap();
    let opts_offline = UpdateOptions {
        release_api_url: "https://example.invalid/api/latest".to_string(),
        target_triple: Some("x86_64-unknown-linux-gnu".to_string()),
        current_version: "0.1.0".to_string(),
        target_bin: tmp.path().join("agyr"),
        lock_path: None,
        cache_path: None,
        check_timeout: Duration::from_secs(2),
        download_timeout: Duration::from_secs(2),
    };
    let out = check_and_update(
        &opts_offline,
        |_, _, _| Err("network unreachable".to_string()),
        |_| {},
    );
    assert!(matches!(
        out,
        UpdateOutcome::Skipped(SkipReason::OfflineOrTimeout(_))
    ));

    let opts_unsup = UpdateOptions {
        target_triple: None,
        ..opts_offline
    };
    let out2 = check_and_update(&opts_unsup, |_, _, _| Ok(Vec::new()), |_| {});
    assert_eq!(
        out2,
        UpdateOutcome::Skipped(SkipReason::UnsupportedPlatform)
    );
}

#[test]
fn test_atomic_install_and_cached_update_notice() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("built-bin");
    let dst = tmp.path().join("bin").join("agyr");
    fs::write(&src, b"new-bin").unwrap();
    atomic_install_binary(&src, &dst).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), b"new-bin");

    let paths = AppPaths {
        home: tmp.path().to_path_buf(),
        antigravity_cli_dir: tmp.path().join("cli"),
        antigravity_config_dir: tmp.path().join("cfg"),
        cache_dir: tmp.path().join("cache"),
        repos_dir: tmp.path().join("repos"),
        user_config_dir: Some(tmp.path().join("user_cfg")),
    };
    fs::create_dir_all(&paths.cache_dir).unwrap();
    fs::write(
        paths.update_check_cache_path(),
        json!({
            "checked_at": "2026-12-12T00:00:00Z",
            "latest_tag": "v0.3.0"
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        cached_available_update(&paths, "0.1.0"),
        Some("v0.3.0".to_string())
    );
    assert_eq!(cached_available_update(&paths, "0.3.0"), None);
}

#[test]
fn test_config_and_cli_parse_update_and_models_options() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths {
        home: tmp.path().to_path_buf(),
        antigravity_cli_dir: tmp.path().join("cli"),
        antigravity_config_dir: tmp.path().join("cfg"),
        cache_dir: tmp.path().join("cache"),
        repos_dir: tmp.path().join("repos"),
        user_config_dir: Some(tmp.path().join("user_cfg")),
    };
    let defaults = load_app_config(&paths);
    assert!(!defaults.auto_update);
    assert!(defaults.check_updates);
    assert!(defaults.models.is_none());

    let cfg_path = paths.config_file_path();
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        &cfg_path,
        r#"
auto_update = true
check_updates = false
models = [
    "pro",
    { label = "Fast Flash", value = "flash" }
]
"#,
    )
    .unwrap();

    let cfg = load_app_config(&paths);
    assert!(cfg.auto_update);
    assert!(!cfg.check_updates);
    assert_eq!(
        cfg.models,
        Some(vec![
            ModelOption {
                label: "pro".to_string(),
                value: "pro".to_string(),
            },
            ModelOption {
                label: "Fast Flash".to_string(),
                value: "flash".to_string(),
            },
        ])
    );

    let cli_no_update = Cli::try_parse_from(["agyr", "--no-update"]).unwrap();
    assert!(cli_no_update.no_update);
    assert!(cli_no_update.command.is_none());

    let cli_update = Cli::try_parse_from(["agyr", "update"]).unwrap();
    assert!(matches!(cli_update.command, Some(Commands::Update)));
}
