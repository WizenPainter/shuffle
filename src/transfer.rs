//! Copying, moving and trashing local files: background jobs with progress, name
//! conflicts, crash-safe staging, and undo.

use crate::*;

// ----- file operations: background copy/move with progress + undo ---------
//
// The engine never overwrites and never shows a half-written item under its
// final name:
// - every placement goes through the kernel's own exclusive check
//   (`renamex_np(RENAME_EXCL)`, `copyfile(COPYFILE_EXCL)`), so there is no
//   window between "is the name free?" and "take it";
// - copies are written to a hidden `.shuffle-partial-…` sibling in the
//   destination folder and published with one exclusive rename, so a crash or
//   cancel leaves at most a hidden dotfile (swept once it's a day old);
// - a move that has to copy (another volume) flushes the copy to disk, then
//   deletes only the sources that are still exactly as it read them.

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum TransferKind {
    Copy,
    Move,
}

/// What to do when the destination name is taken. Nothing ever overwrites.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum ConflictPolicy {
    /// Leave the existing item alone and report it.
    Skip,
    /// Take the next free Finder-style name ("name 2.ext").
    KeepBoth,
    /// Move the existing item to the Trash, once the new one is ready to
    /// take its name.
    Replace,
}

/// A copy/move's (source, destination) pairs, grouped by what happens when a
/// destination name is taken by the time the item lands.
#[derive(Default, Debug)]
pub(crate) struct TransferJob {
    /// Taken names are left alone and reported.
    pub(crate) skip_taken: Vec<(PathBuf, PathBuf)>,
    /// Taken names make the item take the next free name ("name 2").
    pub(crate) keep_both: Vec<(PathBuf, PathBuf)>,
    /// The item already at the destination goes to the Trash, so undo can
    /// bring it back.
    pub(crate) replace: Vec<(PathBuf, PathBuf)>,
}

impl TransferJob {
    /// How many items the job places at most.
    pub(crate) fn len(&self) -> usize {
        self.skip_taken.len() + self.keep_both.len() + self.replace.len()
    }

    /// All `pairs` handled by one policy.
    pub(crate) fn uniform(pairs: Vec<(PathBuf, PathBuf)>, policy: ConflictPolicy) -> Self {
        match policy {
            ConflictPolicy::Skip => TransferJob { skip_taken: pairs, ..Default::default() },
            ConflictPolicy::KeepBoth => TransferJob { keep_both: pairs, ..Default::default() },
            ConflictPolicy::Replace => TransferJob { replace: pairs, ..Default::default() },
        }
    }
}

/// Run every group of `job` with its policy. A destination that is or holds
/// its own source is never replaced: a copy is kept beside it, a move is
/// dropped.
pub(crate) fn run_transfer_job(job: &TransferJob, kind: TransferKind, prog: &JobProgress) -> TransferOutcome {
    let (own, replace): (Vec<_>, Vec<_>) = job.replace.iter().cloned().partition(|(src, dest)| holds_source(dest, src));
    let mut keep_both = job.keep_both.clone();
    if kind == TransferKind::Copy {
        keep_both.extend(own);
    }
    let mut out = TransferOutcome { placed: Vec::new(), replaced: Vec::new(), err: None };
    let mut run = |pairs: &[(PathBuf, PathBuf)], policy| {
        if pairs.is_empty() || prog.cancel.load(Ordering::Relaxed) {
            return;
        }
        let part = run_transfer(pairs, kind, policy, prog);
        out.placed.extend(part.placed);
        out.replaced.extend(part.replaced);
        out.err = join_notes(out.err.take(), part.err);
    };
    run(&job.skip_taken, ConflictPolicy::Skip);
    run(&keep_both, ConflictPolicy::KeepBoth);
    // Two sources of one name: the second must not replace the first.
    let mut names: HashSet<String> =
        job.skip_taken.iter().chain(&keep_both).map(|(_, dest)| dest.to_string_lossy().to_lowercase()).collect();
    let (replace, repeated): (Vec<_>, Vec<_>) =
        replace.into_iter().partition(|(_, dest)| names.insert(dest.to_string_lossy().to_lowercase()));
    run(&replace, ConflictPolicy::Replace);
    run(&repeated, ConflictPolicy::Skip);
    out
}

/// (volume, file number) of what `md` describes.
fn file_id(md: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (md.dev(), md.ino())
}

/// Whether two paths lead to one folder (a symlink, "/tmp" and
/// "/private/tmp", another letter case).
pub(crate) fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || matches!((fs::metadata(a), fs::metadata(b)), (Ok(a), Ok(b)) if file_id(&a) == file_id(&b))
}

/// Whether two paths name one folder entry. Hard links share a file number
/// but are entries of their own.
fn same_item(a: &Path, b: &Path) -> bool {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    a == b
        || (name(a) == name(b)
            && matches!((a.parent(), b.parent()), (Some(a), Some(b)) if same_folder(a, b))
            && matches!((fs::symlink_metadata(a), fs::symlink_metadata(b)), (Ok(a), Ok(b)) if file_id(&a) == file_id(&b)))
}

/// Whether trashing `dest` would take `src` along: it is `src`, or a folder
/// `src` is somewhere inside of.
fn holds_source(dest: &Path, src: &Path) -> bool {
    if src.starts_with(dest) || same_item(src, dest) {
        return true;
    }
    let Some(id) = fs::symlink_metadata(dest).ok().filter(|m| m.is_dir()).map(|m| file_id(&m)) else { return false };
    let Some(dir) = src.parent().and_then(|p| fs::canonicalize(p).ok()) else { return false };
    dir.ancestors().any(|a| fs::symlink_metadata(a).is_ok_and(|m| file_id(&m) == id))
}

/// What dropping local files into a local folder does, as in Finder: ⌥ copies
/// and ⌘ moves; otherwise only this app's own drag within one volume moves.
/// What the source app of another drag allows isn't known here, so its files
/// are copied.
pub(crate) fn drop_kind(own_drag: bool, one_volume: bool, option: bool, command: bool) -> TransferKind {
    if !option && (command || (own_drag && one_volume)) {
        TransferKind::Move
    } else {
        TransferKind::Copy
    }
}

/// Whether `src` itself and the folder `dir` are on one volume.
pub(crate) fn same_volume(src: &Path, dir: &Path) -> bool {
    matches!((fs::symlink_metadata(src), fs::metadata(dir)), (Ok(a), Ok(b)) if file_id(&a).0 == file_id(&b).0)
}

/// Two optional status notes as one.
fn join_notes(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (a, b) => a.or(b),
    }
}

/// Live progress of one background copy/move, shared with its worker.
#[derive(Default)]
pub(crate) struct JobProgress {
    /// Bytes that need copying; grows while a size walk runs alongside the
    /// copy (0 for pure renames).
    pub(crate) total: AtomicU64,
    pub(crate) done: AtomicU64,
    pub(crate) cancel: AtomicBool,
    /// `total` and `done` count items instead of bytes (trash, delete).
    pub(crate) items: AtomicBool,
    /// Remote transfers only: hold at the next chunk until cleared.
    pub(crate) paused: AtomicBool,
    /// Remote transfers only: what this job has written so far, by final path.
    /// Shared with its retries, so they continue that and nothing else.
    pub(crate) parts: Arc<Mutex<HashMap<String, Part>>>,
    /// Uploads only: a file on the server was (or may have been) written where
    /// it is. Shared with the retries, like `parts`.
    pub(crate) touched: Arc<AtomicBool>,
    /// Uploads only: what was left out, and why.
    pub(crate) skipped: Mutex<Vec<String>>,
}

impl JobProgress {
    /// Fresh progress for another try at the same job.
    pub(crate) fn retry(&self) -> Self {
        JobProgress { parts: self.parts.clone(), touched: self.touched.clone(), ..Default::default() }
    }

    pub(crate) fn part(&self, path: &str) -> Option<Part> {
        self.parts.lock().ok()?.get(path).cloned()
    }

