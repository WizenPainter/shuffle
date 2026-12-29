//! Reading folders into entries, sorting them, the Column view cache, and watching
//! folders for changes.

use crate::*;

/// A cheap listing plus the folder signature taken just before it was read.
pub(crate) type Listing = (Option<DirSig>, Vec<Entry>);

/// How long navigating to a folder waits on the UI thread for its cheap
/// listing before painting an empty list and letting it arrive async. Local
/// folders list well inside this (no empty flash); a slow or dead network
/// mount can never stall a frame for longer.
pub(crate) const FAST_LOAD_BUDGET: Duration = Duration::from_millis(12);

/// Most entries a single listing will hold. A folder past this (millions of
/// files dumped by some tool) is cut off rather than allowed to eat memory and
/// stall the stat pass for minutes.
const LISTING_CAP: usize = 500_000;

/// Read a directory's entries with full metadata (one `stat` per entry), sorted
/// directories-first then by natural name. This is the slow path; the UI shows
/// `read_entries_fast` first and swaps this in from the background. The names
/// come from one readdir; the stats then run in parallel on the rayon pool —
/// they dominate on big folders, and on network mounts overlapping them hides
/// the per-request round trip.
/// Mirror of `Prefs::show_hidden` that the background listing threads read.
pub(crate) static SHOW_HIDDEN: AtomicBool = AtomicBool::new(false);

/// Whether a listing should include `name` (dotfiles only when shown).
fn listed_name(name: &std::ffi::OsStr) -> bool {
    SHOW_HIDDEN.load(Ordering::Relaxed) || name.as_encoded_bytes().first() != Some(&b'.')
}

/// Whether the folder `path` is a package: an app, a `.bundle`, a Pages
/// document… anything macOS shows as one file. Packages practically always
/// carry an extension, so folders without one skip the system call.
pub(crate) fn is_package(path: &Path) -> bool {
    use objc2_foundation::{NSNumber, NSURLIsPackageKey};
    if path.extension().is_none() {
        return false;
    }
    // A symlink (e.g. /Applications/Safari.app -> the Safari cryptex) isn't a
    // package itself, so ask about the folder it points to.
    let resolved;
    let path = if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        resolved.as_path()
    } else {
        path
    };
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let mut value = None;
        // SAFETY: NSURLIsPackageKey's value is an NSNumber, checked by the downcast.
        let read = unsafe { url.getResourceValue_forKey_error(&mut value, NSURLIsPackageKey) };
        read.is_ok() && value.and_then(|v| v.downcast::<NSNumber>().ok()).is_some_and(|n| n.boolValue())
    })
}

/// Most files a flat view lists; deeper trees are cut off (and say so).
pub(crate) const FLAT_CAP: usize = 20_000;

/// Flat view: every file below `dir`, named by its path relative to `dir`,
/// up to `cap` files. Hidden folders (unless shown) and app bundles aren't
/// descended into. Returns the entries and whether the cap cut the list short.
pub(crate) fn read_entries_flat(dir: &Path, cap: usize) -> (Vec<Entry>, bool) {
    let mut entries = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for (path, md) in listed_items(&folder) {
            if md.is_dir() {
                pending.extend(flat_view_descends_into(&path).then_some(path));
                continue;
            }
            if entries.len() == cap {
                return (entries, true);
            }
            entries.push(flat_entry(dir, &path, &md));
        }
    }
    sort_default(&mut entries);
    (entries, false)
}

/// The listed children of `folder` with their metadata; unreadable ones are skipped.
fn listed_items(folder: &Path) -> impl Iterator<Item = (PathBuf, fs::Metadata)> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|item| listed_name(&item.file_name()))
        .filter_map(|item| {
            let path = item.path();
            fs::metadata(&path).ok().map(|md| (path, md))
        })
}

/// Packages (apps, .rtfd, …) are files to the user, so flat view doesn't list
/// their insides.
fn flat_view_descends_into(folder: &Path) -> bool {
    !is_package(folder)
}

/// A flat-view row for `path`, named by its path below `root`.
fn flat_entry(root: &Path, path: &Path, md: &fs::Metadata) -> Entry {
    Entry {
        name: path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned(),
        is_dir: false,
        size: md.len(),
        modified: md.modified().ok(),
        created: md.created().ok(),
        loaded: true,
        package: false,
        tag_colors: read_tag_colors(path),
    }
}

