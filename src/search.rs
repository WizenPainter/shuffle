//! Searching: the home-folder index, fuzzy ranking, visit frecency, and the filter
//! operators (kind: / ext: / size: / date: / content:).

use crate::*;

/// Split a path-like query into (base directory, partial trailing name).
/// Handles `~`/`~/` expansion. A trailing `/` means "list this dir" (no partial).
pub(crate) fn split_path_query(q: &str) -> (PathBuf, String) {
    let home = home_dir().to_string_lossy().into_owned();
    let expanded = if q == "~" {
        format!("{home}/")
    } else if let Some(rest) = q.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else {
        q.to_string()
    };

    if expanded.ends_with('/') {
        let base = expanded.trim_end_matches('/');
        let base = if base.is_empty() { "/" } else { base };
        return (PathBuf::from(base), String::new());
    }
    match expanded.rsplit_once('/') {
        Some((base, partial)) => {
            let base = if base.is_empty() { "/" } else { base };
            (PathBuf::from(base), partial.to_string())
        }
        None => (PathBuf::from(expanded), String::new()),
    }
}

/// Lightweight directory listing for the palette: (name, is_dir). Uses the
/// readdir file-type (cheap), only stat-ing symlinks to resolve dir-ness.
pub(crate) fn list_dir_names(dir: &Path) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    if let Ok(read_dir) = fs::read_dir(dir) {
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = match entry.file_type() {
                Ok(t) if t.is_dir() => true,
                Ok(t) if t.is_symlink() => entry.path().is_dir(),
                _ => false,
            };
            out.push((name, is_dir));
        }
    }
    out
}

/// Character bigrams of a string.
fn bigrams(s: &str) -> Vec<(char, char)> {
    let chars: Vec<char> = s.chars().collect();
    chars.windows(2).map(|w| (w[0], w[1])).collect()
}

/// Sørensen–Dice similarity (0..1) over character bigrams. Tolerant of typos
/// and transpositions (e.g. "dcouments" vs "documents"), unlike subsequence.
fn dice(a: &str, b: &str) -> f32 {
    let ba = bigrams(a);
    let bb = bigrams(b);
    if ba.is_empty() || bb.is_empty() {
        return if a == b { 1.0 } else { 0.0 };
    }
    let mut counts: HashMap<(char, char), i32> = HashMap::new();
    for g in &bb {
        *counts.entry(*g).or_insert(0) += 1;
    }
    let mut inter = 0;
    for g in &ba {
        if let Some(c) = counts.get_mut(g) {
            if *c > 0 {
                *c -= 1;
                inter += 1;
            }
        }
    }
    2.0 * inter as f32 / (ba.len() + bb.len()) as f32
}

/// Typo-tolerant match score of a partial name against a candidate name.
/// Combines exact/prefix/substring/subsequence signals with Dice similarity.
/// Score one directory entry against the in-directory find query. Returns
/// `None` for non-matches so they're filtered out. Subsequence matches rank
/// highest; close typos (Sørensen–Dice ≥ 0.5) still match so "dcouments"
/// finds "Documents".
// ----- filter query operators (kind: / ext: / size: / date: / content:) -----

/// Broad file-type categories for `kind:` filters.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum KindClass {
    Folder,
    Image,
    Video,
    Audio,
    Pdf,
    Doc,
    Archive,
    Code,
    App,
}

impl KindClass {
    pub(crate) fn from_word(w: &str) -> Option<KindClass> {
        Some(match w {
            "folder" | "dir" | "directory" | "folders" => KindClass::Folder,
            "image" | "img" | "images" | "picture" | "photo" | "pic" => KindClass::Image,
            "video" | "videos" | "movie" | "movies" | "film" => KindClass::Video,
            "audio" | "music" | "sound" | "song" => KindClass::Audio,
            "pdf" | "pdfs" => KindClass::Pdf,
            "doc" | "docs" | "document" | "documents" | "text" => KindClass::Doc,
            "archive" | "archives" | "zip" | "compressed" => KindClass::Archive,
            "code" | "source" | "src" => KindClass::Code,
            "app" | "apps" | "application" => KindClass::App,
            _ => return None,
        })
    }

    pub(crate) fn matches(self, name: &str, is_dir: bool) -> bool {
        let ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase());
        let ext = ext.as_deref();
        match self {
            KindClass::Folder => is_dir,
            KindClass::App => ext == Some("app"),
            // Every remaining category is file-only.
            _ if is_dir => false,
            KindClass::Image => matches!(
                ext,
                Some("jpg" | "jpeg" | "png" | "gif" | "heic" | "heif" | "tiff" | "tif" | "bmp"
                    | "webp" | "svg" | "ico" | "raw")
            ),
            KindClass::Video => matches!(
                ext,
                Some("mp4" | "mov" | "avi" | "mkv" | "webm" | "m4v" | "mpg" | "mpeg" | "wmv" | "flv")
            ),
            KindClass::Audio => matches!(
                ext,
                Some("mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "aiff" | "aif" | "opus")
            ),
            KindClass::Pdf => ext == Some("pdf"),
            KindClass::Doc => matches!(
                ext,
                Some("doc" | "docx" | "txt" | "md" | "rtf" | "pages" | "key" | "numbers" | "xls"
                    | "xlsx" | "ppt" | "pptx" | "odt" | "csv" | "tsv" | "log")
            ),
            KindClass::Archive => matches!(
                ext,
                Some("zip" | "tar" | "gz" | "tgz" | "bz2" | "tbz" | "xz" | "txz" | "7z" | "rar")
            ),
            KindClass::Code => matches!(
                ext,
                Some("rs" | "go" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "cc" | "h"
                    | "hpp" | "java" | "swift" | "zig" | "rb" | "php" | "sh" | "json" | "toml"
                    | "yaml" | "yml" | "html" | "css" | "sql" | "lua" | "kt" | "scala")
            ),
        }
    }
}

/// A parsed size constraint in bytes.
#[derive(Clone, Copy)]
pub(crate) enum SizeBound {
    Gt(u64),
    Lt(u64),
    Range(u64, u64),
}

impl SizeBound {
    pub(crate) fn matches(self, size: u64) -> bool {
        match self {
            SizeBound::Gt(n) => size >= n,
            SizeBound::Lt(n) => size <= n,
            SizeBound::Range(a, b) => size >= a && size <= b,
        }
    }
}

/// Parse a byte count with an optional unit: `500`, `10k`, `2mb`, `1.5g`.
fn parse_bytes(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = if let Some(n) = s.strip_suffix("gb").or_else(|| s.strip_suffix('g')) {
        (n, 1024u64 * 1024 * 1024)
    } else if let Some(n) = s.strip_suffix("mb").or_else(|| s.strip_suffix('m')) {
        (n, 1024 * 1024)
    } else if let Some(n) = s.strip_suffix("kb").or_else(|| s.strip_suffix('k')) {
        (n, 1024)
    } else if let Some(n) = s.strip_suffix('b') {
        (n, 1)
    } else {
        (s.as_str(), 1)
    };
    let val: f64 = num.trim().parse().ok()?;
    if val < 0.0 {
        return None;
    }
    Some((val * mult as f64) as u64)
}