    /// Record (or, with `None`, forget) what this job wrote for `path`.
    pub(crate) fn set_part(&self, path: &str, part: Option<Part>) {
        if let Ok(mut m) = self.parts.lock() {
            match part {
                Some(p) => m.insert(path.to_string(), p),
                None => m.remove(path),
            };
        }
    }

    pub(crate) fn add_total(&self, n: u64) {
        self.total.fetch_add(n, Ordering::Relaxed);
    }
}

/// A copy/move in flight, as the progress panel sees it.
pub(crate) struct FileJob {
    pub(crate) id: u64,
    pub(crate) label: String,
    pub(crate) started: Instant,
    pub(crate) prog: Arc<JobProgress>,
    /// A server upload/download (can pause, and be retried after a failure).
    pub(crate) remote: Option<RemoteJob>,
    /// Why a remote job stopped; it stays listed with Retry until dismissed.
    pub(crate) error: Option<String>,
}

/// What a remote transfer moves, kept so a failed one can be retried and
/// pick up where it stopped.
#[derive(Clone)]
pub(crate) enum RemoteJob {
    /// Local items into a server folder. `plan` holds the chosen remote
    /// names once picked, so a retry resumes them instead of picking anew.
    Upload {
        server: SftpServer,
        dir: String,
        locals: Vec<PathBuf>,
        plan: Arc<Mutex<Option<Vec<(PathBuf, String)>>>>,
    },
    /// One server file to a local path; `open_after` opens it when done.
    Download { server: SftpServer, remote: String, local: PathBuf, open_after: bool },
}

/// Fingerprint of an item tree that changes when any entry does: every
/// entry's relative path, identity, size, mtime and ctime folded into an
/// order-independent digest (constant memory, however big the tree — each
/// undoable copy keeps one). An unreadable tree never authorizes destructive
/// undo.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct TreeStamp {
    pub(crate) bytes: u64,
    pub(crate) items: u64,
    digest: u64,
    pub(crate) complete: bool,
}

/// One item a transfer put in place (`stamp` only where undo needs it).
pub(crate) struct Placed {
    pub(crate) src: PathBuf,
    pub(crate) dest: PathBuf,
    pub(crate) stamp: Option<TreeStamp>,
    /// A partially retired source needs restoration of its missing subtrees
    /// before the destination copy can safely be undone.
    undo_steps: Option<Vec<UndoStep>>,
}

pub(crate) struct TransferOutcome {
    pub(crate) placed: Vec<Placed>,
    /// (replaced item, where it is in the Trash).
    pub(crate) replaced: Vec<(PathBuf, PathBuf)>,
    /// What went wrong or was kept, for the status line.
    pub(crate) err: Option<String>,
}

/// A reversible file operation. Pairs are (original, where it is now).
pub(crate) enum UndoOp {
    Moved(Vec<(PathBuf, PathBuf)>),
    Renamed(Vec<(PathBuf, PathBuf)>),
    Trashed(Vec<(PathBuf, PathBuf)>),
    /// Items this app created (new folder/file, archive): undo trashes them.
    Created(Vec<PathBuf>),
    /// Items an operation brought into being (copies, things put back from
    /// the Trash) and how they looked then: undo trashes only the unchanged.
    Placed(Vec<(PathBuf, Option<TreeStamp>)>),
    Steps(Vec<UndoStep>),
}

pub(crate) enum UndoStep {
    Check { path: PathBuf, stamp: TreeStamp },
    Transfer { src: PathBuf, dest: PathBuf, kind: TransferKind, as_placed: bool },
    Trash { path: PathBuf, stamp: Option<TreeStamp> },
}

impl UndoOp {
    pub(crate) fn label(&self) -> String {
        match self {
            UndoOp::Moved(p) => trf!("Move of {items}", items = items_label(p.len())),
            UndoOp::Renamed(p) if p.len() == 1 => trf!("Rename of “{name}”", name = path_label(&p[0].1)),
            UndoOp::Renamed(p) => trf!("Rename of {items}", items = items_label(p.len())),
            UndoOp::Trashed(p) => trf!("Move to Trash of {items}", items = items_label(p.len())),
            UndoOp::Created(p) if p.len() == 1 => trf!("New “{name}”", name = path_label(&p[0])),
            UndoOp::Created(p) => trf!("New {items}", items = items_label(p.len())),
            UndoOp::Placed(p) => trf!("Copy of {items}", items = items_label(p.len())),
            UndoOp::Steps(_) => tr("Partial move").into(),
        }
    }
}

/// An undo/redo stack entry. Undoing one records its inverse on the redo
/// stack (and vice versa) under the same label.
pub(crate) struct UndoEntry {
    pub(crate) label: String,
    pub(crate) op: UndoOp,
}

/// Undo generations kept (each stack).
const UNDO_DEPTH: usize = 64;

pub(crate) fn push_capped(stack: &mut Vec<UndoEntry>, entry: UndoEntry) {
    stack.push(entry);
    if stack.len() > UNDO_DEPTH {
        stack.remove(0);
    }
}

/// What a finished transfer leaves on the undo/redo stacks.
pub(crate) enum Record {
    /// A fresh user action: onto the undo stack (clears redo).
    Fresh,
    /// Undoing (`to_redo`) or redoing the entry `label`; its inverse goes on
    /// the other stack. `as_placed`: the items came back from the Trash, so
    /// the inverse trashes them again (only if unchanged).
    Revert { label: String, to_redo: bool, as_placed: bool },
}

/// The undo op for what a transfer placed.
pub(crate) fn transfer_undo_op(kind: TransferKind, placed: Vec<Placed>, as_placed: bool) -> UndoOp {
    if placed.iter().any(|p| p.undo_steps.is_some()) && kind == TransferKind::Move && !as_placed {
        return UndoOp::Steps(transfer_undo_steps(kind, placed, as_placed));
    }
    if kind == TransferKind::Copy || as_placed {
        UndoOp::Placed(placed.into_iter().map(|p| (p.dest, p.stamp)).collect())
    } else {
        UndoOp::Moved(placed.into_iter().map(|p| (p.src, p.dest)).collect())
    }
}

fn transfer_undo_steps(kind: TransferKind, placed: Vec<Placed>, as_placed: bool) -> Vec<UndoStep> {
    placed.into_iter().flat_map(|p| {
        if kind == TransferKind::Copy || as_placed {
            vec![UndoStep::Trash { path: p.dest, stamp: p.stamp }]
        } else if let Some(steps) = p.undo_steps {
            steps
        } else {
            vec![UndoStep::Transfer { src: p.dest, dest: p.src, kind: TransferKind::Move, as_placed: false }]
        }
    }).collect()
}

/// The undo op for a paste that may have replaced items: undo the placed
/// items first, then bring the replaced ones back from the Trash.
pub(crate) fn paste_undo_op(kind: TransferKind, placed: Vec<Placed>, replaced: Vec<(PathBuf, PathBuf)>) -> UndoOp {
    let mut steps = transfer_undo_steps(kind, placed, false);
    steps.extend(replaced.into_iter().map(|(original, in_trash)| UndoStep::Transfer {
        src: in_trash, dest: original, kind: TransferKind::Move, as_placed: true,
    }));
    UndoOp::Steps(steps)
}

/// The user's answer for one taken destination name.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum ConflictChoice {
    Replace,
    KeepBoth,
    Skip,
}

/// A copy/move waiting for the user to decide about taken names, one at a
/// time (or all at once with "Apply to all").
pub(crate) struct PendingPaste {
    pub(crate) kind: TransferKind,
    pub(crate) dest_dir: PathBuf,
    /// What runs once every conflict is decided.
    pub(crate) job: TransferJob,
    /// Undecided conflicts, the one being asked about last.
    undecided: Vec<(PathBuf, PathBuf)>,
    pub(crate) apply_to_all: bool,
}

