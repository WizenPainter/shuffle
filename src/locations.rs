//! Drives and cloud folders for the sidebar, and cached facts about paths: folder
//! sizes, free space, file info, whether a folder exists.

use crate::*;

/// Snapshot of the sidebar's cloud + volume scans, refreshed off-thread.
static SIDEBAR_SCAN: OnceLock<Mutex<Option<SidebarScan>>> = OnceLock::new();
static SIDEBAR_SCANNING: AtomicBool = AtomicBool::new(false);
pub(crate) type SidebarScan = (Instant, SidebarLocations);

/// What the sidebar lists besides fixed folders: cloud providers, local drives
/// (internal and USB) and network shares, each as (label, mount path).
#[derive(Clone)]
pub(crate) struct SidebarLocations {
    pub(crate) cloud: Vec<(String, PathBuf)>,
    pub(crate) devices: Vec<(String, PathBuf)>,
    pub(crate) shares: Vec<(String, PathBuf)>,
}

impl SidebarLocations {
    /// Scan now. Blocking (a stale network mount can stall it).
    pub(crate) fn scan() -> Self {
        let (devices, shares) = split_local_volumes(mounted_volumes(), is_local_volume);
        SidebarLocations { cloud: cloud_locations(), devices, shares }
    }
}

/// Split mounted volumes into local drives and network shares, keeping order.
pub(crate) fn split_local_volumes(
    volumes: Vec<(String, PathBuf)>,
    is_local: impl Fn(&Path) -> bool,
) -> (Vec<(String, PathBuf)>, Vec<(String, PathBuf)>) {
    volumes.into_iter().partition(|(_, path)| is_local(path))
}

/// Whether a mount point lives on a local disk (internal, USB, disk image)
/// rather than a network share. A path that can't be stat'd is not local.
pub(crate) fn is_local_volume(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_path is NUL-terminated and outlives the call; stat is a
    // zeroed, writable statfs that the call fills in.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } == 0;
    ok && stat.f_flags & libc::MNT_LOCAL as u32 != 0
}

/// The boot disk ("Macintosh HD", `/`) as a sidebar row: label, icon key, path.
pub(crate) fn boot_disk_location() -> (String, String, PathBuf) {
    (path_label(Path::new("/")), fav_key("computer"), PathBuf::from("/"))
}

/// The sidebar's cloud providers + mounted volumes, from a short-lived cache.
/// `render` calls this every frame; the actual `read_dir`/`stat` walk (which
/// can block for seconds on a stale network mount) runs at most every couple of
/// seconds, on a background thread. The very first call scans synchronously so
/// the sidebar is complete on first paint.
pub(crate) fn sidebar_locations() -> SidebarLocations {
    const TTL: Duration = Duration::from_secs(2);
    let cell = SIDEBAR_SCAN.get_or_init(|| Mutex::new(None));
    let cached = cell.lock().unwrap().clone();
    match cached {
        Some((at, locations)) => {
            if at.elapsed() > TTL && !SIDEBAR_SCANNING.swap(true, Ordering::SeqCst) {
                std::thread::spawn(|| {
                    let fresh = (Instant::now(), SidebarLocations::scan());
                    *SIDEBAR_SCAN.get().unwrap().lock().unwrap() = Some(fresh);
                    SIDEBAR_SCANNING.store(false, Ordering::SeqCst);
                });
            }
            locations
        }
        None => {
            let locations = SidebarLocations::scan();
            *cell.lock().unwrap() = Some((Instant::now(), locations.clone()));
            locations
        }
    }
}

/// Rescan cloud locations and volumes and store them for the sidebar. Blocking
/// (a stale network mount can stall it), so call it off the main thread.
pub(crate) fn rescan_sidebar_now() {
    let fresh = (Instant::now(), SidebarLocations::scan());
    *SIDEBAR_SCAN.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(fresh);
}

/// List a folder's visible subdirectories (sorted case-insensitively) plus its
/// current mtime. Used by the waterfall sidebar tree; runs off the main thread
/// (may block on I/O). The mtime lets the watcher detect outside changes.
pub(crate) fn read_subdirs(dir: &Path) -> (Vec<PathBuf>, Option<SystemTime>) {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let is_dir = match e.file_type() {
                Ok(ft) if ft.is_dir() => true,
                Ok(ft) if ft.is_symlink() => p.is_dir(),
                _ => false,
            };
            let hidden = p
                .file_name()
                .map(|n| n.to_string_lossy().starts_with('.'))
                .unwrap_or(false);
            if is_dir && !hidden {
                out.push(p);
            }
        }
    }
    out.sort_by_cached_key(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    let mtime = fs::metadata(dir).ok().and_then(|m| m.modified().ok());
    (out, mtime)
}