/// Parse a `size:` value: `>1mb`, `<100k`, `1mb..5mb`, or a bare `2gb` (exact-ish
/// → treated as "at least").
fn parse_size(s: &str) -> Option<SizeBound> {
    let s = s.trim();
    if let Some((a, b)) = s.split_once("..") {
        return Some(SizeBound::Range(parse_bytes(a)?, parse_bytes(b)?));
    }
    if let Some(rest) = s.strip_prefix(">=").or_else(|| s.strip_prefix('>')) {
        return Some(SizeBound::Gt(parse_bytes(rest)?));
    }
    if let Some(rest) = s.strip_prefix("<=").or_else(|| s.strip_prefix('<')) {
        return Some(SizeBound::Lt(parse_bytes(rest)?));
    }
    Some(SizeBound::Gt(parse_bytes(s)?))
}

/// Local midnight `days` days ago, as a `SystemTime`.
fn day_start_ago(days: i64) -> Option<SystemTime> {
    use chrono::TimeZone;
    let day = (chrono::Local::now() - chrono::Duration::days(days)).date_naive();
    let naive = day.and_hms_opt(0, 0, 0)?;
    let local = chrono::Local.from_local_datetime(&naive).single()?;
    let ts = local.timestamp();
    (ts >= 0).then(|| std::time::UNIX_EPOCH + Duration::from_secs(ts as u64))
}

/// Midnight of an explicit `YYYY-MM-DD`, as a `SystemTime`.
fn date_start(ymd: &str) -> Option<SystemTime> {
    use chrono::TimeZone;
    let day = chrono::NaiveDate::parse_from_str(ymd.trim(), "%Y-%m-%d").ok()?;
    let naive = day.and_hms_opt(0, 0, 0)?;
    let local = chrono::Local.from_local_datetime(&naive).single()?;
    let ts = local.timestamp();
    (ts >= 0).then(|| std::time::UNIX_EPOCH + Duration::from_secs(ts as u64))
}

/// A parsed search query: free text plus any filter operators.
#[derive(Default, Clone)]
pub(crate) struct FilterQuery {
    /// Free text for name matching (operators stripped out).
    pub(crate) text: String,
    pub(crate) kinds: Vec<KindClass>,
    pub(crate) exts: Vec<String>,
    pub(crate) size: Option<SizeBound>,
    pub(crate) after: Option<SystemTime>,
    pub(crate) before: Option<SystemTime>,
    /// `content:`/`text:` term, searched via Spotlight (mdfind).
    pub(crate) content: Option<String>,
}

impl FilterQuery {
    /// Split a raw query into free text + `key:value` operators. Unknown keys
    /// are treated as plain text so a stray colon never eats the query.
    pub(crate) fn parse(q: &str) -> FilterQuery {
        let mut fq = FilterQuery::default();
        let mut text_parts: Vec<&str> = Vec::new();
        for tok in q.split_whitespace() {
            let Some((key, val)) = tok.split_once(':') else {
                text_parts.push(tok);
                continue;
            };
            if val.is_empty() {
                text_parts.push(tok);
                continue;
            }
            match key.to_lowercase().as_str() {
                "kind" | "type" => match KindClass::from_word(&val.to_lowercase()) {
                    Some(k) => fq.kinds.push(k),
                    None => text_parts.push(tok),
                },
                "ext" | "extension" => fq.exts.push(val.trim_start_matches('.').to_lowercase()),
                "size" => match parse_size(val) {
                    Some(s) => fq.size = Some(s),
                    None => text_parts.push(tok),
                },
                "date" | "modified" | "mtime" => {
                    let v = val.to_lowercase();
                    let applied = match v.as_str() {
                        "today" => {
                            fq.after = day_start_ago(0);
                            fq.after.is_some()
                        }
                        "yesterday" => {
                            fq.after = day_start_ago(1);
                            fq.before = day_start_ago(0);
                            fq.after.is_some()
                        }
                        "week" | "thisweek" | "7d" => {
                            fq.after = day_start_ago(7);
                            fq.after.is_some()
                        }
                        "month" | "thismonth" | "30d" => {
                            fq.after = day_start_ago(30);
                            fq.after.is_some()
                        }
                        "year" | "365d" => {
                            fq.after = day_start_ago(365);
                            fq.after.is_some()
                        }
                        _ => {
                            if let Some(d) = v.strip_prefix(">=").or_else(|| v.strip_prefix('>')) {
                                fq.after = date_start(d);
                                fq.after.is_some()
                            } else if let Some(d) =
                                v.strip_prefix("<=").or_else(|| v.strip_prefix('<'))
                            {
                                fq.before = date_start(d);
                                fq.before.is_some()
                            } else {
                                false
                            }
                        }
                    };
                    if !applied {
                        text_parts.push(tok);
                    }
                }
                "content" | "text" | "contains" => fq.content = Some(val.to_string()),
                _ => text_parts.push(tok),
            }
        }
        fq.text = text_parts.join(" ");
        fq
    }

    /// True when any local (non-content) operator is present.
    pub(crate) fn has_local_filters(&self) -> bool {
        !self.kinds.is_empty()
            || !self.exts.is_empty()
            || self.size.is_some()
            || self.after.is_some()
            || self.before.is_some()
    }

    /// Whether an entry passes the local operators (kind/ext/size/date). Content
    /// is handled separately (async, via Spotlight).
    pub(crate) fn matches_entry(&self, name: &str, is_dir: bool, size: u64, modified: Option<SystemTime>) -> bool {
        if !self.kinds.is_empty() && !self.kinds.iter().any(|k| k.matches(name, is_dir)) {
            return false;
        }
        if !self.exts.is_empty() {
            let ext = Path::new(name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_lowercase());
            match ext {
                Some(e) if self.exts.iter().any(|x| x == &e) => {}
                _ => return false,
            }
        }
        if let Some(sb) = self.size {
            if is_dir || !sb.matches(size) {
                return false;
            }
        }
        if self.after.is_some() || self.before.is_some() {
            let Some(m) = modified else { return false };
            if let Some(a) = self.after {
                if m < a {
                    return false;
                }
            }
            if let Some(b) = self.before {
                if m >= b {
                    return false;
                }
            }
        }
        true
    }
}

pub(crate) fn find_score(q: &str, name: &str) -> Option<i32> {
    let ql = q.to_lowercase();
    let nl = name.to_lowercase();
    let penalty = nl.len() as i32 / 4;
    if nl == ql {
        return Some(100_000);
    }
    if nl.starts_with(&ql) {
        return Some(50_000 - penalty);
    }
    if let Some(fs) = fuzzy_score(&ql, &nl) {
        return Some(10_000 + fs - penalty);
    }
    let d = dice(&ql, &nl);
    if d >= 0.5 {
        return Some((d * 5_000.0) as i32 - penalty);
    }
    None
}