impl PendingPaste {
    pub(crate) fn new(kind: TransferKind, dest_dir: PathBuf, plan: PastePlan) -> Self {
        let beside = plan.beside_original.into_iter().map(|src| {
            let dest = dest_dir.join(copy_base_name(&src));
            (src, dest)
        });
        let mut job = TransferJob::default();
        job.keep_both.extend(beside);
        // A name taken after planning: a copy takes the next free name, a
        // move leaves the item where it is.
        match kind {
            TransferKind::Copy => job.keep_both.extend(plan.clear),
            TransferKind::Move => job.skip_taken.extend(plan.clear),
        }
        let mut undecided = plan.conflicts;
        undecided.reverse();
        PendingPaste { kind, dest_dir, job, undecided, apply_to_all: false }
    }

    /// The (source, taken destination) pair being asked about.
    pub(crate) fn asking(&self) -> Option<&(PathBuf, PathBuf)> {
        self.undecided.last()
    }

    /// Conflicts still to decide, the one being asked about included.
    pub(crate) fn undecided_count(&self) -> usize {
        self.undecided.len()
    }

    /// Apply `choice` to the asked pair, or to all left with "Apply to all".
    /// Returns whether every conflict is decided.
    pub(crate) fn decide(&mut self, choice: ConflictChoice) -> bool {
        let take = if self.apply_to_all { self.undecided.len() } else { 1 };
        let at = self.undecided.len().saturating_sub(take);
        for pair in self.undecided.drain(at..).rev() {
            match choice {
                ConflictChoice::Replace => self.job.replace.push(pair),
                ConflictChoice::KeepBoth => self.job.keep_both.push(pair),
                ConflictChoice::Skip => {}
            }
        }
        self.undecided.is_empty()
    }
}

/// "1 item" / "3 items".
pub(crate) fn items_label(n: usize) -> String {
    if n == 1 { tr("1 item").to_string() } else { trf!("{count} items", count = n) }
}

/// Finder's name for a copy beside the original: "name copy.ext".
pub(crate) fn copy_base_name(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    match path.extension() {
        Some(ext) => format!("{}.{}", trf!("{name} copy", name = stem), ext.to_string_lossy()),
        None => trf!("{name} copy", name = stem),
    }
}

/// A copy or move into one folder, with each source sorted by what it needs.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct PastePlan {
    /// Copies into the folder they already sit in: named "name copy".
    pub(crate) beside_original: Vec<PathBuf>,
    /// (source, destination) pairs whose name is free in the folder.
    pub(crate) clear: Vec<(PathBuf, PathBuf)>,
    /// Pairs whose name is taken in the folder.
    pub(crate) conflicts: Vec<(PathBuf, PathBuf)>,
}

/// Sort `srcs` for a copy/move into `dest_dir`. A folder never goes into
/// itself or its own subfolder, and moving an item to where it already is
/// does nothing. `exists` says whether a destination name is taken.
pub(crate) fn plan_paste(
    kind: TransferKind,
    dest_dir: &Path,
    srcs: Vec<PathBuf>,
    exists: impl Fn(&Path) -> bool,
) -> PastePlan {
    let mut plan = PastePlan::default();
    for src in srcs {
        let Some(name) = src.file_name() else { continue };
        if dest_dir.starts_with(&src) {
            continue;
        }
        if src.parent().is_some_and(|p| same_folder(p, dest_dir)) {
            if kind == TransferKind::Copy {
                plan.beside_original.push(src);
            }
            continue;
        }
        let dest = dest_dir.join(name);
        if exists(&dest) {
            plan.conflicts.push((src, dest));
        } else {
            plan.clear.push((src, dest));
        }
    }
    plan
}

/// The status-bar badge after a copy/move finished, e.g. "Copied 3 items".
pub(crate) fn transfer_done_label(kind: TransferKind, count: usize) -> String {
    match kind {
        TransferKind::Copy => trf!("Copied {items}", items = items_label(count)),
        TransferKind::Move => trf!("Moved {items}", items = items_label(count)),
    }
}

/// The status-bar text at a drive's root with nothing selected.
pub(crate) fn volume_status(items: usize, space: VolumeSpace) -> String {
    trf!(
        "{items}, {free} available of {size}",
        items = items_label(items),
        free = format_size(false, space.available),
        size = format_size(false, space.total)
    )
}

/// The status-bar text for a folder with nothing selected: its item count and,
/// once the background walk has summed it, the size of everything below it.
pub(crate) fn folder_status(items: usize, total_size: Option<u64>) -> String {
    match total_size {
        Some(bytes) if bytes != u64::MAX => format!("{}, {}", items_label(items), format_size(false, bytes)),
        _ => items_label(items),
    }
}

// --- no-clobber primitives (macOS) ---

/// Prefix of staged, not-yet-published copies.
pub(crate) const STAGE_PREFIX: &str = ".shuffle-partial-";
/// Publish in-file progress at most every this many bytes per file.
const PROGRESS_STEP: u64 = 1 << 20;

fn next_serial() -> u64 {
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn c_path(p: &Path) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(p.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))
}

fn cancelled_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled")
}

/// rename(2) that fails with `AlreadyExists` instead of replacing whatever is
/// at `to` — the kernel checks and renames in one step.
pub(crate) fn rename_excl(from: &Path, to: &Path) -> std::io::Result<()> {
    let (f, t) = (c_path(from)?, c_path(to)?);
    if unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) } == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    // macOS refuses to rename a folder its owner can't write (even within the
    // same parent) — a read-only folder couldn't be copied (its staged copy
    // can't be published), moved or renamed. Like Finder, lend the owner
    // write permission for the rename and put the original mode back after.
    if e.raw_os_error() == Some(libc::EACCES) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(md) = fs::symlink_metadata(from) {
            let mode = md.permissions().mode();
            if md.is_dir() && mode & 0o200 == 0 && fs::set_permissions(from, fs::Permissions::from_mode(mode | 0o200)).is_ok() {
                let r = unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) };
                let err = std::io::Error::last_os_error();
                let at = if r == 0 { to } else { from };
                let _ = fs::set_permissions(at, fs::Permissions::from_mode(mode));
                return if r == 0 { Ok(()) } else { Err(err) };
            }
        }
    }
    if e.raw_os_error() == Some(libc::ENOTSUP) {
        // Volumes without exclusive rename (some network/FAT disks): best effort.
        if fs::symlink_metadata(to).is_ok() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        return fs::rename(from, to);
    }
    Err(e)
}

/// Mark a file that came from another machine the way browsers do, so macOS
/// checks it (Gatekeeper) before it runs anything from it. A mark that is
/// already there stays. Best effort: some disks can't hold one.
pub(crate) fn set_quarantine(file: &fs::File) {
    use std::os::fd::AsRawFd;
    let now = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // flags;when (hex seconds);which app;event id. The flags are those Chrome's
    // downloads get.
    let value = format!("0081;{now:08x};Shuffle;");
    // SAFETY: an open descriptor, a NUL-terminated name and a live buffer.
    unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_CREATE,
        );
    }
}

/// Rename without clobbering; a case-only change ("a" → "A", which "exists"
/// on case-insensitive APFS) goes via a hidden temporary name.
pub(crate) fn rename_no_clobber(from: &Path, to: &Path) -> std::io::Result<()> {
    let case_only = from != to
        && from.parent() == to.parent()
        && from.to_string_lossy().to_lowercase() == to.to_string_lossy().to_lowercase();
    if !case_only {
        return rename_excl(from, to);
    }
    let tmp = parked_path(from);
    rename_excl(from, &tmp)?;
    rename_excl(&tmp, to).inspect_err(|_| {
        let _ = rename_excl(&tmp, from);
    })
}

/// A hidden name to keep `from` under for a moment. It ends in the original
/// name, so an interrupted rename can be put right by hand.
fn parked_path(from: &Path) -> PathBuf {
    let name = from.file_name().unwrap_or_default().to_string_lossy();
    hidden_sibling(from.parent().unwrap_or(Path::new("")), ".shuffle-rename-", &name)
}