/// A size-capped map with least-recently-used eviction. Once over `cap` it
/// drops the oldest quarter in one go, so eviction stays amortized O(1).
pub(crate) struct Lru<K, V> {
    pub(crate) map: HashMap<K, (V, u64)>,
    pub(crate) tick: u64,
    pub(crate) cap: usize,
}

impl<K: std::hash::Hash + Eq, V> Lru<K, V> {
    pub(crate) fn new(cap: usize) -> Self {
        Lru { map: HashMap::new(), tick: 0, cap: cap.max(4) }
    }

    pub(crate) fn get<Q>(&mut self, k: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(k).map(|(v, t)| {
            *t = tick;
            &*v
        })
    }

    pub(crate) fn insert(&mut self, k: K, v: V) {
        self.tick += 1;
        self.map.insert(k, (v, self.tick));
        if self.map.len() > self.cap {
            let mut ticks: Vec<u64> = self.map.values().map(|(_, t)| *t).collect();
            let cut = self.map.len() / 4;
            let (_, &mut nth, _) = ticks.select_nth_unstable(cut);
            self.map.retain(|_, (_, t)| *t > nth);
        }
    }

    pub(crate) fn remove<Q>(&mut self, k: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.map.remove(k).map(|(v, _)| v)
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

/// A file's identity for cache validation: size + mtime from one `stat`
/// (following symlinks, like the listing). Anything cached against a stale
/// fingerprint is dropped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Fingerprint {
    pub(crate) size: u64,
    pub(crate) mtime: Option<SystemTime>,
}

pub(crate) fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let m = fs::metadata(path).ok()?;
    Some(Fingerprint { size: m.len(), mtime: m.modified().ok() })
}

impl Entry {
    pub(crate) fn fingerprint(&self) -> Fingerprint {
        Fingerprint { size: self.size, mtime: self.modified }
    }
}

/// Recursively-summed folder sizes for List view, computed off-thread and
/// cached (a folder can hold millions of files; we never walk on the render
/// thread). `u64::MAX` is a sentinel: the folder blew past the entry cap, so we
/// show "--" rather than a wrong number. Each total is stored with the folder's
/// mtime at the time of the walk: a re-listing that shows a newer mtime (a
/// child added/removed) or a watcher event inside it drops the total.
static FOLDER_SIZE: OnceLock<Mutex<Lru<PathBuf, (Option<SystemTime>, u64)>>> = OnceLock::new();
pub(crate) static FOLDER_SIZE_PENDING: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
/// Stop summing a folder past this many entries (bounds cost on huge trees like
/// `/` or a home with node_modules); such folders show "--".
const FOLDER_SIZE_CAP: usize = 400_000;
/// How many folder totals are kept.
const FOLDER_SIZE_CACHE_CAP: usize = 4096;

fn folder_sizes() -> std::sync::MutexGuard<'static, Lru<PathBuf, (Option<SystemTime>, u64)>> {
    FOLDER_SIZE.get_or_init(|| Mutex::new(Lru::new(FOLDER_SIZE_CACHE_CAP))).lock().unwrap()
}

/// Drive space per possible drive root, with when it was read; None for a
/// path that turned out not to be a mount point.
static VOLUME_SPACE: OnceLock<Mutex<HashMap<PathBuf, (Instant, Option<VolumeSpace>)>>> = OnceLock::new();
pub(crate) static VOLUME_SPACE_PENDING: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
/// How long a drive's free space is shown before it is read again.
const VOLUME_SPACE_TTL: Duration = Duration::from_secs(5);

fn volume_spaces() -> std::sync::MutexGuard<'static, HashMap<PathBuf, (Instant, Option<VolumeSpace>)>> {
    VOLUME_SPACE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
}

/// The last space read for `path`: outer None if never read, inner None if
/// it is not a mount point.
pub(crate) fn volume_space_lookup(path: &Path) -> Option<Option<VolumeSpace>> {
    volume_spaces().get(path).map(|(_, space)| *space)
}