/// Score the names that match the folder filter's text, in the order given.
/// Names containing every typed word win outright: `find_score` also accepts
/// letters scattered across a long name, and under a column sort those would
/// sit among the real matches. They only show when nothing matches literally.
pub(crate) fn score_names<'a>(q: &str, names: impl Iterator<Item = (usize, &'a str)>) -> Vec<(i32, usize)> {
    let ql = q.to_lowercase();
    let words: Vec<&str> = ql.split_whitespace().collect();
    let mut literal = Vec::new();
    let mut loose = Vec::new();
    for (i, name) in names {
        let nl = name.to_lowercase();
        let score = find_score(q, name);
        if words.iter().all(|w| nl.contains(w)) {
            literal.push((score.unwrap_or(0), i));
        } else if let Some(s) = score {
            loose.push((s, i));
        }
    }
    if literal.is_empty() { loose } else { literal }
}

/// Built-in app commands whose name matches `q` (prefix or close typo), shown
/// in the palette ahead of file results. Currently just "Settings".
pub(crate) fn command_matches(q: &str) -> Vec<PaletteItem> {
    let ql = q.to_lowercase();
    let mut out = Vec::new();
    let aliases = ["settings", "preferences", "config"];
    let hit = aliases
        .iter()
        .any(|a| a.starts_with(&ql) || dice(&ql, a) >= 0.6);
    if hit {
        out.push(PaletteItem {
            title: tr("Settings").to_string(),
            subtitle: tr("Open Shuffle settings").to_string(),
            action: Action::OpenSettings,
            is_dir: false,
            title_hl: Vec::new(),
            subtitle_hl: Vec::new(),
        });
    }
    out
}

pub(crate) fn match_score(partial: &str, name: &str) -> i32 {
    let p = partial.to_lowercase();
    let n = name.to_lowercase();
    if p.is_empty() {
        return 0;
    }
    let mut score = 0;
    if n == p {
        score += 10_000;
    }
    if n.starts_with(&p) {
        score += 4_000;
    }
    if n.contains(&p) {
        score += 1_500;
    }
    if let Some(fs) = fuzzy_score(&p, &n) {
        score += 800 + fs;
    }
    score += (dice(&p, &n) * 2_000.0) as i32;
    score -= (n.len() as i32) / 4; // mild preference for shorter names
    score
}

/// Case-insensitive fuzzy (subsequence) score of `needle` against `haystack`.
/// Higher is better; `None` if `needle` isn't a subsequence. Rewards
/// contiguous runs and word-start matches, lightly penalizes length.
fn fuzzy_score(needle: &str, haystack: &str) -> Option<i32> {
    let n: Vec<char> = needle.to_lowercase().chars().collect();
    let h: Vec<char> = haystack.to_lowercase().chars().collect();
    if n.is_empty() {
        return Some(0);
    }
    let mut hi = 0usize;
    let mut score = 0i32;
    let mut last_match: i32 = -2;
    for &nc in &n {
        let mut found = None;
        while hi < h.len() {
            if h[hi] == nc {
                found = Some(hi);
                break;
            }
            hi += 1;
        }
        let pos = found?;
        if pos as i32 == last_match + 1 {
            score += 6; // contiguous run
        }
        if pos == 0
            || matches!(h[pos - 1], '/' | ' ' | '_' | '-' | '.')
        {
            score += 10; // start of a word/segment
        }
        score -= (pos as i32) / 4; // earlier matches slightly better
        last_match = pos as i32;
        hi = pos + 1;
    }
    score -= (h.len() as i32) / 8; // prefer shorter names
    Some(score)
}

use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatchConfig, Matcher, Utf32Str, Utf32String};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Range;

/// One entry in the in-memory file index.
pub(crate) struct IndexEntry {
    pub(crate) path: PathBuf,
    pub(crate) is_dir: bool,
    /// The path relative to the index root, folded (`fold_chars`) once at
    /// build time so a keystroke never re-folds or allocates per entry.
    pub(crate) key: Utf32String,
    /// Char offset in `key` where the basename starts.
    name_start: u32,
    /// Path components below the root (1 = directly inside it).
    pub(crate) depth: u16,
}

impl IndexEntry {
    pub(crate) fn new(root: &Path, path: PathBuf, is_dir: bool) -> Self {
        let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy();
        let depth = rel.matches('/').count().saturating_add(1).min(u16::MAX as usize) as u16;
        let (key, name_start) = fold_key(&rel);
        IndexEntry {
            path,
            is_dir,
            key,
            name_start,
            depth,
        }
    }

    /// The display basename (derived on demand; only a few are shown).
    pub(crate) fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// A flat, in-memory index of everything under a root directory, used for fast
/// fuzzy search without spawning Spotlight.
pub(crate) struct FileIndex {
    pub(crate) entries: Vec<IndexEntry>,
    /// What `IndexEntry::key` paths are relative to (home).
    pub(crate) root: PathBuf,
    /// The walk hit `INDEX_MAX_ENTRIES` or `INDEX_TIME_BUDGET` and stopped
    /// early, so some files are missing (surfaced in the palette footer).
    pub(crate) partial: bool,
}

/// Hard caps on one index build, so a pathological tree (a huge synced drive,
/// a runaway generated folder) can't eat unbounded memory or walk forever.
const INDEX_MAX_ENTRIES: usize = 1_000_000;
const INDEX_TIME_BUDGET: Duration = Duration::from_secs(300);
/// Index freshness (see `refresh_index_if_stale`).
pub(crate) const INDEX_MAX_AGE: Duration = Duration::from_secs(60);
pub(crate) const INDEX_DIRTY_AGE: Duration = Duration::from_secs(10);

/// Non-hidden directory names we never descend into (huge + irrelevant to file
/// search). Hidden dirs (dotfiles like .bun, .pyenv, .cargo, .git, .Trash) are
/// skipped wholesale via `skip_hidden`, which removes the bulk of the noise —
/// that already covers the dot-named generated trees (.cache, .venv, .npm,
/// .gradle, .m2, .cargo/registry, .rustup).
///
/// The build-output/dependency dirs below are the big win on a developer
/// machine: a single `~/Documents/Projects` can hide hundreds of thousands of
/// generated files under `target`/`build`/`Pods`/etc. Indexing those bloats the
/// walk (slow launch), the memory, and the search results. We skip them the way
/// `ripgrep`/`fd` do by default.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "Library",
    // Build outputs / generated artifacts.
    "target",       // Rust/Java
    "build",        // Gradle/CMake/Xcode/etc.
    "dist",         // JS/Python bundles
    "DerivedData",  // Xcode
    "Pods",         // CocoaPods
    "Carthage",     // Carthage
    "__pycache__",  // Python bytecode
    // Vendored dependencies.
    "vendor",
    "bower_components",
    "venv",          // Python virtualenvs not named .venv
    "site-packages", // installed Python packages
];