/// Rename each (from, to) pair within its folder, never clobbering. Items go
/// straight to their new names, the one in another's way first; only a cycle
/// ("a"→"b", "b"→"a") parks one item under a hidden name. A cycle that can't
/// be completed is put back. Returns the pairs renamed and those that failed.
#[allow(clippy::type_complexity)]
pub(crate) fn rename_batch(
    pairs: &[(PathBuf, PathBuf)],
) -> (Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, std::io::Error)>) {
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    let by_source: HashMap<String, usize> = pairs.iter().enumerate().map(|(i, (from, _))| (key(from), i)).collect();
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    let mut seen = vec![false; pairs.len()];
    for start in 0..pairs.len() {
        // Follow who is in whose way: chain[k + 1] has the name chain[k] wants.
        let mut chain = Vec::new();
        let mut next = Some(start);
        while let Some(i) = next.filter(|&i| !seen[i]) {
            seen[i] = true;
            chain.push(i);
            next = by_source.get(&key(&pairs[i].1)).copied();
        }
        let cycle = chain.len() > 1 && next == Some(start);
        if !cycle {
            for &i in chain.iter().rev() {
                let (from, to) = &pairs[i];
                match rename_no_clobber(from, to) {
                    Ok(()) => done.push(pairs[i].clone()),
                    Err(e) => failed.push((from.clone(), e)),
                }
            }
            continue;
        }
        let (first, first_to) = &pairs[start];
        let tmp = parked_path(first);
        let mut moved: Vec<&(PathBuf, PathBuf)> = Vec::new();
        let result = rename_excl(first, &tmp).and_then(|()| {
            let rest = chain[1..].iter().rev().try_for_each(|&i| {
                rename_excl(&pairs[i].0, &pairs[i].1).map(|()| moved.push(&pairs[i]))
            });
            rest.and_then(|()| rename_excl(&tmp, first_to)).inspect_err(|_| {
                for (from, to) in moved.iter().rev() {
                    let _ = rename_excl(to, from);
                }
                // Taken by something new: beside it rather than hidden.
                let _ = place(first, ConflictPolicy::KeepBoth, |p| rename_excl(&tmp, p));
            })
        });
        match result {
            Ok(()) => done.extend(chain.iter().map(|&i| pairs[i].clone())),
            Err(e) => failed.extend(chain.iter().map(|&i| {
                let same = e.raw_os_error().map_or_else(|| e.kind().into(), std::io::Error::from_raw_os_error);
                (pairs[i].0.clone(), same)
            })),
        }
    }
    (done, failed)
}

/// Put something at `dest` via `put` (which must fail with `AlreadyExists`
/// rather than overwrite). KeepBoth retries at "name 2.ext", "name 3.ext"…
/// Returns where it landed.
pub(crate) fn place(
    dest: &Path,
    policy: ConflictPolicy,
    mut put: impl FnMut(&Path) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    let mut k = 0;
    loop {
        let candidate = match (k, dest.file_name()) {
            (0, _) | (_, None) => dest.to_path_buf(),
            (k, Some(name)) => dest.with_file_name(keep_both_name(&name.to_string_lossy(), k)),
        };
        match put(&candidate) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && policy == ConflictPolicy::KeepBoth && k < 10_000 => {
                k += 1
            }
            r => return r.map(|()| candidate),
        }
    }
}

/// `place`, where Replace moves the item in the way to the Trash (noted in
/// `replaced`) and puts it back if the new one can't take its name after all.
pub(crate) fn publish(
    dest: &Path,
    policy: ConflictPolicy,
    replaced: &mut Vec<(PathBuf, PathBuf)>,
    mut put: impl FnMut(&Path) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    match place(dest, policy, &mut put) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && policy == ConflictPolicy::Replace => {}
        r => return r,
    }
    let Some(at) = trash_for_undo(dest) else {
        return Err(std::io::Error::other(tr("the item already there couldn't be moved to the Trash, so it was left in place")));
    };
    let known = !at.as_os_str().is_empty();
    let Err(e) = put(dest) else {
        if known {
            replaced.push((dest.to_path_buf(), at));
        }
        return Ok(dest.to_path_buf());
    };
    if known {
        let back = [(at.clone(), dest.to_path_buf())];
        if !run_transfer(&back, TransferKind::Move, ConflictPolicy::Skip, &JobProgress::default()).placed.is_empty() {
            return Err(e);
        }
        // Undo can still bring it back.
        replaced.push((dest.to_path_buf(), at));
    }
    Err(std::io::Error::other(trf!("{error}; the item it was to replace is in the Trash", error = e)))
}

/// The `k`-th Finder-style alternative to `name`: "a.txt" → "a 2.txt",
/// "a 3.txt"…; an already-numbered "a 2.txt" continues at "a 3.txt".
pub(crate) fn keep_both_name(name: &str, k: u32) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    let (base, start) = match stem.rsplit_once(' ') {
        Some((b, n)) if !b.is_empty() && !n.starts_with('0') => match n.parse::<u32>() {
            Ok(n) if n >= 2 => (b, n),
            _ => (stem, 1),
        },
        _ => (stem, 1),
    };
    let n = start.saturating_add(k);
    match ext {
        Some(e) => format!("{base} {n}.{e}"),
        None => format!("{base} {n}"),
    }
}

/// The names of the items in the local folder `dir` (empty if unreadable).
pub(crate) fn names_in(dir: &Path) -> HashSet<String> {
    fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

/// `name` if it isn't in `taken`, else the first free Finder-style
/// alternative ("a 2.txt", …; a folder's dots are not an extension).
pub(crate) fn unique_name_among(name: &str, is_dir: bool, taken: &HashSet<String>) -> String {
    if !taken.contains(name) {
        return name.to_string();
    }
    for k in 1..10_000 {
        let cand = if is_dir {
            // Append the number to the whole name ("v1.2" → "v1.2 2").
            keep_both_name(&format!("{name}.x"), k).trim_end_matches(".x").to_string()
        } else {
            keep_both_name(name, k)
        };
        if !taken.contains(&cand) {
            return cand;
        }
    }
    name.to_string()
}

fn fsync_path(p: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(p)?;
    if unsafe { libc::fsync(f.as_raw_fd()) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// fsync `dir`, then one F_FULLFSYNC so the drive's own cache reaches the
/// platter/flash too (plain fsync on macOS stops at the drive).
fn full_barrier(dir: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(dir)?;
    if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_FULLFSYNC) } == -1
        && unsafe { libc::fsync(f.as_raw_fd()) } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// --- test hooks (compiled out of the app) ---

#[cfg(test)]
thread_local! {
    /// Treat every move as crossing volumes (copy + verified delete).
    pub(crate) static TEST_FORCE_EXDEV: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Never clone (forces real byte copies, so progress/cancel are visible).
    pub(crate) static TEST_NO_CLONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Runs after a copy-based move's copy is published, before sources go.
    pub(crate) static TEST_BEFORE_DELETE: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    /// Undo "trashes" into this folder instead of the real Trash.
    pub(crate) static TEST_TRASH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

#[cfg(test)]
fn hook_force_exdev() -> bool {
    TEST_FORCE_EXDEV.get()
}
#[cfg(not(test))]
fn hook_force_exdev() -> bool {
    false
}
#[cfg(test)]
fn hook_no_clone() -> bool {
    TEST_NO_CLONE.get()
}
#[cfg(not(test))]
fn hook_no_clone() -> bool {
    false
}
#[cfg(test)]
fn hook_before_delete() {
    TEST_BEFORE_DELETE.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f()
        }
    });
}
#[cfg(not(test))]
fn hook_before_delete() {}

// --- copying ---

/// Settings shared by every file of one transfer (Sync: files copy in parallel).
pub(crate) struct CopyCtx<'a> {
    pub(crate) prog: &'a JobProgress,
    /// Try APFS clones (instant, no extra space) before copying bytes.
    pub(crate) clone: bool,
    /// fsync everything written (moves, before their sources are deleted).
    pub(crate) durable: bool,
}

/// A source entry as a copy-based move read it.
#[derive(Clone, PartialEq, Eq, Debug, Hash)]
pub(crate) struct SrcStamp {
    pub(crate) path: PathBuf,
    pub(crate) dev: u64,
    ino: u64,
    pub(crate) size: u64,
    pub(crate) mtime: (i64, i64),
    ctime: (i64, i64),
    pub(crate) is_dir: bool,
}