pub(crate) fn read_entries(dir: &Path) -> Vec<Entry> {
    let names: Vec<OsString> = match fs::read_dir(dir) {
        Ok(rd) => rd.flatten().map(|e| e.file_name()).filter(|n| listed_name(n)).take(LISTING_CAP).collect(),
        Err(_) => Vec::new(),
    };
    let mut entries: Vec<Entry> = names
        .par_iter()
        .with_min_len(64)
        .map(|n| {
            // One stat, following symlinks: gives is_dir, size, and mtime.
            let md = fs::metadata(dir.join(n)).ok();
            let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
            let package = is_dir && is_package(&dir.join(n));
            Entry {
                name: n.to_string_lossy().into_owned(),
                is_dir: is_dir && !package,
                package,
                size: md.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: md.as_ref().and_then(|m| m.modified().ok()),
                created: md.as_ref().and_then(|m| m.created().ok()),
                loaded: true,
                tag_colors: read_tag_colors(&dir.join(n)),
            }
        })
        .collect();
    sort_default(&mut entries);
    entries
}

/// Read a directory's entries cheaply — names + folder/file from the readdir
/// `d_type`, with **no** per-file `stat` (only symlinks are resolved). This is
/// near-instant even for very large folders; size/dates fill in later.
pub(crate) fn read_entries_fast(dir: &Path) -> Vec<Entry> {
    read_entries_fast_inner(dir, false)
}

/// Like `read_entries_fast`, but also reads Finder tag colors (for Column view).
pub(crate) fn read_entries_fast_tagged(dir: &Path) -> Vec<Entry> {
    read_entries_fast_inner(dir, true)
}

fn read_entries_fast_inner(dir: &Path, with_tags: bool) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    if let Ok(read_dir) = fs::read_dir(dir) {
        for entry in read_dir.flatten().filter(|e| listed_name(&e.file_name())).take(LISTING_CAP) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = match entry.file_type() {
                Ok(t) if t.is_dir() => true,
                // Resolving a symlink needs a stat, but symlinks are rare.
                Ok(t) if t.is_symlink() => entry.path().is_dir(),
                _ => false,
            };
            let package = is_dir && is_package(&entry.path());
            entries.push(Entry {
                name,
                is_dir: is_dir && !package,
                size: 0,
                modified: None,
                created: None,
                loaded: false,
                package,
                tag_colors: if with_tags { read_tag_colors(&entry.path()) } else { Vec::new() },
            });
        }
    }
    sort_default(&mut entries);
    entries
}

/// Finder-style "natural" comparison of two already case-folded names: runs of
/// digits compare by numeric value ("file2" < "file10"); leading zeros only
/// break a tie when the names are otherwise equal ("a01" < "a1", yet
/// "a1b" < "a01c"); everything else compares bytewise (i.e. by code point,
/// since the input is UTF-8 — accents aren't folded, so "é" sorts after "z").
pub(crate) fn natural_compare(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut i, mut j) = (0, 0);
    let mut zeros_tie = Ordering::Equal;
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (na, ea) = take_number(a, i);
            let (nb, eb) = take_number(b, j);
            // Fewer significant digits = smaller number; equal lengths compare
            // digit by digit.
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != Ordering::Equal {
                return ord;
            }
            if zeros_tie == Ordering::Equal {
                zeros_tie = a[i..ea].cmp(&b[j..eb]);
            }
            i = ea;
            j = eb;
        } else {
            if a[i] != b[j] {
                return a[i].cmp(&b[j]);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j)).then(zeros_tie)
}

/// The digit run starting at `start`: (its significant digits — leading zeros
/// stripped — and the index just past the run).
fn take_number(bytes: &[u8], start: usize) -> (&[u8], usize) {
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    let mut sig = start;
    while sig < end && bytes[sig] == b'0' {
        sig += 1;
    }
    (&bytes[sig..end], end)
}

/// Precomputed name sort key: case-folded once (so a sort doesn't re-lowercase
/// on every comparison), ordered naturally, then by the raw name so names that
/// fold the same ("Readme" / "README") still get one deterministic order.
#[derive(PartialEq, Eq)]
pub(crate) struct NatKey {
    folded: String,
    pub(crate) raw: String,
}