impl FileIndex {
    /// Walk `root` in parallel (jwalk), skipping hidden dirs and noise dirs,
    /// into a flat list. Folders `access` holds back are listed but not
    /// entered. Runs off the UI thread.
    pub(crate) fn build(root: PathBuf, access: FolderAccess) -> Self {
        // Leave a couple of cores for the UI thread so the (still fairly large)
        // first-launch walk can't starve rendering and make Cmd+P feel frozen.
        let threads = std::thread::available_parallelism()
            .map(|n| (n.get().saturating_sub(2)).max(2))
            .unwrap_or(2);
        // `~/Library` is skipped as noise, but the cloud drives live inside
        // it: Dropbox / Google Drive / OneDrive sync to
        // `~/Library/CloudStorage/<Provider>` and iCloud Drive to
        // `~/Library/Mobile Documents/com~apple~CloudDocs`. Walk that narrow
        // path through Library and nothing else, so cloud files show up in
        // the palette.
        let home = home_dir();
        let library = home.join("Library");
        let mobile_docs = library.join("Mobile Documents");
        let walker = jwalk::WalkDir::new(&root)
            .skip_hidden(true)
            .parallelism(jwalk::Parallelism::RayonNewPool(threads))
            .process_read_dir(move |_depth, path, _state, children| {
                // The Go module cache (`~/go/pkg`, hundreds of thousands of files)
                // is the single biggest source of index noise, but `pkg` is a
                // legitimate source-dir name in Go projects — so only skip it
                // when its parent directory is literally `go`.
                let parent_is_go = path.file_name().is_some_and(|n| n == "go");
                let at_library = path == library.as_path();
                let at_mobile_docs = path == mobile_docs.as_path();
                children.retain(|res| match res {
                    Ok(e) => {
                        let name = e.file_name();
                        let name = name.to_string_lossy();
                        // Inside Library, descend only toward the cloud drives.
                        if at_library {
                            return e.file_type().is_dir()
                                && (name == "CloudStorage" || name == "Mobile Documents");
                        }
                        if at_mobile_docs {
                            return e.file_type().is_dir() && name == "com~apple~CloudDocs";
                        }
                        if e.file_type().is_dir() {
                            if SKIP_DIRS.contains(&name.as_ref()) {
                                // The home-level Library alone passes, for the
                                // cloud-drive path above.
                                return name == "Library" && path == home.as_path();
                            }
                            if parent_is_go && name == "pkg" {
                                return false;
                            }
                            true
                        } else {
                            true
                        }
                    }
                    Err(_) => false,
                });
                for e in children.iter_mut().flatten() {
                    if e.file_type().is_dir() && access.is_closed(&e.path()) {
                        e.read_children_path = None;
                    }
                }
            });

        let deadline = Instant::now() + INDEX_TIME_BUDGET;
        let mut entries = Vec::new();
        let mut partial = false;
        let mut walk = walker.into_iter();
        for seen in 0usize.. {
            let Some(entry) = walk.next() else { break };
            if entries.len() >= INDEX_MAX_ENTRIES
                || (seen % 4096 == 4095 && Instant::now() >= deadline)
            {
                partial = true;
                // Winding the walk down waits on in-flight directory reads
                // (slow on cloud drives); do that off this thread so the
                // partial index lands now.
                std::thread::spawn(move || drop(walk));
                break;
            }
            let Ok(e) = entry else { continue };
            if e.depth() == 0 {
                continue; // the root itself
            }
            let is_dir = e.file_type().is_dir();
            entries.push(IndexEntry::new(&root, e.path(), is_dir));
        }
        FileIndex {
            entries,
            root,
            partial,
        }
    }

    /// Rank the index against `query` in parallel; return the top `limit`.
    ///
    /// The query is whitespace-separated terms in any order, with fzf syntax
    /// (`!neg`, `^prefix`, `suffix$`, `'exact`). Each term is tried against
    /// the basename first, then the whole home-relative path; every term that
    /// hits the basename lifts the entry a full tier, so "main shuffle" puts
    /// `shuffle/src/main.rs` above files merely *under* a "main" folder.
    /// Within a tier our name signals (exact / stem / prefix, coverage, depth,
    /// dir) and nucleo's match quality order things, then `frecency` nudges
    /// near-ties toward frequently/recently visited folders.
    pub(crate) fn search(&self, query: &str, limit: usize, frecency: &Frecency) -> Vec<SearchHit> {
        let q = PathQuery::parse(query);
        if q.terms.is_empty() || limit == 0 {
            return Vec::new();
        }
        // Over-collect so the frecency nudge can still reorder near-ties.
        let k = limit * 4;
        let mut ranked = self.top_k(k, |e, m| rank_index_entry(&q, e, m));

        // Typo fallback (single plain term only): bigram similarity on the
        // name, for transposed/misspelled queries ("dcouments"). Only worth
        // the extra pass when the fuzzy pass came up short on names that
        // actually contain the term — on a big index a misspelling still
        // "fuzzy-matches" plenty of long names letter by letter, so counting
        // those would starve the fallback exactly when it's needed.
        if let Some(bigrams) = &q.typo {
            let needle = q.terms[0].needle_text();
            let solid = ranked
                .iter()
                .filter(|&&(_, i)| {
                    let e = &self.entries[i];
                    name_signals(e.key.slice(e.name_start as usize..), needle) > 0
                })
                .count();
            if solid < limit {
                let q_len = q.terms[0].needle_text().len() as i64;
                for (r, i) in self.top_k(k, |e, m| rank_typo(&q, bigrams, q_len, e, m)) {
                    match ranked.iter_mut().find(|x| x.1 == i) {
                        Some(x) => x.0 = x.0.max(r),
                        None => ranked.push((r, i)),
                    }
                }
            }
        }

        for (r, i) in ranked.iter_mut() {
            let e = &self.entries[*i];
            *r += frecency.bias(&e.path, e.is_dir);
        }
        ranked.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| self.name_len(a.1).cmp(&self.name_len(b.1)))
                .then_with(|| a.1.cmp(&b.1))
        });
        ranked.truncate(limit);

        PATH_MATCHER.with(|m| {
            let m = &mut *m.borrow_mut();
            ranked
                .into_iter()
                .map(|(_, i)| {
                    let e = &self.entries[i];
                    let (title_hl, subtitle_hl) = highlight_hit(&q, &self.root, &e.path, m);
                    SearchHit {
                        name: e.name(),
                        path: e.path.clone(),
                        is_dir: e.is_dir,
                        title_hl,
                        subtitle_hl,
                    }
                })
                .collect()
        })
    }

    /// Folded basename length (chars) of entry `i`: the rank tie-breaker.
    fn name_len(&self, i: usize) -> u32 {
        let e = &self.entries[i];
        e.key.len() as u32 - e.name_start
    }

    /// Score every entry with `rank` across the rayon pool, keeping only the
    /// best `k` per chunk (bounded heaps, merged) instead of sorting every
    /// match. Returns (rank, entry index), best first; ties break on shorter
    /// basename, then index, so results are deterministic.
    fn top_k(
        &self,
        k: usize,
        rank: impl Fn(&IndexEntry, &mut Matcher) -> Option<i64> + Sync,
    ) -> Vec<(i64, usize)> {
        const CHUNK: usize = 4096;
        self.entries
            .par_chunks(CHUNK)
            .enumerate()
            .map(|(c, chunk)| {
                PATH_MATCHER.with(|m| {
                    let m = &mut *m.borrow_mut();
                    let mut top = TopK::new(k);
                    for (j, e) in chunk.iter().enumerate() {
                        if let Some(r) = rank(e, m) {
                            top.push(r, self.name_len(c * CHUNK + j), c * CHUNK + j);
                        }
                    }
                    top
                })
            })
            .reduce(|| TopK::new(k), TopK::merge)
            .into_sorted()
    }
}