impl SrcStamp {
    pub(crate) fn of(path: &Path, md: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        SrcStamp {
            path: path.to_path_buf(),
            dev: md.dev() as u64,
            ino: md.ino(),
            size: md.size(),
            mtime: (md.mtime(), md.mtime_nsec()),
            ctime: (md.ctime(), md.ctime_nsec()),
            is_dir: md.is_dir(),
        }
    }
}

/// Small pool for copying a folder's files side by side (small-file-heavy
/// trees are latency-bound, not bandwidth-bound).
fn copy_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .thread_name(|i| format!("shuffle-copy-{i}"))
            .build()
            .expect("copy thread pool")
    })
}

/// copyfile's per-file callback state: in-file progress and cancel.
pub(crate) struct CopyStatus<'a> {
    pub(crate) prog: &'a JobProgress,
    /// Bytes of this file already added to `prog.done`.
    counted: u64,
    /// The error that stopped the data copy.
    failed: Option<std::io::Error>,
}

extern "C" fn copy_status_cb(
    what: libc::c_int,
    stage: libc::c_int,
    state: libc::copyfile_state_t,
    _src: *const libc::c_char,
    _dst: *const libc::c_char,
    ctx: *mut libc::c_void,
) -> libc::c_int {
    // Read before any other system call can overwrite it.
    let err = std::io::Error::last_os_error();
    // SAFETY: ctx is the `CopyStatus` that `copy_file` keeps alive across the call.
    let st = unsafe { &mut *(ctx as *mut CopyStatus) };
    if st.prog.cancel.load(Ordering::Relaxed) {
        return libc::COPYFILE_QUIT;
    }
    // Continuing would retry the same write, forever on a full disk.
    if what == libc::COPYFILE_COPY_DATA && stage == libc::COPYFILE_ERR {
        st.failed = Some(err);
        return libc::COPYFILE_QUIT;
    }
    if what == libc::COPYFILE_COPY_DATA && stage == libc::COPYFILE_PROGRESS {
        let mut copied: libc::off_t = 0;
        let ok = unsafe {
            libc::copyfile_state_get(
                state,
                libc::COPYFILE_STATE_COPIED as u32,
                &mut copied as *mut libc::off_t as *mut libc::c_void,
            )
        } == 0;
        let copied = copied.max(0) as u64;
        if ok && copied >= st.counted + PROGRESS_STEP {
            st.prog.done.fetch_add(copied - st.counted, Ordering::Relaxed);
            st.counted = copied;
        }
    }
    libc::COPYFILE_CONTINUE
}

/// Copy one regular file to `dst` (which must not exist) with all metadata,
/// cloning where the volume can. Progress lands inside the file and a cancel
/// stops it within a chunk.
fn copy_file(src: &Path, dst: &Path, len: u64, cx: &CopyCtx) -> std::io::Result<()> {
    let (s, d) = (c_path(src)?, c_path(dst)?);
    let mut status = CopyStatus { prog: cx.prog, counted: 0, failed: None };
    let mut flags = libc::COPYFILE_METADATA | libc::COPYFILE_DATA | libc::COPYFILE_EXCL | libc::COPYFILE_NOFOLLOW_SRC;
    if cx.clone {
        flags |= libc::COPYFILE_CLONE;
    }
    // SAFETY: the state is freed before returning; the callback context
    // outlives the copyfile call.
    let (rc, err) = unsafe {
        let state = libc::copyfile_state_alloc();
        libc::copyfile_state_set(state, libc::COPYFILE_STATE_STATUS_CB as u32, copy_status_cb as *const libc::c_void);
        libc::copyfile_state_set(
            state,
            libc::COPYFILE_STATE_STATUS_CTX as u32,
            &mut status as *mut CopyStatus as *const libc::c_void,
        );
        let rc = libc::copyfile(s.as_ptr(), d.as_ptr(), state, flags);
        let err = std::io::Error::last_os_error();
        libc::copyfile_state_free(state);
        (rc, err)
    };
    if rc != 0 {
        if cx.prog.cancel.load(Ordering::Relaxed) {
            return Err(cancelled_error());
        }
        if let Some(e) = status.failed {
            return Err(e);
        }
        if err.raw_os_error() == Some(libc::ECANCELED) {
            return Err(cancelled_error());
        }
        return Err(err);
    }
    // Clones (and small files) report no progress; count the rest now.
    cx.prog.done.fetch_add(len.saturating_sub(status.counted), Ordering::Relaxed);
    if cx.durable {
        fsync_path(dst)?;
    }
    Ok(())
}

/// Give a copied folder its source's xattrs, ACL, mode, flags and dates —
/// after its children are written, so their arrival doesn't bump the mtime.
fn copy_dir_metadata(src: &Path, dst: &Path, md: &fs::Metadata) {
    let (Ok(s), Ok(d)) = (c_path(src), c_path(dst)) else { return };
    // SAFETY: plain C call on NUL-terminated paths.
    unsafe {
        libc::copyfile(s.as_ptr(), d.as_ptr(), std::ptr::null_mut(), libc::COPYFILE_METADATA | libc::COPYFILE_NOFOLLOW);
    }
    set_dates(dst, md);
}

/// Give `dst` the access/modification dates in `md`.
fn set_dates(dst: &Path, md: &fs::Metadata) {
    use std::os::unix::fs::MetadataExt;
    let Ok(d) = c_path(dst) else { return };
    let ts = [
        libc::timespec { tv_sec: md.atime(), tv_nsec: md.atime_nsec() },
        libc::timespec { tv_sec: md.mtime(), tv_nsec: md.mtime_nsec() },
    ];
    // SAFETY: plain C call on a NUL-terminated path.
    unsafe { libc::utimensat(libc::AT_FDCWD, d.as_ptr(), ts.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
}

/// clonefile keeps files' dates but stamps every cloned folder "now": put
/// the source folders' dates back, children before parents.
fn fix_cloned_dir_dates(src: &Path, dst: &Path, md: &fs::Metadata) {
    for e in fs::read_dir(src).into_iter().flatten().flatten() {
        if let Some(m) = e.metadata().ok().filter(|m| m.is_dir()) {
            fix_cloned_dir_dates(&e.path(), &dst.join(e.file_name()), &m);
        }
    }
    set_dates(dst, md);
}

/// Copy one entry of any kind to `dst` (which must not exist), keeping
/// symlinks as symlinks. A move passes `manifest` to record each source as
/// it was read. Sockets/FIFOs/devices are skipped (a move leaves them).
fn copy_entry(
    src: &Path,
    dst: &Path,
    cx: &CopyCtx,
    manifest: Option<&Mutex<Vec<SrcStamp>>>,
) -> std::io::Result<()> {
    if cx.prog.cancel.load(Ordering::Relaxed) {
        return Err(cancelled_error());
    }
    let md = fs::symlink_metadata(src)?;
    let ft = md.file_type();
    if ft.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
    } else if ft.is_dir() {
        copy_dir(src, dst, &md, cx, manifest)?;
    } else if ft.is_file() {
        copy_file(src, dst, md.len(), cx)?;
    } else {
        return Ok(());
    }
    if let Some(m) = manifest {
        m.lock().unwrap_or_else(|e| e.into_inner()).push(SrcStamp::of(src, &md));
    }
    Ok(())
}

fn copy_dir(
    src: &Path,
    dst: &Path,
    md: &fs::Metadata,
    cx: &CopyCtx,
    manifest: Option<&Mutex<Vec<SrcStamp>>>,
) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    // Owner-writable while filling; the real mode comes with the metadata.
    fs::DirBuilder::new().mode(0o700).create(dst)?;
    let mut files = Vec::new();
    for e in fs::read_dir(src)? {
        let e = e?;
        let (from, to) = (e.path(), dst.join(e.file_name()));
        if e.file_type()?.is_file() {
            files.push((from, to));
        } else {
            copy_entry(&from, &to, cx, manifest)?;
        }
    }
    if files.len() > 1 {
        copy_pool().install(|| files.par_iter().try_for_each(|(f, t)| copy_entry(f, t, cx, manifest)))?;
    } else {
        for (f, t) in &files {
            copy_entry(f, t, cx, manifest)?;
        }
    }
    copy_dir_metadata(src, dst, md);
    if cx.durable {
        fsync_path(dst)?;
    }
    Ok(())
}