pub(crate) fn volume_space_is_fresh(path: &Path) -> bool {
    volume_spaces().get(path).is_some_and(|(read_at, _)| read_at.elapsed() < VOLUME_SPACE_TTL)
}

pub(crate) fn volume_space_store(path: PathBuf, space: Option<VolumeSpace>) {
    volume_spaces().insert(path, (Instant::now(), space));
}

/// Free and total bytes of a drive.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VolumeSpace {
    pub(crate) available: u64,
    pub(crate) total: u64,
}

/// Whether `path` could be a drive's root: `/` or an entry of `/Volumes`.
/// No I/O, so it can gate the `statfs` that confirms it.
pub(crate) fn may_be_volume_root(path: &Path) -> bool {
    path == Path::new("/") || path.parent() == Some(Path::new("/Volumes"))
}

/// The drive's space if `path` is where it is mounted (a `/Volumes` link to
/// the boot disk counts), else None. Blocking: call it off the main thread.
pub(crate) fn volume_space_at_mount(path: &Path) -> Option<VolumeSpace> {
    use std::os::unix::ffi::OsStrExt;
    let stat = file_system_stats(path)?;
    // SAFETY: statfs fills f_mntonname with a NUL-terminated path.
    let mount = unsafe { std::ffi::CStr::from_ptr(stat.f_mntonname.as_ptr()) };
    let is_mount_point = fs::canonicalize(path).ok()? == Path::new(std::ffi::OsStr::from_bytes(mount.to_bytes()));
    is_mount_point.then(|| {
        let block = u64::from(stat.f_bsize);
        VolumeSpace { available: stat.f_bavail * block, total: stat.f_blocks * block }
    })
}

/// `statfs` for the file system holding `path`; None if it can't be stat'd.
fn file_system_stats(path: &Path) -> Option<libc::statfs> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: c_path is NUL-terminated and outlives the call; stat is a
    // zeroed, writable statfs that the call fills in.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } == 0).then_some(stat)
}

pub(crate) fn folder_size_lookup(path: &Path) -> Option<u64> {
    folder_sizes().get(path).map(|(_, size)| *size)
}

pub(crate) fn folder_size_store(dir: PathBuf, mtime: Option<SystemTime>, size: u64) {
    folder_sizes().insert(dir, (mtime, size));
}

/// Something changed at `path`: every cached folder total that includes it
/// (each ancestor) is now wrong.
fn forget_folder_sizes_above(path: &Path) {
    let mut sizes = folder_sizes();
    for a in path.ancestors() {
        sizes.remove(a);
    }
}

thread_local! {
    /// Fingerprint + last-use tick for each `INFO_CACHE` entry, so a reload
    /// can drop info for files that changed and the cache stays bounded.
    static INFO_META: RefCell<Lru<PathBuf, Option<Fingerprint>>> = RefCell::new(Lru::new(INFO_CACHE_CAP));
}

/// How many files' gathered info is kept.
const INFO_CACHE_CAP: usize = 1024;

/// Cache gathered info for `path`, stamped with its fingerprint. Info evicted
/// from the bounded metadata map is dropped from `INFO_CACHE` too.
pub(crate) fn info_cache_insert(path: PathBuf, info: FileInfo, fp: Option<Fingerprint>) {
    INFO_META.with(|m| {
        let mut m = m.borrow_mut();
        m.insert(path.clone(), fp);
        INFO_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            c.insert(path, info);
            if c.len() > m.len() {
                c.retain(|k, _| m.map.contains_key(k));
            }
        });
    });
}

fn info_cache_forget(path: &Path) {
    INFO_META.with(|m| m.borrow_mut().remove(path));
    INFO_CACHE.with(|c| c.borrow_mut().remove(path));
}