thread_local! {
    /// One nucleo matcher (and its scratch matrices) per search thread,
    /// reused across keystrokes instead of reallocated per query.
    static PATH_MATCHER: RefCell<Matcher> =
        RefCell::new(Matcher::new(MatchConfig::DEFAULT.match_paths()));
}

/// One ranked index hit, with match ranges (byte offsets into `name` and the
/// full path string) for highlighting in the palette.
pub(crate) struct SearchHit {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) is_dir: bool,
    pub(crate) title_hl: Vec<Range<usize>>,
    pub(crate) subtitle_hl: Vec<Range<usize>>,
}

/// Bounded best-`cap` collector: a min-heap whose top is the current worst
/// keeper, keyed on (rank, shorter name, lower index) for deterministic ties.
pub(crate) struct TopK {
    pub(crate) cap: usize,
    heap: BinaryHeap<Reverse<(i64, Reverse<u32>, Reverse<usize>)>>,
}

impl TopK {
    pub(crate) fn new(cap: usize) -> Self {
        TopK {
            cap,
            heap: BinaryHeap::with_capacity(cap.min(1024) + 1),
        }
    }

    pub(crate) fn push(&mut self, rank: i64, name_len: u32, idx: usize) {
        let item = Reverse((rank, Reverse(name_len), Reverse(idx)));
        if self.heap.len() < self.cap {
            self.heap.push(item);
        } else if self.heap.peek().is_some_and(|worst| item < *worst) {
            self.heap.pop();
            self.heap.push(item);
        }
    }

    fn merge(mut self, other: TopK) -> TopK {
        for Reverse((r, Reverse(n), Reverse(i))) in other.heap {
            self.push(r, n, i);
        }
        self
    }

    pub(crate) fn into_sorted(self) -> Vec<(i64, usize)> {
        // Ascending over `Reverse` = best first.
        self.heap
            .into_sorted_vec()
            .into_iter()
            .map(|Reverse((r, _, Reverse(i)))| (r, i))
            .collect()
    }
}

/// Every query term that matches the basename (not just the path) is worth a
/// whole tier: name matches always outrank path-only ones, whatever the
/// within-tier signals or frecency say.
const NAME_TERM_TIER: i64 = 1 << 32;
/// Typo-fallback hits compete inside the (single-term) name tier, scored
/// on a similarity × 1500 scale: above letter-by-letter subsequence matches,
/// below any name that contains the query outright (+1500 and up).
const TYPO_TIER: i64 = NAME_TERM_TIER;
/// Frecency may reorder similar matches, never override real text signals:
/// at most a few matched characters' / path components' worth.
pub(crate) const MAX_FRECENCY_BIAS: f64 = 48.0;
const FRECENCY_BIAS_SCALE: f64 = 12.0;

/// A parsed palette query: folded, then split into nucleo atoms.
pub(crate) struct PathQuery {
    /// Terms that must match (basename or path), in any order.
    terms: Vec<Atom>,
    /// `!term`s: an entry whose path contains any of these is dropped.
    exclusions: Vec<Atom>,
    /// Bigrams of the needle when the query is one plain fuzzy term without
    /// a `/` (a name, not a path) — the only shape the typo fallback fits.
    pub(crate) typo: Option<Vec<(char, char)>>,
}

impl PathQuery {
    pub(crate) fn parse(query: &str) -> Self {
        // Both sides are pre-folded, so case is already uniform — but we still
        // ask for `Ignore`: nucleo-matcher 0.3's case-sensitive ASCII path for
        // `^prefix`/`suffix$` compares the whole haystack instead of the
        // anchored slice, so those atoms would never match. Smart
        // normalization lets a plain "cafe" match "café".
        let (exclusions, terms): (Vec<Atom>, Vec<Atom>) = Pattern::parse(
            &fold_query(query),
            CaseMatching::Ignore,
            Normalization::Smart,
        )
        .atoms
        .into_iter()
        .partition(|a| a.negative);
        let typo = (terms.len() == 1 && terms[0].kind == AtomKind::Fuzzy)
            .then(|| terms[0].needle_text().chars().collect::<Vec<char>>())
            .filter(|q| !q.contains(&'/'))
            .map(|q| q.windows(2).map(|w| (w[0], w[1])).collect());
        PathQuery {
            terms,
            exclusions,
            typo,
        }
    }
}

/// Text rank of one entry, or `None` if a term misses or an exclusion hits.
fn rank_index_entry(q: &PathQuery, e: &IndexEntry, m: &mut Matcher) -> Option<i64> {
    let key = e.key.slice(..);
    let name = e.key.slice(e.name_start as usize..);
    for x in &q.exclusions {
        x.score(key, m)?; // negative atoms score None when they match
    }
    let mut name_terms = 0i64;
    let mut name_needles = 0i64;
    let mut score = 0i64;
    for t in &q.terms {
        if let Some(s) = term_score(t, name, m) {
            name_terms += 1;
            name_needles += t.needle_text().len() as i64;
            score += s as i64 + name_signals(name, t.needle_text());
        } else {
            score += term_score(t, key, m)? as i64;
        }
    }
    // Coverage: the closer the name's length is to what matched it, the better
    // ("Documents" beats "DocumentSymbolProvider.js" for "documents").
    score -= (name.len() as i64 - name_needles).max(0) * 4;
    // Depth: shallower paths (closer to home) rank higher.
    score -= e.depth as i64 * 8;
    if e.is_dir {
        score += 40;
    }
    Some(name_terms * NAME_TERM_TIER + score)
}

/// `t`'s score on `hay`, or `None` if it misses or is too scattered.
fn term_score(t: &Atom, hay: Utf32Str, m: &mut Matcher) -> Option<u16> {
    t.score(hay, m).filter(|_| tight_enough(t, hay))
}

/// A fuzzy term only counts if its letters sit within a window of about
/// twice its length. Otherwise the "match" is a few letters strewn across a
/// long name or path ("finder2" through "…Finance and Risk… (2008).pdf") —
/// and a scattered *name* match would even earn a whole tier. Nucleo's
/// boundary bonuses score such strays about as well as real abbreviations,
/// so this checks the span instead. Anchored/substring atoms are contiguous.
fn tight_enough(t: &Atom, hay: Utf32Str) -> bool {
    if t.kind != AtomKind::Fuzzy {
        return true;
    }
    let needle = t.needle_text();
    let (h, n) = (hay.len() as u32, needle.len() as u32);
    let limit = 2 * n + 3;
    if n <= 1 || h <= limit {
        return true; // the whole haystack fits the window
    }
    // Minimum-window subsequence: a forward pass finds the next match end,
    // a backward pass from there its latest start; then slide past it.
    let mut found = false;
    let mut start = 0;
    loop {
        let (mut i, mut j) = (start, 0);
        while i < h && j < n {
            if hay.get(i) == needle.get(j) {
                j += 1;
            }
            i += 1;
        }
        if j < n {
            break;
        }
        found = true;
        let end = i - 1;
        let (mut k, mut j) = (i, n);
        while j > 0 {
            k -= 1;
            if hay.get(k) == needle.get(j - 1) {
                j -= 1;
            }
        }
        if end - k < limit {
            return true;
        }
        start = k + 1;
    }
    // A match nucleo found that a plain char scan can't (normalization,
    // e.g. "cafe" vs "café"): trust nucleo.
    !found
}