/// Copy `src` to the staged path. A folder copy (not a move) first tries one
/// `clonefile` of the whole tree — instant on APFS, all metadata kept — and
/// otherwise walks. Returns whether it was cloned whole.
pub(crate) fn copy_item(
    src: &Path,
    staged: &Path,
    cx: &CopyCtx,
    manifest: Option<&Mutex<Vec<SrcStamp>>>,
) -> std::io::Result<bool> {
    validate_copy_destination(src, staged.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?;
    const CLONE_NOFOLLOW: u32 = 0x0001;
    let md = fs::symlink_metadata(src)?;
    if cx.clone && manifest.is_none() && md.is_dir() {
        let (s, d) = (c_path(src)?, c_path(staged)?);
        if unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), CLONE_NOFOLLOW) } == 0 {
            fix_cloned_dir_dates(src, staged, &md);
            return Ok(true);
        }
        // Another volume, or no clone support: copy file by file instead.
        remove_staged(staged);
    }
    copy_entry(src, staged, cx, manifest).map(|()| false)
}

/// A hidden staging name beside the final destination.
pub(crate) fn staged_path(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    hidden_sibling(dir, STAGE_PREFIX, &name.to_string_lossy())
}

/// An unused hidden name in `dir`: `prefix`, process, serial, then `name`.
fn hidden_sibling(dir: &Path, prefix: &str, name: &str) -> PathBuf {
    let mut n = name.to_string();
    // Stay well under NAME_MAX (255 bytes) with the prefix added.
    while n.len() > 200 {
        n.pop();
    }
    dir.join(format!("{prefix}{}-{}-{n}", std::process::id(), next_serial()))
}

// From <sys/acl.h> and <sys/stat.h>; the libc crate leaves these out.
extern "C" {
    fn lchflags(path: *const libc::c_char, flags: libc::c_uint) -> libc::c_int;
    fn acl_init(count: libc::c_int) -> *mut libc::c_void;
    fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
    fn acl_get_link_np(path: *const libc::c_char, kind: libc::c_int) -> *mut libc::c_void;
    fn acl_set_link_np(path: *const libc::c_char, kind: libc::c_int, acl: *mut libc::c_void) -> libc::c_int;
}
const ACL_TYPE_EXTENDED: libc::c_int = 0x100;
/// The flags that keep an item from being renamed or deleted.
const LOCK_FLAGS: u32 = libc::UF_IMMUTABLE | libc::UF_APPEND;

/// What `lift_lock` took off an item: its lock flags and access list.
struct ItemLock {
    flags: Option<u32>,
    /// Null when the item has none.
    acl: *mut libc::c_void,
}

/// Take off what makes macOS refuse to rename or delete `p` itself.
fn lift_lock(p: &Path) -> ItemLock {
    use std::os::macos::fs::MetadataExt;
    let mut lock = ItemLock { flags: None, acl: std::ptr::null_mut() };
    let (Ok(c), Ok(md)) = (c_path(p), fs::symlink_metadata(p)) else { return lock };
    // SAFETY: plain C calls on a NUL-terminated path; every list is freed once.
    unsafe {
        let flags = md.st_flags();
        if flags & LOCK_FLAGS != 0 && lchflags(c.as_ptr(), flags & !LOCK_FLAGS) == 0 {
            lock.flags = Some(flags);
        }
        lock.acl = acl_get_link_np(c.as_ptr(), ACL_TYPE_EXTENDED);
        if !lock.acl.is_null() {
            let none = acl_init(1);
            if !none.is_null() {
                acl_set_link_np(c.as_ptr(), ACL_TYPE_EXTENDED, none);
                acl_free(none);
            }
        }
    }
    lock
}

fn is_locked(p: &Path) -> bool {
    use std::os::macos::fs::MetadataExt;
    fs::symlink_metadata(p).is_ok_and(|m| m.st_flags() & LOCK_FLAGS != 0)
}

impl ItemLock {
    /// Put the lock on `p`, where the item is now.
    fn put_back(&self, p: &Path) {
        let Ok(c) = c_path(p) else { return };
        // SAFETY: plain C calls on a NUL-terminated path and a live list.
        unsafe {
            if !self.acl.is_null() {
                acl_set_link_np(c.as_ptr(), ACL_TYPE_EXTENDED, self.acl);
            }
            if let Some(flags) = self.flags {
                lchflags(c.as_ptr(), flags);
            }
        }
    }
}

impl Drop for ItemLock {
    fn drop(&mut self) {
        if !self.acl.is_null() {
            // SAFETY: from acl_get_link_np, freed only here.
            unsafe { acl_free(self.acl) };
        }
    }
}

/// Delete a staged (never published) item, even one whose entries already
/// took on read-only modes, locks or access lists.
pub(crate) fn remove_staged(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(md) = fs::symlink_metadata(p) else { return };
    lift_lock(p);
    if !md.is_dir() {
        let _ = fs::remove_file(p);
        return;
    }
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            lift_lock(&e.path());
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(e.path());
            }
        }
    }
    let _ = fs::remove_dir_all(p);
}

/// Remove partials a crashed run left in `dir`: a day since their last
/// status change, and not from a process that's still alive.
pub(crate) fn sweep_stale_partials(dir: &Path) {
    use std::os::unix::fs::MetadataExt;
    let day_ago = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64 - 86_400)
        .unwrap_or(0);
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(STAGE_PREFIX) else { continue };
        let pid: i32 = rest.split('-').next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let alive = pid > 0 && (pid as u32 == std::process::id() || unsafe { libc::kill(pid, 0) } == 0);
        if !alive && fs::symlink_metadata(e.path()).is_ok_and(|m| m.ctime() < day_ago) {
            remove_staged(&e.path());
        }
    }
}

