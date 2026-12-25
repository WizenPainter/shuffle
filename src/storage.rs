//! Shuffle's own files in ~/Library/Application Support/Shuffle: last folder, path
//! and string lists, sidebar groups, saved searches.

use crate::*;

// ----- persisted state -------------------------------------------------------

pub(crate) fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub(crate) fn config_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join("Library/Application Support/Shuffle"))
}

pub(crate) fn config_file(name: &str) -> Option<PathBuf> {
    Some(config_dir()?.join(name))
}

/// The directory to open on launch: the last-visited one if still valid,
/// otherwise the home directory.
pub(crate) fn load_last_dir() -> PathBuf {
    if let Some(path) = config_file("last_dir.txt") {
        if let Ok(saved) = fs::read_to_string(&path) {
            let dir = PathBuf::from(saved.trim());
            if dir.is_dir() {
                return dir;
            }
        }
    }
    home_dir()
}

pub(crate) fn save_last_dir(dir: &Path) {
    if let Some(path) = config_file("last_dir.txt") {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&path, dir.to_string_lossy().as_bytes());
    }
}

/// Read a newline-separated list of paths, keeping only ones that still exist.
pub(crate) fn read_path_list(name: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(file) = config_file(name) {
        if let Ok(contents) = fs::read_to_string(&file) {
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let path = PathBuf::from(line);
                // Keep files too (bookmarks can be files); drop only stale paths.
                if path.exists() {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

/// Read a newline-separated list of arbitrary strings (e.g. server URLs).
pub(crate) fn read_string_list(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(file) = config_file(name) {
        if let Ok(contents) = fs::read_to_string(&file) {
            for line in contents.lines() {
                let line = line.trim();
                if !line.is_empty() {
                    out.push(line.to_string());
                }
            }
        }
    }
    out
}

pub(crate) fn write_string_list(name: &str, items: &[String]) {
    if let Some(file) = config_file(name) {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&file, items.join("\n"));
    }
}

/// The addresses typed in Connect to Server, most recent first. Passwords are
/// never kept; ones saved by earlier versions are removed from the file here.
pub(crate) fn load_server_history(file: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(file) else { return Vec::new() };
    let saved: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let mut kept: Vec<String> = Vec::new();
    for url in saved.iter().filter_map(|l| without_password(l)) {
        if !kept.contains(&url) {
            kept.push(url);
        }
    }
    if kept != saved {
        save_server_history(file, &kept);
    } else {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(file, fs::Permissions::from_mode(0o600));
    }
    kept
}

/// Save the addresses in a file only this user can read.
pub(crate) fn save_server_history(file: &Path, urls: &[String]) {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if let Some(parent) = file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let opened = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(file);
    if let Ok(mut f) = opened {
        let _ = f.set_permissions(fs::Permissions::from_mode(0o600)); // one that existed keeps its mode
        let _ = f.write_all(urls.join("\n").as_bytes());
    }
}

/// Read a single-line config value (trimmed), or `None` if absent/empty.
pub(crate) fn config_string(name: &str) -> Option<String> {
    let file = config_file(name)?;
    let s = fs::read_to_string(&file).ok()?;
    let s = s.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Write a single-line config value.
pub(crate) fn write_config_string(name: &str, value: &str) {
    if let Some(file) = config_file(name) {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&file, value.as_bytes());
    }
}

/// Load sidebar groups from `groups.txt`. A `[name]` line starts a group; the
/// lines after it are member paths, until the next `[name]`.
pub(crate) fn load_groups() -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    if let Some(file) = config_file("groups.txt") {
        if let Ok(contents) = fs::read_to_string(&file) {
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                    groups.push(Group { name: name.to_string(), paths: Vec::new() });
                } else if let Some(g) = groups.last_mut() {
                    g.paths.push(PathBuf::from(line));
                }
            }
        }
    }
    groups
}

/// Persist sidebar groups to `groups.txt`.
pub(crate) fn save_groups(groups: &[Group]) {
    if let Some(file) = config_file("groups.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut body = String::new();
        for g in groups {
            body.push('[');
            body.push_str(&g.name);
            body.push_str("]\n");
            for p in &g.paths {
                body.push_str(&p.to_string_lossy());
                body.push('\n');
            }
        }
        let _ = fs::write(&file, body);
    }
}

pub(crate) fn load_saved_searches() -> Vec<SavedSearch> {
    config_file("saved_searches.txt")
        .and_then(|f| fs::read_to_string(f).ok())
        .map(|s| parse_saved_searches(&s))
        .unwrap_or_default()
}

pub(crate) fn save_saved_searches(searches: &[SavedSearch]) {
    if let Some(file) = config_file("saved_searches.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&file, format_saved_searches(searches));
    }
}

/// A saved search ("smart folder"): a folder and a filter query.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct SavedSearch {
    pub(crate) dir: PathBuf,
    pub(crate) query: String,
}

impl SavedSearch {
    pub(crate) fn label(&self) -> String {
        format!("\u{201c}{}\u{201d} in {}", self.query, path_label(&self.dir))
    }
}

/// saved_searches.txt: one search per line, "folder<TAB>query" (the query
/// comes last so it may contain anything).
pub(crate) fn format_saved_searches(searches: &[SavedSearch]) -> String {
    searches.iter().map(|s| format!("{}\t{}\n", s.dir.to_string_lossy(), s.query)).collect()
}

pub(crate) fn parse_saved_searches(text: &str) -> Vec<SavedSearch> {
    text.lines()
        .filter_map(|line| {
            let (dir, query) = line.split_once('\t')?;
            (!query.is_empty()).then(|| SavedSearch { dir: PathBuf::from(dir), query: query.to_string() })
        })
        .collect()
}

pub(crate) fn write_path_list(name: &str, paths: &[PathBuf]) {
    if let Some(file) = config_file(name) {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let _ = fs::write(&file, body.join("\n"));
    }
}