/// A fresh stat'd listing of `dir` arrived: drop cached folder totals and file
/// info whose fingerprint no longer matches what's on disk. Walks the (small,
/// bounded) caches rather than the listing, so a 100k-entry folder costs no
/// more than an empty one when nothing in it is cached.
pub(crate) fn validate_listing_caches(dir: &Path, entries: &[Entry]) {
    let in_dir = |p: &Path| p.parent() == Some(dir);
    let name_of = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let stale_sizes: Vec<(PathBuf, String, Option<SystemTime>)> = folder_sizes()
        .map
        .iter()
        .filter(|(p, _)| in_dir(p))
        .filter_map(|(p, ((m, _), _))| Some((p.clone(), name_of(p)?, *m)))
        .collect();
    let stale_info: Vec<(PathBuf, String, Option<Fingerprint>)> = INFO_META.with(|m| {
        m.borrow()
            .map
            .iter()
            .filter(|(p, _)| in_dir(p))
            .filter_map(|(p, (fp, _))| Some((p.clone(), name_of(p)?, *fp)))
            .collect()
    });
    if stale_sizes.is_empty() && stale_info.is_empty() {
        return;
    }
    let by_name: HashMap<&str, &Entry> = entries.iter().map(|e| (e.name.as_str(), e)).collect();
    let mut sizes = folder_sizes();
    for (p, name, mtime) in stale_sizes {
        if by_name.get(name.as_str()).map(|e| e.modified) != Some(mtime) {
            sizes.remove(&p);
        }
    }
    drop(sizes);
    for (p, name, fp) in stale_info {
        if by_name.get(name.as_str()).map(|e| e.fingerprint()) != fp {
            info_cache_forget(&p);
        }
    }
}

/// The watcher saw a change at `path`: drop everything cached about it (and
/// about the folders whose totals/counts include it).
pub(crate) fn invalidate_path_caches(path: &Path) {
    forget_folder_sizes_above(path);
    info_cache_forget(path);
    if let Some(parent) = path.parent() {
        info_cache_forget(parent);
    }
    if let Some(m) = DATALESS_STAT.get() {
        m.lock().unwrap().remove(path);
    }
}

/// Total bytes of all files under `dir` (jwalk, parallel, symlinks not
/// followed). Returns `u64::MAX` if the tree exceeds [`FOLDER_SIZE_CAP`].
pub(crate) fn dir_total_size(dir: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut count: usize = 0;
    for entry in jwalk::WalkDir::new(dir).skip_hidden(false) {
        count += 1;
        if count > FOLDER_SIZE_CAP {
            return u64::MAX;
        }
        if let Ok(e) = entry {
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    total += m.len();
                }
            }
        }
    }
    total
}

/// `stat` results for sidebar rows (bookmarks, group members, favorites),
/// cached so `render` never touches the filesystem per frame — a single dead
/// network bookmark would otherwise freeze every repaint. Stale entries are
/// re-checked on a background thread.
static DIR_STAT: OnceLock<Mutex<HashMap<PathBuf, (bool, Instant)>>> = OnceLock::new();
static DIR_STAT_SCANNING: AtomicBool = AtomicBool::new(false);

pub(crate) fn cached_is_dir(path: &Path) -> bool {
    const TTL: Duration = Duration::from_secs(3);
    let map = DIR_STAT.get_or_init(|| Mutex::new(HashMap::new()));
    let hit = map.lock().unwrap().get(path).copied();
    match hit {
        Some((v, at)) => {
            if at.elapsed() > TTL && !DIR_STAT_SCANNING.swap(true, Ordering::SeqCst) {
                std::thread::spawn(|| {
                    let map = DIR_STAT.get().unwrap();
                    let stale: Vec<PathBuf> = {
                        let m = map.lock().unwrap();
                        m.iter()
                            .filter(|(_, (_, at))| at.elapsed() > TTL)
                            .map(|(p, _)| p.clone())
                            .collect()
                    };
                    for p in stale {
                        let v = p.is_dir(); // may block; we're off-thread
                        map.lock().unwrap().insert(p, (v, Instant::now()));
                    }
                    DIR_STAT_SCANNING.store(false, Ordering::SeqCst);
                });
            }
            v
        }
        None => {
            // First sighting (startup / newly added): one synchronous stat so
            // the answer is correct immediately.
            let v = path.is_dir();
            map.lock().unwrap().insert(path.to_path_buf(), (v, Instant::now()));
            v
        }
    }
}