/// Add the bytes under `p` to `prog.total` as they're found (runs beside the
/// copy, so copying starts at once instead of after a full pre-walk).
fn add_sizes(p: &Path, prog: &JobProgress, stop: &AtomicBool) {
    let mut stack = vec![p.to_path_buf()];
    while let Some(p) = stack.pop() {
        if stop.load(Ordering::Relaxed) || prog.cancel.load(Ordering::Relaxed) {
            return;
        }
        match fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => {
                stack.extend(fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
            }
            Ok(m) if m.is_file() => {
                prog.total.fetch_add(m.len(), Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

/// Fingerprint the tree at `p` (symlinks not followed).
pub(crate) fn tree_stamp(p: &Path) -> TreeStamp {
    let mut s = TreeStamp { complete: true, ..TreeStamp::default() };
    let mut stack = vec![p.to_path_buf()];
    while let Some(entry) = stack.pop() {
        let Ok(m) = fs::symlink_metadata(&entry) else { s.complete = false; continue };
        let relative = entry.strip_prefix(p).expect("entry under snapshot root");
        {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            SrcStamp::of(relative, &m).hash(&mut h);
            s.digest = s.digest.wrapping_add(h.finish());
            s.items += 1;
        }
        if m.is_dir() {
            match fs::read_dir(&entry) {
                Ok(entries) => for entry in entries {
                    match entry {
                        Ok(entry) => stack.push(entry.path()),
                        Err(_) => s.complete = false,
                    }
                },
                Err(_) => s.complete = false,
            }
        } else if m.is_file() {
            s.bytes += m.len();
        }
    }
    s
}

#[derive(Default)]
pub(crate) struct SourceCleanup {
    pub(crate) changed: usize,
    pub(crate) removed: Vec<PathBuf>,
    errors: Vec<String>,
}

/// Check before deleting children (which change their parents' dates).
/// Keep an exact list of successful removals for partial-move undo.
fn delete_moved_sources(manifest: Vec<SrcStamp>) -> SourceCleanup {
    // Check everything first: deleting a child touches its folder's dates.
    let mut result = SourceCleanup::default();
    let mut doomed = Vec::new();
    for s in manifest {
        match fs::symlink_metadata(&s.path) {
            Ok(m) if SrcStamp::of(&s.path, &m) == s => doomed.push(s),
            Ok(_) => result.changed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => result.removed.push(s.path),
            Err(e) => result.errors.push(trf!("Couldn't inspect “{name}”: {error}", name = path_label(&s.path), error = e)),
        }
    }
    doomed.sort_by_key(|s| std::cmp::Reverse(s.path.components().count()));
    for s in doomed {
        // A folder that kept a changed child (or gained one) stays.
        match if s.is_dir { fs::remove_dir(&s.path) } else { fs::remove_file(&s.path) } {
            Ok(()) => result.removed.push(s.path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => result.removed.push(s.path),
            Err(e) => result.errors.push(trf!("Couldn't remove “{name}”: {error}", name = path_label(&s.path), error = e)),
        }
    }
    result
}

fn place_error(moving: bool, src: &Path, dest: &Path, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::AlreadyExists {
        trf!("“{name}” already exists there", name = path_label(dest))
    } else {
        let name = path_label(src);
        if moving {
            trf!("Couldn't move “{name}”: {error}", name = name, error = e)
        } else {
            trf!("Couldn't copy “{name}”: {error}", name = name, error = e)
        }
    }
}

/// Copy one item through a staged sibling and publish it; for a move, then
/// retire the sources. Ok: what was placed plus a note (originals kept).
/// Err(None): cancelled.
fn transfer_by_copy(
    src: &Path,
    dest: &Path,
    kind: TransferKind,
    policy: ConflictPolicy,
    cx: &CopyCtx,
    swept: &mut HashSet<PathBuf>,
    replaced: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(Placed, Option<String>), Option<String>> {
    let (Some(dir), Some(name)) = (dest.parent(), dest.file_name()) else {
        return Err(Some(trf!("Couldn't copy “{name}”", name = path_label(src))));
    };
    if swept.insert(dir.to_path_buf()) {
        sweep_stale_partials(dir);
    }
    // Fast path only — the publish below is what actually guarantees it.
    if policy == ConflictPolicy::Skip && fs::symlink_metadata(dest).is_ok() {
        return Err(Some(trf!("“{name}” already exists there", name = path_label(dest))));
    }
    // Its original could never be deleted: refuse, as within one volume.
    if kind == TransferKind::Move && is_locked(src) {
        return Err(Some(trf!("“{name}” is locked, so it wasn't moved", name = path_label(src))));
    }
    let staged = staged_path(dir, name);
    let manifest = (kind == TransferKind::Move).then(|| Mutex::new(Vec::new()));
    let cloned = match copy_item(src, &staged, cx, manifest.as_ref()) {
        Ok(c) => c,
        Err(e) => {
            remove_staged(&staged);
            if cx.prog.cancel.load(Ordering::Relaxed) || e.kind() == std::io::ErrorKind::Interrupted {
                return Err(None);
            }
            return Err(Some(trf!("Couldn't copy “{name}”: {error}", name = path_label(src), error = e)));
        }
    };
    // macOS won't rename a locked or delete-protected item: lock it after.
    let lock = lift_lock(&staged);
    let dest = match publish(dest, policy, replaced, |d| rename_excl(&staged, d)) {
        Ok(d) => {
            lock.put_back(&d);
            d
        }
        Err(e) => {
            remove_staged(&staged);
            return Err(Some(place_error(false, src, dest, &e)));
        }
    };
    let mut note = None;
    let mut undo_steps = None;
    if let Some(m) = manifest {
        let manifest = m.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut removed = Vec::new();
        // The copy must be on disk before any original goes.
        if let Err(e) = full_barrier(dir) {
            note = Some(trf!("Couldn't flush “{name}” to disk ({error}); kept the original", name = path_label(src), error = e));
        } else {
            hook_before_delete();
            let cleanup = delete_moved_sources(manifest);
            removed = cleanup.removed;
            if !cleanup.errors.is_empty() {
                note = Some(trf!("Move copied “{name}”, but source cleanup was incomplete: {error} ({count} errors)", name = path_label(src), error = cleanup.errors[0], count = cleanup.errors.len()));
                if cleanup.changed > 0 {
                    note.as_mut().unwrap().push_str(tr("; sources changed during the move and were kept"));
                }
            } else if cleanup.changed > 0 {
                note = Some(trf!("“{name}” changed during the move; kept the original", name = path_label(src)));
            }
        }
        if !removed.iter().any(|path| path == src) {
            // Restore only subtrees actually removed, never replace retained
            // or edited originals. Leave the destination intact until every
            // restoration succeeds; its snapshot is checked before trashing.
            removed.sort_by_key(|path| path.components().count());
            let mut roots: Vec<PathBuf> = Vec::new();
            for path in removed {
                if !roots.iter().any(|root| path.starts_with(root)) { roots.push(path); }
            }
            let snapshot = tree_stamp(&dest);
            let mut steps = vec![UndoStep::Check { path: dest.clone(), stamp: snapshot.clone() }];
            steps.extend(roots.into_iter().map(|path| UndoStep::Transfer {
                src: dest.join(path.strip_prefix(src).expect("removed source entry")),
                dest: path,
                kind: TransferKind::Copy,
                as_placed: false,
            }));
            steps.push(UndoStep::Trash { path: dest.clone(), stamp: Some(snapshot) });
            undo_steps = Some(steps);
        }
    }
    let stamp = (kind == TransferKind::Copy || cloned).then(|| tree_stamp(&dest));
    if cloned {
        cx.prog.done.fetch_add(stamp.as_ref().map_or(0, |s| s.bytes), Ordering::Relaxed);
    }
    Ok((Placed { src: src.to_path_buf(), dest, stamp, undo_steps }, note))
}

/// Copy or move each (src, dest) pair. Moves try an exclusive rename first
/// (instant on one volume) and fall back to copy + verified delete across
/// volumes. Copies clone on APFS (whole folders in one call) and are staged
/// under a hidden name until complete. Never overwrites: `policy` says what a
/// taken name gets (Replace trashes the old item only once the new one is
/// complete). A cancel stops mid-file; the partial item is removed.
pub(crate) fn run_transfer(
    pairs: &[(PathBuf, PathBuf)],
    kind: TransferKind,
    policy: ConflictPolicy,
    prog: &JobProgress,
) -> TransferOutcome {
    let mut placed = Vec::new();
    let mut replaced = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut to_copy = Vec::new();
    for (src, dest) in pairs {
        if prog.cancel.load(Ordering::Relaxed) {
            break;
        }
        if let Err(e) = dest.parent().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))
            .and_then(|dir| validate_copy_destination(src, dir))
        {
            notes.push(place_error(kind == TransferKind::Move, src, dest, &e));
            continue;
        }
        // Across volumes nothing may be replaced before the copy is there.
        let rename = kind == TransferKind::Move
            && !hook_force_exdev()
            && (policy != ConflictPolicy::Replace || dest.parent().is_some_and(|dir| same_volume(src, dir)));
        if rename {
            match publish(dest, policy, &mut replaced, |d| rename_excl(src, d)) {
                Ok(d) => {
                    placed.push(Placed { src: src.clone(), dest: d, stamp: None, undo_steps: None });
                    continue;
                }
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
                Err(e) => {
                    notes.push(place_error(true, src, dest, &e));
                    continue;
                }
            }
        }
        to_copy.push((src, dest));
    }
    if !to_copy.is_empty() {
        let cx = CopyCtx { prog, clone: !hook_no_clone(), durable: kind == TransferKind::Move };
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for (src, _) in &to_copy {
                    add_sizes(src, prog, &stop);
                }
            });
            let mut swept = HashSet::new();
            for (src, dest) in &to_copy {
                if prog.cancel.load(Ordering::Relaxed) {
                    break;
                }
                match transfer_by_copy(src, dest, kind, policy, &cx, &mut swept, &mut replaced) {
                    Ok((p, note)) => {
                        placed.push(p);
                        notes.extend(note);
                    }
                    Err(Some(e)) => notes.push(e),
                    Err(None) => break,
                }
            }
            stop.store(true, Ordering::Relaxed);
        });
    }
    let err = match notes.len() {
        0 => None,
        1 => notes.pop(),
        n => Some(trf!("{error} (and {count} more)", error = notes[0], count = n - 1)),
    };
    TransferOutcome { placed, replaced, err }
}

// --- undo helpers ---

/// Reverse a partial move in dependency order. Stop on the first failure:
/// the complete destination must survive a failed restoration. Inverses of
/// completed steps are retained, so partial undo/redo remains reversible.
pub(crate) fn reverse_steps(steps: Vec<UndoStep>, prog: &JobProgress) -> (Vec<UndoStep>, Option<String>) {
    let mut inverse = Vec::new();
    for step in steps {
        if prog.cancel.load(Ordering::Relaxed) {
            return (inverse, Some(tr("Undo/redo cancelled; completed steps remain reversible").into()));
        }
        let (mut back, err) = match step {
            UndoStep::Check { path, stamp } => {
                if !stamp.complete || tree_stamp(&path) != stamp {
                    return (inverse, Some(trf!("“{name}” changed or couldn't be read; left in place", name = path_label(&path))));
                }
                (Vec::new(), None)
            }
            UndoStep::Transfer { src, dest, kind, as_placed } => {
                let mut out = run_transfer(&[(src, dest)], kind, ConflictPolicy::Skip, prog);
                if as_placed {
                    for p in &mut out.placed { p.stamp = Some(tree_stamp(&p.dest)); }
                }
                let err = out.err.or_else(|| out.placed.is_empty().then(|| tr("Couldn't restore item; kept the complete copy").into()));
                (transfer_undo_steps(kind, out.placed, as_placed), err)
            }
            UndoStep::Trash { path, stamp } => {
                let label = path_label(&path);
                let (trashed, _) = trash_unchanged(vec![(path, stamp)]);
                let err = trashed.is_empty().then(|| trf!("Couldn't undo “{label}”: changed, missing, or couldn't move to Trash", label = label));
                let back = trashed.into_iter().map(|(dest, src)| UndoStep::Transfer {
                    src, dest, kind: TransferKind::Move, as_placed: true,
                }).collect();
                (back, err)
            }
        };
        back.extend(inverse);
        inverse = back;
        if err.is_some() { return (inverse, err); }
    }
    (inverse, None)
}

/// Move `path` to the Trash; returns where it landed there (for undo).
pub(crate) fn trash_path(path: &Path) -> Option<PathBuf> {
    let ns_path = NSString::from_str(&path.to_string_lossy());
    let url = NSURL::fileURLWithPath(&ns_path);
    let fm = NSFileManager::defaultManager();
    let mut out = None;
    fm.trashItemAtURL_resultingItemURL_error(&url, Some(&mut out)).ok()?;
    Some(out.and_then(|u| u.path()).map(|p| PathBuf::from(p.to_string())).unwrap_or_default())
}

/// Move `paths` to the Trash, counting them in `prog`; a cancel stops before
/// the next one. Returns (original, where it is in the Trash) and what
/// couldn't be moved. An item already gone is neither.
pub(crate) fn trash_all(paths: &[PathBuf], prog: &JobProgress) -> (Vec<(PathBuf, PathBuf)>, Vec<PathBuf>) {
    let (mut moved, mut failed) = (Vec::new(), Vec::new());
    prog.items.store(true, Ordering::Relaxed);
    prog.add_total(paths.len() as u64);
    for p in paths {
        if prog.cancel.load(Ordering::Relaxed) {
            break;
        }
        if !is_gone(p) {
            match objc2::rc::autoreleasepool(|_| trash_for_undo(p)) {
                Some(t) => moved.push((p.clone(), t)),
                None => failed.push(p.clone()),
            }
        }
        prog.done.fetch_add(1, Ordering::Relaxed);
    }
    (moved, failed)
}

fn is_gone(p: &Path) -> bool {
    fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Delete `paths` for good, counting every file and folder in `prog`; a
/// cancel stops before the next one. Returns those that couldn't be deleted
/// (whole).
pub(crate) fn delete_all(paths: &[PathBuf], prog: &JobProgress) -> Vec<PathBuf> {
    prog.items.store(true, Ordering::Relaxed);
    let mut count = 0;
    let mut stack = paths.to_vec();
    while let Some(p) = stack.pop() {
        if prog.cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        count += 1;
        if fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            for e in fs::read_dir(&p).into_iter().flatten().flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    stack.push(e.path());
                } else {
                    count += 1;
                }
            }
        }
    }
    prog.add_total(count);
    let mut failed = Vec::new();
    for p in paths {
        let is_dir = match fs::symlink_metadata(p) {
            Ok(m) => m.is_dir(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => false,
        };
        let result = delete_tree(p, is_dir, prog);
        if prog.cancel.load(Ordering::Relaxed) {
            break;
        }
        if result.is_err() {
            failed.push(p.clone());
        }
    }
    failed
}