impl NatKey {
    pub(crate) fn new(name: &str) -> Self {
        let folded = if name.is_ascii() { name.to_ascii_lowercase() } else { name.to_lowercase() };
        NatKey { folded, raw: name.to_string() }
    }
}

impl Ord for NatKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        natural_compare(self.folded.as_bytes(), other.folded.as_bytes()).then_with(|| self.raw.cmp(&other.raw))
    }
}

impl PartialOrd for NatKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The default ordering (folders first, then natural name). Uses
/// `sort_by_cached_key` so each key is built once, not on every compare.
pub(crate) fn sort_default(entries: &mut [Entry]) {
    entries.sort_by_cached_key(|e| (!e.is_dir, NatKey::new(&e.name)));
}

thread_local! {
    /// Cache of directory listings for Column view, so it isn't re-read from
    /// disk on every frame: dir → (listing, stale). A stale listing is still
    /// shown while a background read refreshes it (no empty-column flash).
    static COL_ENTRIES: RefCell<HashMap<PathBuf, (Vec<Entry>, bool)>> = RefCell::new(HashMap::new());
    /// Folders with a background column read in flight (one read per folder).
    static COL_PENDING: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    /// In-flight folders that changed again mid-read: their result is stored
    /// still-stale so the next frame reads once more.
    static COL_REDIRTY: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
}

/// How many folder listings Column view keeps cached.
const COL_CACHE_CAP: usize = 64;

/// Directory listing for a column (cached; default sort). Never touches the
/// disk on the calling (UI) thread: a miss, or a listing marked stale by a
/// refresh or the watcher, kicks off one background read for that folder and
/// repaints when it lands. Meanwhile the old listing (or an empty column) shows.
pub(crate) fn column_entries(dir: &Path, cx: &Context<Shuffle>) -> Vec<Entry> {
    let (hit, stale) = COL_ENTRIES.with(|c| match c.borrow().get(dir) {
        Some((v, stale)) => (Some(v.clone()), *stale),
        None => (None, true),
    });
    if stale && COL_PENDING.with(|p| p.borrow_mut().insert(dir.to_path_buf())) {
        let dir = dir.to_path_buf();
        let detailed = hit.as_ref().is_some_and(|v| v.iter().any(|e| e.loaded));
        cx.spawn(async move |this, cx| {
            let d = dir.clone();
            // Columns only show name + icon + tag dots, so the cheap (no-stat)
            // read is enough, unless a filter asked for sizes and dates.
            let v = cx.background_spawn(async move { if detailed { read_entries(&d) } else { read_entries_fast_tagged(&d) } }).await;
            COL_PENDING.with(|p| p.borrow_mut().remove(&dir));
            let opened = dir.clone();
            let stale = COL_REDIRTY.with(|r| r.borrow_mut().remove(&dir));
            store_column_listing(dir, v, stale);
            let _ = this.update(cx, |this, cx| {
                this.note_folder_opened(&opened, cx);
                cx.notify();
            });
        })
        .detach();
    }
    hit.unwrap_or_default()
}

/// The cached listing of a column's folder (empty until it has been shown).
pub(crate) fn cached_column(dir: &Path) -> Vec<Entry> {
    COL_ENTRIES.with(|c| c.borrow().get(dir).map(|(v, _)| v.clone()).unwrap_or_default())
}