/// Cloud-storage locations macOS syncs to disk: iCloud Drive plus every
/// provider under `~/Library/CloudStorage` (Dropbox, Google Drive, OneDrive,
/// Box, …), and a legacy `~/Dropbox` if present. Returns `(label, path)`.
fn cloud_locations() -> Vec<(String, PathBuf)> {
    let home = home_dir();
    let mut out: Vec<(String, PathBuf)> = Vec::new();

    let icloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
    if icloud.is_dir() {
        out.push(("iCloud Drive".to_string(), icloud));
    }

    let cs = home.join("Library/CloudStorage");
    if let Ok(rd) = fs::read_dir(&cs) {
        let mut providers: Vec<(String, PathBuf)> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .map(|p| {
                let raw = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                (pretty_cloud_name(&raw), p)
            })
            .collect();
        providers.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        out.extend(providers);
    }

    // Legacy Dropbox install (pre-CloudStorage) at ~/Dropbox.
    let legacy_dropbox = home.join("Dropbox");
    if legacy_dropbox.is_dir() && !out.iter().any(|(l, _)| l == "Dropbox") {
        out.push(("Dropbox".to_string(), legacy_dropbox));
    }

    out
}

/// Turn a raw CloudStorage folder name ("GoogleDrive-me@x.com", "OneDrive-Personal")
/// into a friendly label ("Google Drive", "OneDrive").
pub(crate) fn pretty_cloud_name(raw: &str) -> String {
    let base = raw.split('-').next().unwrap_or(raw).trim();
    match base {
        "GoogleDrive" => "Google Drive".to_string(),
        "" => raw.to_string(),
        other => other.to_string(),
    }
}

/// Mounted volumes under `/Volumes` (external drives + network shares),
/// excluding the boot volume. Returns `(label, path)`.
fn mounted_volumes() -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    // Mount points flagged `nobrowse` (installer DMGs, simulator runtimes, …)
    // are hidden from Finder's sidebar; hide them here too.
    let hidden = nobrowse_mounts();
    if let Ok(rd) = fs::read_dir("/Volumes") {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            // Skip the boot volume (a /Volumes entry that resolves to "/").
            if fs::canonicalize(&p).map(|t| t == Path::new("/")).unwrap_or(false) {
                continue;
            }
            // Skip nobrowse mounts (and their resolved targets).
            let resolved = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if hidden.contains(&p) || hidden.contains(&resolved) {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            out.push((name, p));
        }
    }
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    out
}

/// The set of currently-mounted paths flagged `nobrowse` (per `mount`), which
/// macOS hides from Finder — mounted installer disk images, OS simulator
/// runtimes, cryptex mounts, and the like.
fn nobrowse_mounts() -> HashSet<PathBuf> {
    let mut set = HashSet::new();
    if let Ok(out) = Command::new("/sbin/mount").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                // Format: "<dev> on <mount point> (<fstype>, <flags…>)".
                let Some(on) = line.find(" on ") else { continue };
                let rest = &line[on + 4..];
                let Some(paren) = rest.rfind(" (") else { continue };
                let mount_point = &rest[..paren];
                let flags = &rest[paren + 2..];
                if flags.contains("nobrowse") {
                    set.insert(PathBuf::from(mount_point));
                }
            }
        }
    }
    set
}

/// Paths whose real macOS icon should be cached for the sidebar (cloud
/// providers + mounted volumes). These are dynamic, so their icons are keyed by
/// the path string and (re)built by [`ensure_dynamic_sidebar_icons`].
fn dynamic_sidebar_paths() -> Vec<PathBuf> {
    // From the sidebar's background scan: looking at the volumes here would make
    // the main thread wait for a network share that stopped answering.
    let found = sidebar_locations();
    let mut v: Vec<PathBuf> =
        found.cloud.into_iter().chain(found.devices).chain(found.shares).map(|(_, p)| p).collect();
    // The standard Favorites have their icons from `ensure_sidebar_icons`.
    v.extend(sidebar_favorites().into_iter().filter(|f| f.icon_key() == f.id).map(|f| f.path));
    v
}

/// Build the real macOS icons for the currently-mounted volumes, synced cloud
/// folders and Finder favorites, keyed by path. Cheap (icon_tiff is a few ms) and main-thread,
/// so it's safe to call on navigation / startup — never from render.
pub(crate) fn ensure_dynamic_sidebar_icons() {
    for p in dynamic_sidebar_paths() {
        let key = p.to_string_lossy().into_owned();
        if ICON_CACHE.with(|c| c.borrow().contains_key(&key)) {
            continue;
        }
        let icon = build_macos_icon(&p);
        ICON_CACHE.with(|c| {
            c.borrow_mut().insert(key, icon);
        });
    }
}