/// Delete one item and all in it, never following symlinks.
fn delete_tree(p: &Path, is_dir: bool, prog: &JobProgress) -> std::io::Result<()> {
    if prog.cancel.load(Ordering::Relaxed) {
        return Err(cancelled_error());
    }
    if is_dir {
        let inside = fs::read_dir(p)?
            .map(|e| e.and_then(|e| Ok((e.path(), e.file_type()?.is_dir()))))
            .collect::<std::io::Result<Vec<_>>>()?;
        match inside.iter().try_for_each(|(p, is_dir)| delete_tree(p, *is_dir, prog)) {
            Ok(()) => fs::remove_dir(p)?,
            // Nested too deep to name: std goes down folder by folder.
            Err(e) if e.raw_os_error() == Some(libc::ENAMETOOLONG) => fs::remove_dir_all(p)?,
            Err(e) => return Err(e),
        }
    } else {
        fs::remove_file(p)?;
    }
    prog.done.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
fn trash_for_undo(path: &Path) -> Option<PathBuf> {
    let dir = TEST_TRASH.with(|t| t.borrow().clone())?;
    let to = dir.join(format!("{}-{}", next_serial(), path.file_name()?.to_string_lossy()));
    rename_excl(path, &to).ok().map(|()| to)
}
#[cfg(not(test))]
fn trash_for_undo(path: &Path) -> Option<PathBuf> {
    trash_path(path)
}

/// Trash the items still as they were placed. Returns (original, where it
/// went) for what was trashed, and the items left in place: changed since, or
/// refused by the Trash.
pub(crate) fn trash_unchanged(items: Vec<(PathBuf, Option<TreeStamp>)>) -> (Vec<(PathBuf, PathBuf)>, Vec<PathBuf>) {
    let (mut trashed, mut changed) = (Vec::new(), Vec::new());
    for (p, stamp) in items {
        if fs::symlink_metadata(&p).is_err() {
            continue;
        }
        if !stamp.is_some_and(|s| s.complete && tree_stamp(&p) == s) {
            changed.push(p);
            continue;
        }
        // Our own copy, unchanged: a lock it took from its source is no
        // reason to keep it.
        let lock = lift_lock(&p);
        match trash_for_undo(&p) {
            Some(t) if !t.as_os_str().is_empty() => trashed.push((p, t)),
            Some(_) => {}
            None => {
                lock.put_back(&p);
                changed.push(p);
            }
        }
    }
    (trashed, changed)
}

/// Rename each (original, now) back to its original name, never clobbering.
/// Returns the pairs that went back.
pub(crate) fn revert_renames(pairs: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
    let back: Vec<_> = pairs.iter().rev().map(|(from, to)| (to.clone(), from.clone())).collect();
    rename_batch(&back).0.into_iter().map(|(to, from)| (from, to)).collect()
}