/// Fill in the sizes and dates of a column's cached listing, in the background.
pub(crate) fn load_column_details(dir: PathBuf, cx: &Context<Shuffle>) {
    if cached_column(&dir).iter().all(|e| e.loaded) {
        return;
    }
    cx.spawn(async move |this, cx| {
        let d = dir.clone();
        let v = cx.background_spawn(async move { read_entries(&d) }).await;
        store_column_listing(dir, v, false);
        let _ = this.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

fn store_column_listing(dir: PathBuf, v: Vec<Entry>, stale: bool) {
    COL_ENTRIES.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= COL_CACHE_CAP && !c.contains_key(&dir) {
            // Shed stale listings first; if that's not enough, start over.
            c.retain(|_, (_, s)| !*s);
            if c.len() >= COL_CACHE_CAP {
                c.clear();
            }
        }
        c.insert(dir, (v, stale));
    });
}

/// Mark every cached column listing stale: each is re-read in the background
/// the next time it's shown, and keeps showing until then.
pub(crate) fn clear_column_cache() {
    COL_ENTRIES.with(|c| {
        for (_, s) in c.borrow_mut().values_mut() {
            *s = true;
        }
    });
    COL_PENDING.with(|p| COL_REDIRTY.with(|r| r.borrow_mut().extend(p.borrow().iter().cloned())));
}

/// Mark one folder's cached column listing stale so the next frame re-reads it.
pub(crate) fn forget_column_listing(dir: &Path) {
    COL_ENTRIES.with(|c| {
        if let Some((_, s)) = c.borrow_mut().get_mut(dir) {
            *s = true;
        }
    });
    if COL_PENDING.with(|p| p.borrow().contains(dir)) {
        COL_REDIRTY.with(|r| r.borrow_mut().insert(dir.to_path_buf()));
    }
}

/// What the folder watcher compares to spot outside changes. The folder's
/// mtime covers local disks (any create/delete/rename bumps it); cloud stores
/// (Dropbox, OneDrive, iCloud…) add files without touching it, so for those a
/// hash of the entry names is folded in too. `None` if the folder can't be
/// stat'd (gone, or no permission).
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct DirSig {
    pub(crate) mtime: Option<SystemTime>,
    pub(crate) names: u64,
}

pub(crate) fn dir_sig(dir: &Path) -> Option<DirSig> {
    use std::hash::{Hash, Hasher};
    let mtime = fs::metadata(dir).ok()?.modified().ok();
    let mut names = 0u64;
    if cloud_kind(dir).is_some() {
        if let Ok(rd) = fs::read_dir(dir) {
            // Order-independent: sum of per-name hashes, plus the count.
            for e in rd.flatten() {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                e.file_name().hash(&mut h);
                names = names.wrapping_add(h.finish()).wrapping_add(1);
            }
        }
    }
    Some(DirSig { mtime, names })
}

/// How long the folder watcher gathers FSEvents before handing them over as
/// one batch: a big copy or an unzip produces thousands of events, but the UI
/// should re-list each affected folder once.
const WATCH_COALESCE: Duration = Duration::from_millis(100);

/// One coalesced batch of filesystem changes for the UI.
#[derive(Default, Debug)]
pub(crate) struct FsBatch {
    /// Watched folders (as the panes name them) whose contents changed.
    pub(crate) dirs: HashSet<PathBuf>,
    /// The changed paths themselves, for cache invalidation.
    pub(crate) paths: Vec<PathBuf>,
}

pub(crate) enum WatchMsg {
    /// Replace the watched set with these folders.
    Set(Vec<PathBuf>),
    Event(notify::Result<notify::Event>),
}

/// Live folder watching through FSEvents (the `notify` crate), so a new
/// download, an in-place write that grows a file, or a delete from another app
/// shows up within ~100 ms. Each shown folder is watched non-recursively; a
/// dedicated thread owns the watcher (re-targeting restarts the FSEvents
/// stream — kept off the UI thread), coalesces events, and sends batches over
/// a channel that an async task on the main thread drains.
///
/// Network mounts aren't watched (FSEvents only sees changes made from this
/// Mac); they, cloud folders, and anything that failed to watch stay on the
/// 1 s signature poller. `covered` is the set the poller can skip.
pub(crate) struct FolderWatcher {
    pub(crate) tx: std::sync::mpsc::Sender<WatchMsg>,
    pub(crate) covered: Arc<Mutex<HashSet<PathBuf>>>,
}

impl FolderWatcher {
    pub(crate) fn spawn(out: futures::channel::mpsc::UnboundedSender<FsBatch>) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        let events = tx.clone();
        let watcher = notify::recommended_watcher(move |res| {
            let _ = events.send(WatchMsg::Event(res));
        })
        .ok()?;
        let covered: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
        let cov = covered.clone();
        std::thread::Builder::new()
            .name("folder-watch".into())
            .spawn(move || watch_loop(watcher, rx, out, cov))
            .ok()?;
        Some(FolderWatcher { tx, covered })
    }

    pub(crate) fn set(&self, dirs: Vec<PathBuf>) {
        let _ = self.tx.send(WatchMsg::Set(dirs));
    }
}