/// Our strong basename signals for one term that matched the name: exact
/// name, stem (name without extension), prefix, substring.
fn name_signals(name: Utf32Str, needle: Utf32Str) -> i64 {
    let mut s = 0;
    if utf32_eq(name, needle) {
        s += 100_000; // exact name match — always wins
    } else if let Some(dot) = name.chars().enumerate().filter(|&(_, c)| c == '.').last() {
        if dot.0 > 0 && utf32_eq(name.slice(..dot.0), needle) {
            s += 60_000; // name without extension matches
        }
    }
    if utf32_starts_with(name, needle) {
        s += 5_000;
    } else if (1..name.len()).any(|i| utf32_starts_with(name.slice(i..), needle)) {
        s += 1_500;
    }
    s
}

/// Typo-fallback rank: bigram similarity of the (single) term to the name.
fn rank_typo(
    q: &PathQuery,
    bigrams: &[(char, char)],
    q_len: i64,
    e: &IndexEntry,
    m: &mut Matcher,
) -> Option<i64> {
    let name = e.key.slice(e.name_start as usize..);
    let sim = name_bigram_dice(bigrams, name);
    if sim < 0.5 {
        return None;
    }
    let key = e.key.slice(..);
    for x in &q.exclusions {
        x.score(key, m)?;
    }
    let mut score = TYPO_TIER + (sim * 1500.0) as i64;
    score -= (name.len() as i64 - q_len).max(0) * 4; // coverage
    score -= e.depth as i64 * 8; // depth
    if e.is_dir {
        score += 40;
    }
    Some(score)
}

fn utf32_eq(a: Utf32Str, b: Utf32Str) -> bool {
    a.len() == b.len() && a.chars().eq(b.chars())
}

fn utf32_starts_with(h: Utf32Str, n: Utf32Str) -> bool {
    h.len() >= n.len() && h.chars().zip(n.chars()).all(|(a, b)| a == b)
}

/// Fold text for matching: lowercase, then canonically compose adjacent pairs
/// (NFC-style), so the decomposed names macOS file systems hand back
/// ("cafe" + U+0301) equal a typed, precomposed "café". With `spans`, also
/// records each folded char's byte range in `text`, to map match indices back
/// onto the original string for highlighting.
fn fold_chars(text: &str, mut spans: Option<&mut Vec<Range<usize>>>) -> Vec<char> {
    let mut out: Vec<char> = Vec::with_capacity(text.len());
    for (start, ch) in text.char_indices() {
        let end = start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            let composed = out
                .last()
                .and_then(|&prev| unicode_normalization::char::compose(prev, lc));
            if let Some(c) = composed {
                *out.last_mut().unwrap() = c;
                if let Some(last) = spans.as_deref_mut().and_then(|s| s.last_mut()) {
                    last.end = end;
                }
            } else {
                out.push(lc);
                if let Some(s) = spans.as_deref_mut() {
                    s.push(start..end);
                }
            }
        }
    }
    out
}

/// `fold_chars` as a string (for queries); ASCII takes a fast path.
pub(crate) fn fold_query(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    fold_chars(text, None).into_iter().collect()
}

/// Fold a home-relative path into a matcher key + basename char offset.
fn fold_key(rel: &str) -> (Utf32String, u32) {
    if rel.is_ascii() {
        let s = rel.to_ascii_lowercase();
        let name_start = s.rfind('/').map_or(0, |i| i + 1) as u32;
        return (Utf32String::Ascii(s.into_boxed_str()), name_start);
    }
    let chars = fold_chars(rel, None);
    let name_start = chars.iter().rposition(|&c| c == '/').map_or(0, |i| i + 1) as u32;
    // Built directly (not via `From<&str>`) so nucleo's grapheme collapsing
    // can't shift char offsets away from what `fold_chars` produced.
    let key = if chars.iter().all(char::is_ascii) {
        Utf32String::Ascii(chars.into_iter().collect::<String>().into_boxed_str())
    } else {
        Utf32String::Unicode(chars.into_boxed_slice())
    };
    (key, name_start)
}

/// Match ranges for one hit as byte ranges into its title (the basename) and
/// subtitle (the full path): basename-matched terms light up the title,
/// path-only terms the subtitle. Re-runs the terms (with indices) on just
/// the few displayed hits, so the hot scoring loop never tracks positions.
fn highlight_hit(
    q: &PathQuery,
    root: &Path,
    path: &Path,
    m: &mut Matcher,
) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let full = path.to_string_lossy();
    let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
    let rel_off = full.len().saturating_sub(rel.len());
    let name_len = path.file_name().map_or(0, |n| n.to_string_lossy().len());
    let name_off = full.len().saturating_sub(name_len);

    let mut spans = Vec::with_capacity(rel.len());
    let chars = fold_chars(&rel, Some(&mut spans));
    let name_start = chars.iter().rposition(|&c| c == '/').map_or(0, |i| i + 1);
    let hay = Utf32Str::Unicode(&chars);
    let name = hay.slice(name_start..);

    let (mut in_name, mut in_path, mut idx) = (Vec::new(), Vec::new(), Vec::new());
    for t in &q.terms {
        idx.clear();
        if t.indices(name, m, &mut idx).is_some() && tight_enough(t, name) {
            in_name.extend(idx.iter().map(|&i| name_start + i as usize));
            continue;
        }
        idx.clear();
        if t.indices(hay, m, &mut idx).is_some() && tight_enough(t, hay) {
            in_path.extend(idx.iter().map(|&i| i as usize));
        }
    }
    // Byte offsets: rel-relative spans → full path → (title) basename.
    let to_ranges = |mut ix: Vec<usize>, shift: isize| -> Vec<Range<usize>> {
        ix.sort_unstable();
        ix.dedup();
        let mut out: Vec<Range<usize>> = Vec::new();
        for r in ix.into_iter().filter_map(|i| spans.get(i)) {
            let r = (r.start as isize + shift) as usize..(r.end as isize + shift) as usize;
            match out.last_mut() {
                Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
                _ => out.push(r),
            }
        }
        out
    };
    let title = to_ranges(in_name, rel_off as isize - name_off as isize);
    let subtitle = to_ranges(in_path, rel_off as isize);
    (title, subtitle)
}

/// Read-only frecency snapshot for search workers (which can't reach the
/// UI-owned `VisitLog`): visited folders → visit score.
#[derive(Default)]
pub(crate) struct Frecency {
    pub(crate) root: PathBuf,
    pub(crate) folders: HashMap<PathBuf, f64>,
}

impl Frecency {
    /// Bias for one hit from its nearest visited ancestor (decaying by half
    /// per level up), capped at `MAX_FRECENCY_BIAS`. The root itself (and
    /// anything above it) is ignored — it would bias every result equally.
    pub(crate) fn bias(&self, path: &Path, is_dir: bool) -> i64 {
        if self.folders.is_empty() {
            return 0;
        }
        let nearest = if is_dir { Some(path) } else { path.parent() };
        let root_len = self.root.as_os_str().len();
        nearest
            .into_iter()
            .flat_map(Path::ancestors)
            .take_while(|dir| dir.as_os_str().len() > root_len)
            .enumerate()
            .find_map(|(up, dir)| self.folders.get(dir).map(|f| f * 0.5f64.powi(up as i32)))
            .map_or(0, |f| (f.ln_1p() * FRECENCY_BIAS_SCALE).min(MAX_FRECENCY_BIAS) as i64)
    }
}

