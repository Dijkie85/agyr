//! Reader for ~/.gemini/config/projects/*.json and local repositories.

use crate::config::DEFAULT_CLI_PROJECT_ID;
use crate::models::ProjectInfo;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Convert a file:// URI into a local PathBuf.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    if uri.is_empty() {
        return None;
    }
    if let Some(rest) = uri.strip_prefix("file://") {
        // Strip authority component (e.g., localhost) before path
        let path_part = if rest.starts_with('/') {
            rest
        } else if let Some(idx) = rest.find('/') {
            &rest[idx..]
        } else {
            ""
        };
        let without_query = path_part.split(['?', '#']).next().unwrap_or(path_part);
        return Some(PathBuf::from(percent_decode(without_query)));
    }
    Some(PathBuf::from(uri))
}

fn extract_primary_folder(data: &serde_json::Map<String, Value>) -> Option<PathBuf> {
    let resources = data
        .get("projectResources")
        .and_then(|v| v.get("resources"))
        .and_then(|v| v.as_array())?;

    for res in resources {
        let Some(obj) = res.as_object() else {
            continue;
        };
        let uri = obj
            .get("gitFolder")
            .and_then(|v| v.as_object())
            .and_then(|gf| gf.get("folderUri"))
            .and_then(|v| v.as_str())
            .or_else(|| obj.get("folderUri").and_then(|v| v.as_str()))
            .unwrap_or("");
        if let Some(path) = file_uri_to_path(uri) {
            return Some(path);
        }
    }
    None
}

/// Parse a single Antigravity project JSON file.
pub fn parse_project_file(json_file: &Path) -> Option<ProjectInfo> {
    let content = fs::read_to_string(json_file).ok()?;
    let raw: Value = serde_json::from_str(&content).ok()?;
    let obj = raw.as_object()?;

    let stem = json_file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(stem)
        .trim()
        .to_string();
    if id.is_empty() {
        return None;
    }

    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&id)
        .trim()
        .to_string();

    let folder_path = extract_primary_folder(obj);
    Some(ProjectInfo {
        is_registered: id != DEFAULT_CLI_PROJECT_ID,
        id,
        name,
        folder_path,
    })
}

/// Load all registered Antigravity projects keyed by project ID.
pub fn load_projects(projects_dir: &Path) -> HashMap<String, ProjectInfo> {
    let mut result = HashMap::new();
    let Ok(entries) = fs::read_dir(projects_dir) else {
        return result;
    };

    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();

    for json_file in files {
        if let Some(info) = parse_project_file(&json_file) {
            result.insert(info.id.clone(), info);
        }
    }
    result
}

/// List top-level directories under ~/repos not already registered as projects.
pub fn list_local_repos(repos_dir: &Path, exclude_paths: &HashSet<PathBuf>) -> Vec<PathBuf> {
    if !repos_dir.is_dir() {
        return Vec::new();
    }
    let excluded: HashSet<PathBuf> = exclude_paths
        .iter()
        .filter(|p| p.exists())
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();

    let Ok(entries) = fs::read_dir(repos_dir) else {
        return Vec::new();
    };

    let mut folders: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_lossy = name.to_string_lossy();
        if name_lossy.starts_with('.') || !path.is_dir() {
            continue;
        }
        let resolved = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if excluded.contains(&resolved) {
            continue;
        }
        folders.push(path);
    }

    folders.sort_by(|a, b| {
        let an = a
            .file_name()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let bn = b
            .file_name()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        an.cmp(&bn)
    });
    folders
}
