//! Cloud drives (iCloud, Dropbox, ...): online-only files, and the cloudctl helper
//! that downloads or evicts them.

use crate::*;

/// Parent-side cap on one `cloudctl` run: the helper's own deadline (300 s for
/// a third-party download) plus slack. Only reached if the helper wedges.
pub(crate) const CLOUDCTL_DEADLINE: Duration = Duration::from_secs(330);

/// Run `cmd` to completion, but kill and reap it if it's still running after
/// `limit`. Returns `Err` with the helper's message (stderr) on failure, or a
/// timeout message.
pub(crate) fn run_with_deadline(mut cmd: Command, limit: Duration) -> Result<(), String> {
    use std::io::Read;
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Drain stderr on a thread so a chatty child can't block on a full pipe.
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if start.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let err = reader.join().unwrap_or_default();
    match status {
        None => Err(tr("timed out talking to the cloud provider").into()),
        Some(st) if st.success() => Ok(()),
        Some(_) => Err(err.trim().lines().last().unwrap_or("failed").to_string()),
    }
}

/// Path to the bundled `cloudctl` Swift helper (download/evict cloud files).
pub(crate) fn cloudctl_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let cand = exe.parent()?.join("cloudctl");
    cand.exists().then_some(cand)
}

/// A folder's visible entries → (size, mtime, online-only), for spotting when
/// a cloud provider has changed anything in it. Hidden files are skipped
/// (`.DS_Store` churns on its own and providers don't sync it).
pub(crate) type CloudFingerprint = BTreeMap<OsString, (u64, Option<SystemTime>, bool)>;

pub(crate) fn cloud_fingerprint(dir: &Path) -> CloudFingerprint {
    use std::os::macos::fs::MetadataExt;
    let mut out = BTreeMap::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name();
            if name.as_encoded_bytes().first() == Some(&b'.') || name == "Icon\r" {
                continue;
            }
            if let Ok(m) = fs::symlink_metadata(e.path()) {
                out.insert(name, (m.len(), m.modified().ok(), m.st_flags() & SF_DATALESS != 0));
            }
        }
    }
    out
}

/// How many entries differ (added, removed, or changed) between two snapshots.
pub(crate) fn fingerprint_diff(a: &CloudFingerprint, b: &CloudFingerprint) -> usize {
    let changed = a.iter().filter(|(k, v)| b.get(*k) != Some(v)).count();
    changed + b.keys().filter(|k| !a.contains_key(*k)).count()
}

/// Items in `dir` mid-download/upload, per the `cloudctl status` helper.
pub(crate) fn cloud_busy_count(tool: &Path, dir: &Path) -> usize {
    Command::new(tool)
        .arg("status")
        .arg(dir)
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().strip_prefix("busy ").and_then(|n| n.parse().ok()))
        .unwrap_or(0)
}

/// Friendly name of the cloud store holding `path` ("Dropbox", "OneDrive",
/// "iCloud Drive", …), for menu labels and sync notices.
pub(crate) fn cloud_provider_name(path: &Path) -> String {
    let cs = home_dir().join("Library/CloudStorage");
    match path.strip_prefix(&cs).ok().and_then(|r| r.components().next()) {
        Some(c) => pretty_cloud_name(&c.as_os_str().to_string_lossy()),
        None => "iCloud Drive".to_string(),
    }
}

/// Which cloud store `path` lives in, or `None` if it isn't under one. iCloud
/// Drive is `~/Library/Mobile Documents`; third-party File Provider stores live
/// under `~/Library/CloudStorage`.
pub(crate) fn cloud_kind(path: &Path) -> Option<CloudKind> {
    let home = home_dir();
    if path.starts_with(home.join("Library/Mobile Documents")) {
        return Some(CloudKind::ICloud);
    }
    if path.starts_with(home.join("Library/CloudStorage")) {
        return Some(CloudKind::Provider);
    }
    None
}