/// Persisted folder-visit log (`visits.txt`, `rank\tunix_secs\tpath` lines)
/// behind palette frecency. Each visit adds 1 to a folder's rank; ranks are
/// scaled down together once their total grows large (zoxide-style aging),
/// and recency multiplies the rank at query time.
#[derive(Default)]
pub(crate) struct VisitLog {
    pub(crate) folders: HashMap<PathBuf, (f64, u64)>,
}

const VISITS_FILE: &str = "visits.txt";
const VISITS_CAP: usize = 500;
const VISITS_MAX_TOTAL_RANK: f64 = 2_000.0;

impl VisitLog {
    pub(crate) fn load() -> Self {
        let mut folders = HashMap::new();
        if let Some(text) = config_file(VISITS_FILE).and_then(|f| fs::read_to_string(f).ok()) {
            for line in text.lines() {
                let mut parts = line.splitn(3, '\t');
                let (Some(rank), Some(secs), Some(path)) = (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                if let (Ok(rank), Ok(secs)) = (rank.parse::<f64>(), secs.parse::<u64>()) {
                    folders.insert(PathBuf::from(path), (rank, secs));
                }
            }
        }
        VisitLog { folders }
    }

    pub(crate) fn record(&mut self, dir: &Path) {
        let now = unix_now();
        let slot = self.folders.entry(dir.to_path_buf()).or_insert((0.0, now));
        slot.0 += 1.0;
        slot.1 = now;
        let total: f64 = self.folders.values().map(|v| v.0).sum();
        if total > VISITS_MAX_TOTAL_RANK {
            let factor = 0.9 * VISITS_MAX_TOTAL_RANK / total;
            self.folders.retain(|_, v| {
                v.0 *= factor;
                v.0 >= 0.5
            });
        }
        if self.folders.len() > VISITS_CAP {
            let mut scored: Vec<(f64, PathBuf)> = self
                .folders
                .iter()
                .map(|(p, &(r, t))| (visit_frecency(r, t, now), p.clone()))
                .collect();
            scored.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, p) in scored.into_iter().take(self.folders.len() - VISITS_CAP) {
                self.folders.remove(&p);
            }
        }
        self.save();
    }

    pub(crate) fn save(&self) {
        let Some(path) = config_file(VISITS_FILE) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut out = String::new();
        for (p, (rank, secs)) in &self.folders {
            out.push_str(&format!("{rank:.3}\t{secs}\t{}\n", p.to_string_lossy()));
        }
        let _ = fs::write(&path, out);
    }

    /// Snapshot scores (rank × recency) for a search over `root`.
    pub(crate) fn frecency(&self, root: &Path) -> Frecency {
        let now = unix_now();
        Frecency {
            root: root.to_path_buf(),
            folders: self
                .folders
                .iter()
                .filter(|(p, _)| p.starts_with(root) && p.as_path() != root)
                .map(|(p, &(r, t))| (p.clone(), visit_frecency(r, t, now)))
                .collect(),
        }
    }
}

/// Recency-weighted visit score: recent visits count for much more.
fn visit_frecency(rank: f64, last: u64, now: u64) -> f64 {
    let age = now.saturating_sub(last);
    let mult = if age < 3_600 {
        4.0
    } else if age < 86_400 {
        2.0
    } else if age < 7 * 86_400 {
        0.5
    } else {
        0.25
    };
    rank * mult
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn is_word_boundary(c: char) -> bool {
    matches!(c, '/' | ' ' | '_' | '-' | '.')
}

/// Allocation-free Sørensen–Dice over character bigrams: query bigrams are
/// pre-computed from the folded query; `name` is a folded index basename.
/// Tolerant of typos/transpositions (e.g. "dcouments" vs "documents"). Fast
/// enough to run on every index entry when the fuzzy pass comes up short.
fn name_bigram_dice(q_bigrams: &[(char, char)], name: Utf32Str) -> f32 {
    let qn = q_bigrams.len();
    if qn == 0 {
        return 0.0;
    }
    let cap = qn.min(64);
    let mut used = [false; 64];
    let mut inter = 0usize;
    let mut name_bigrams = 0usize;
    let mut prev: Option<char> = None;
    for lc in name.chars() {
        if let Some(p) = prev {
            name_bigrams += 1;
            for i in 0..cap {
                if !used[i] && q_bigrams[i] == (p, lc) {
                    used[i] = true;
                    inter += 1;
                    break;
                }
            }
        }
        prev = Some(lc);
    }
    if name_bigrams == 0 {
        return 0.0;
    }
    2.0 * inter as f32 / (qn + name_bigrams) as f32
}

/// Full ranking of one candidate: subsequence gate + strong exact/prefix
/// bonuses, a coverage penalty (favor names close to the query length), and a
/// path-depth penalty (shallower = closer to home = ranked higher). Used by
/// the Spotlight fallback; mirrors the index's within-tier name signals.
/// `q_str` is the lowercased query string; `q` its chars.
fn score_entry(q: &[char], q_str: &str, name: &str, path: &Path, is_dir: bool) -> Option<i32> {
    let mut score = index_score(q, name)?;
    let name_lc = name.to_lowercase();

    if name_lc == q_str {
        score += 100_000; // exact name match — always wins
    } else {
        let stem = name_lc.rsplit_once('.').map(|(s, _)| s).unwrap_or(&name_lc);
        if stem == q_str {
            score += 60_000; // name without extension matches
        }
    }
    if name_lc.starts_with(q_str) {
        score += 5_000;
    } else if name_lc.contains(q_str) {
        score += 1_500;
    }

    // Coverage: the closer the name's length is to the query, the better
    // ("Documents" beats "DocumentSymbolProvider.js" for "documents").
    let name_len = name.chars().count() as i32;
    score -= (name_len - q.len() as i32).max(0) * 4;
    // Depth: shallower paths (closer to home) rank higher.
    score -= path.components().count() as i32 * 8;
    if is_dir {
        score += 40;
    }
    Some(score)
}

/// Allocation-free subsequence fuzzy score (fzf-style). `query` is pre-lowercased.
/// Returns `None` if `query` isn't a subsequence of `name`. Rewards contiguous
/// runs and word-start matches; lightly penalizes length. Built for speed —
/// called on every index entry, every keystroke.
fn index_score(query: &[char], name: &str) -> Option<i32> {
    let mut qi = 0;
    let mut score = 0i32;
    let mut last: i32 = -2;
    let mut idx: i32 = 0;
    let mut prev = '/'; // treat string start as a boundary
    for ch in name.chars() {
        if qi >= query.len() {
            break;
        }
        if ch.to_ascii_lowercase() == query[qi] {
            if idx == last + 1 {
                score += 6;
            }
            if idx == 0 || is_word_boundary(prev) {
                score += 10;
            }
            score -= idx / 4;
            last = idx;
            qi += 1;
        }
        prev = ch;
        idx += 1;
    }
    if qi == query.len() {
        Some(score - idx / 8)
    } else {
        None
    }
}

/// Spotlight-backed name search: gather candidates with `mdfind`, then fuzzy
/// rank by filename. Used as a fallback while the in-memory index is building.
/// Full-text search inside `dir` via Spotlight: paths whose content matches
/// `term`. Scoped with `-onlyin` so it's fast and folder-local. Returns the
/// absolute paths (the in-folder filter keeps only direct children of these).
pub(crate) fn mdfind_content(dir: &Path, term: &str) -> HashSet<PathBuf> {
    let term = term.trim();
    let mut out = HashSet::new();
    if term.is_empty() {
        return out;
    }
    // Case- and diacritic-insensitive substring match on indexed text content.
    let query = format!("kMDItemTextContent == \"*{}*\"cd", term.replace('"', ""));
    let output = Command::new("mdfind")
        .arg("-onlyin")
        .arg(dir)
        .arg(query)
        .stderr(Stdio::null())
        .output();
    if let Ok(o) = output {
        if o.status.success() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                if !line.is_empty() {
                    out.insert(PathBuf::from(line));
                }
            }
        }
    }
    out
}