/// The watcher thread: apply re-targets, fold events into batches, and flush
/// each batch [`WATCH_COALESCE`] after its first event.
fn watch_loop(
    mut watcher: notify::RecommendedWatcher,
    rx: std::sync::mpsc::Receiver<WatchMsg>,
    out: futures::channel::mpsc::UnboundedSender<FsBatch>,
    covered: Arc<Mutex<HashSet<PathBuf>>>,
) {
    use std::sync::mpsc::RecvTimeoutError;
    // Shown folder → the canonical path it's watched under. FSEvents reports
    // real paths (`/tmp/x` arrives as `/private/tmp/x`), so events are matched
    // against the canonical side.
    let mut watched: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut batch: Option<(Instant, FsBatch)> = None;
    loop {
        // Flush first, so a constant event stream can't starve the deadline.
        if batch.as_ref().is_some_and(|(t0, _)| t0.elapsed() >= WATCH_COALESCE) {
            let (_, b) = batch.take().unwrap();
            if out.unbounded_send(b).is_err() {
                return; // UI is gone
            }
        }
        let msg = match &batch {
            Some((t0, _)) => match rx.recv_timeout(WATCH_COALESCE.saturating_sub(t0.elapsed())) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => return,
            },
        };
        match msg {
            WatchMsg::Set(dirs) => retarget_watches(&mut watcher, &mut watched, dirs, &covered),
            WatchMsg::Event(Ok(ev)) => {
                if matches!(ev.kind, notify::EventKind::Access(_)) {
                    continue;
                }
                for p in ev.paths {
                    // Finder's view-settings droppings aren't worth a re-list.
                    if p.file_name().is_some_and(|n| n == ".DS_Store") {
                        continue;
                    }
                    let parent = p.parent();
                    let hits: Vec<PathBuf> = watched
                        .iter()
                        .filter(|(_, canon)| Some(canon.as_path()) == parent || **canon == p)
                        .map(|(shown, _)| shown.clone())
                        .collect();
                    if hits.is_empty() {
                        continue;
                    }
                    let (_, b) = batch.get_or_insert_with(|| (Instant::now(), FsBatch::default()));
                    b.dirs.extend(hits);
                    b.paths.push(p);
                }
            }
            WatchMsg::Event(Err(_)) => {}
        }
    }
}

/// Point the watcher at exactly `dirs` (one FSEvents stream restart, and only
/// if something changed).
fn retarget_watches(
    watcher: &mut notify::RecommendedWatcher,
    watched: &mut HashMap<PathBuf, PathBuf>,
    dirs: Vec<PathBuf>,
    covered: &Mutex<HashSet<PathBuf>>,
) {
    use notify::Watcher;
    let want: HashSet<PathBuf> = dirs.into_iter().collect();
    let gone: Vec<PathBuf> = watched.keys().filter(|d| !want.contains(*d)).cloned().collect();
    let new: Vec<PathBuf> = want.iter().filter(|d| !watched.contains_key(*d)).cloned().collect();
    if gone.is_empty() && new.is_empty() {
        return;
    }
    let mut cov = covered.lock().unwrap();
    let mut paths = watcher.paths_mut();
    for d in gone {
        cov.remove(&d);
        if let Some(canon) = watched.remove(&d) {
            // Two panes can show one folder under different spellings.
            if !watched.values().any(|c| *c == canon) {
                let _ = paths.remove(&canon);
            }
        }
    }
    for d in new {
        if is_network_path(&d) {
            continue;
        }
        let Ok(canon) = d.canonicalize() else { continue };
        let already = watched.values().any(|c| *c == canon);
        if already || paths.add(&canon, notify::RecursiveMode::NonRecursive).is_ok() {
            // Cloud folders also keep polling: providers can add files
            // without any event we'd see.
            if cloud_kind(&d).is_none() {
                cov.insert(d.clone());
            }
            watched.insert(d, canon);
        }
    }
    // Errors only when nothing is left to watch.
    let _ = paths.commit();
}

/// Whether `dir` lives on a network mount (SMB/AFP/NFS/WebDAV…). Only
/// `/Volumes`, `/Network` and `/net` can hold one, so other paths skip the
/// `statfs`; a mount we can't `statfs` is treated as network (i.e. polled).
fn is_network_path(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    if !["/Volumes/", "/Network/", "/net/"].iter().any(|r| dir.starts_with(r)) {
        return false;
    }
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return true;
    };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return true;
    }
    st.f_flags & libc::MNT_LOCAL as u32 == 0
}