/// How many fuzzy name matches a search-results tab lists.
const RESULTS_CAP: usize = 2000;

/// The notice when something would be pasted, dropped or created in a
/// search-results tab, which has no folder of its own.
pub(crate) const SEARCH_NOT_A_FOLDER: &str = tn!("Search results aren't a folder: paste or create files in a real folder");

/// All hits for palette query `q`, for a search-results tab: the operator
/// search for content:/kind:/ext:/size:/date: queries, else the index's fuzzy
/// name match (Spotlight until the index is built), up to `RESULTS_CAP`.
pub(crate) fn search_all(q: &str, index: Option<&FileIndex>, frecency: &Frecency, home: &Path) -> Vec<(PathBuf, bool)> {
    let fq = FilterQuery::parse(q);
    if fq.content.is_some() || fq.has_local_filters() {
        return palette_operator_search(&fq, index, home, RESULTS_CAP, &|| true)
            .into_iter()
            .filter_map(|item| match item.action {
                Action::Open(path, is_dir) => Some((path, is_dir)),
                _ => None,
            })
            .collect();
    }
    let hits = match index {
        Some(idx) => idx.search(q, RESULTS_CAP, frecency),
        None => search_filesystem(q),
    };
    hits.into_iter().map(|hit| (hit.path, hit.is_dir)).collect()
}

/// Operator-driven global search for the command palette: content:/kind:/ext:/
/// size:/date: over the home index (or Spotlight for content), returning up to
/// `cap` palette items. Runs off the UI thread.
///
/// Staged to keep metadata I/O bounded: cheap predicates (kind/ext + name)
/// narrow the candidate set first. A size:/date: filter then checks the rest in
/// ranked order, a batch at a time, until `cap` match — a rare size can mean
/// checking them all, so it gives up once `live` says the query has changed.
pub(crate) fn palette_operator_search(
    fq: &FilterQuery,
    index: Option<&FileIndex>,
    home: &Path,
    cap: usize,
    live: &(dyn Fn() -> bool + Sync),
) -> Vec<PaletteItem> {
    // 1. Raw candidates: Spotlight content hits, else the whole name index.
    let mut cands: Vec<(String, PathBuf, bool)> = Vec::new();
    if let Some(term) = &fq.content {
        for p in mdfind_content(home, term).into_iter().take(4000) {
            let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let is_dir = p.is_dir();
            cands.push((name, p, is_dir));
        }
    } else if let Some(idx) = index {
        cands.reserve(idx.entries.len());
        for e in &idx.entries {
            cands.push((e.name(), e.path.clone(), e.is_dir));
        }
    }

    // 2. Cheap filter (kind/ext) + optional name ranking — no disk I/O.
    let has_text = !fq.text.is_empty();
    let mut scored: Vec<(i32, String, PathBuf, bool)> = Vec::new();
    for (name, path, is_dir) in cands {
        if !fq.kinds.is_empty() && !fq.kinds.iter().any(|k| k.matches(&name, is_dir)) {
            continue;
        }
        if !fq.exts.is_empty() {
            let ext = Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_lowercase());
            match ext {
                Some(e) if fq.exts.iter().any(|x| x == &e) => {}
                _ => continue,
            }
        }
        let score = if has_text {
            match find_score(&fq.text, &name) {
                Some(s) => s,
                None => continue,
            }
        } else {
            0
        };
        scored.push((score, name, path, is_dir));
    }

    // 3. Rank.
    if has_text {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.len().cmp(&b.1.len())));
    } else {
        scored.sort_by_cached_key(|e| e.1.to_lowercase());
    }

    // 4. Apply size/date, which needs each file's metadata, best match first.
    let need_meta = fq.size.is_some() || fq.after.is_some() || fq.before.is_some();
    let mut out = Vec::new();
    for batch in scored.chunks(2048) {
        if !live() {
            break;
        }
        let keep: Vec<bool> = batch
            .par_iter()
            .map(|(_, name, path, is_dir)| {
                if !need_meta {
                    return true;
                }
                let md = fs::metadata(path).ok();
                let size = md.as_ref().map(|m| m.len()).unwrap_or(0);
                fq.matches_entry(name, *is_dir, size, md.as_ref().and_then(|m| m.modified().ok()))
            })
            .collect();
        for ((_, name, path, is_dir), _) in batch.iter().zip(keep).filter(|(_, keep)| *keep) {
            out.push(PaletteItem {
                title: name.clone(),
                subtitle: display_path(path),
                action: Action::Open(path.clone(), *is_dir),
                is_dir: *is_dir,
                title_hl: Vec::new(),
                subtitle_hl: Vec::new(),
            });
            if out.len() >= cap {
                return out;
            }
        }
    }
    out
}

pub(crate) fn search_filesystem(query: &str) -> Vec<SearchHit> {
    let mut child = match Command::new("mdfind")
        .arg("-name")
        .arg(query)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return Vec::new(),
    };

    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        return Vec::new();
    };

    // Same ranking as the in-memory index (is_dir unknown pre-stat → false; the
    // exact/prefix/coverage/depth signals still rank "Documents" correctly).
    let q: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    let q_str: String = q.iter().collect();
    let mut scored: Vec<(i32, String, PathBuf)> = Vec::new();
    // Cap how much we read so a broad query can't stall us.
    for line in BufReader::new(stdout).lines().take(4000) {
        let Ok(line) = line else { continue };
        if line.is_empty() {
            continue;
        }
        let path = PathBuf::from(&line);
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if let Some(score) = score_entry(&q, &q_str, &name, &path, false) {
            scored.push((score, name, path));
        }
    }
    let _ = child.kill();
    let _ = child.wait();

    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.truncate(40);
    scored
        .into_iter()
        .map(|(_, name, path)| {
            let is_dir = path.is_dir();
            SearchHit {
                name,
                path,
                is_dir,
                title_hl: Vec::new(),
                subtitle_hl: Vec::new(),
            }
        })
        .collect()
}