/// Sort a directory listing in place by the given criterion/direction. Keys
/// are built once per item (`sort_by_cached_key`), which matters for large
/// folders. Every criterion tie-breaks on the natural name — always A→Z, even
/// when the primary order is descending — so items with equal dates/sizes/kinds
/// keep one stable order across reloads instead of following readdir order.
pub(crate) fn sort_entries(entries: &mut [Entry], key: SortKey, asc: bool) {
    use std::cmp::Reverse;
    fn by<K: Ord>(entries: &mut [Entry], asc: bool, primary: impl Fn(&Entry) -> K) {
        if asc {
            entries.sort_by_cached_key(|e| (primary(e), NatKey::new(&e.name)));
        } else {
            entries.sort_by_cached_key(|e| (Reverse(primary(e)), NatKey::new(&e.name)));
        }
    }
    match key {
        SortKey::None => sort_default(entries),
        SortKey::Name if asc => entries.sort_by_cached_key(|e| NatKey::new(&e.name)),
        SortKey::Name => entries.sort_by_cached_key(|e| Reverse(NatKey::new(&e.name))),
        SortKey::Kind => by(entries, asc, |e| kind_label(&e.name, e.is_dir).to_lowercase()),
        SortKey::Modified => by(entries, asc, |e| e.modified),
        SortKey::Created => by(entries, asc, |e| e.created),
        SortKey::Size => by(entries, asc, |e| e.size),
        SortKey::Folder => by(entries, asc, |e| NatKey::new(entry_folder(&e.name))),
    }
}

/// List entries for search hits, each named by its path below `/`, with size
/// and dates read now. Hits that no longer exist (a stale index) are dropped.
pub(crate) fn search_result_entries(hits: &[(PathBuf, bool)]) -> Vec<Entry> {
    hits.iter()
        .filter_map(|(path, is_dir)| {
            let name = path.strip_prefix("/").ok()?.to_string_lossy().into_owned();
            let md = fs::metadata(path).ok()?;
            Some(Entry {
                name,
                is_dir: *is_dir,
                size: md.len(),
                modified: md.modified().ok(),
                created: md.created().ok(),
                loaded: true,
                package: *is_dir && is_package(path),
                tag_colors: read_tag_colors(path),
            })
        })
        .collect()
}

/// The folder part of an entry name that is a relative path ("a/b/c.txt" →
/// "a/b"; "" for a plain name).
pub(crate) fn entry_folder(name: &str) -> &str {
    name.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// The file-name part of an entry name that is a relative path.
pub(crate) fn entry_file_name(name: &str) -> &str {
    name.rsplit_once('/').map_or(name, |(_, file)| file)
}

/// Sort entries whose names are relative paths by their file name (then path).
pub(crate) fn sort_by_file_name(entries: &mut [Entry], asc: bool) {
    use std::cmp::Reverse;
    if asc {
        entries.sort_by_cached_key(|e| (NatKey::new(entry_file_name(&e.name)), NatKey::new(&e.name)));
    } else {
        entries.sort_by_cached_key(|e| Reverse((NatKey::new(entry_file_name(&e.name)), NatKey::new(&e.name))));
    }
}

/// Where a tab's selection anchor should land after its folder is re-listed.
#[derive(Debug, PartialEq)]
pub(crate) enum AnchorFallback {
    /// Still there (or not something we can place): leave it alone.
    Keep,
    /// It vanished: move to this index of the *previous* listing.
    Move(usize),
    /// It vanished and nothing near it survived.
    Clear,
}

/// Pick the anchor's fate after a reload (pure, so it's testable). `old` is the
/// previous listing in display order and `exists` says whether a name is in the
/// new one. A vanished anchor falls back to the nearest surviving row *before*
/// it — so deleting with the keyboard walks up the list — else the nearest one
/// after it.
pub(crate) fn fallback_anchor(old: &[String], anchor: &str, exists: impl Fn(&str) -> bool) -> AnchorFallback {
    if exists(anchor) {
        return AnchorFallback::Keep;
    }
    let Some(at) = old.iter().position(|n| n == anchor) else {
        return AnchorFallback::Keep;
    };
    let before = (0..at).rev().find(|&i| exists(&old[i]));
    match before.or_else(|| (at + 1..old.len()).find(|&i| exists(&old[i]))) {
        Some(i) => AnchorFallback::Move(i),
        None => AnchorFallback::Clear,
    }
}
