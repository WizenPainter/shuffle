//! Checking GitHub for a newer release and installing it in place.

use crate::*;

// --- Update check (GitHub "latest release" → dismissible banner) ---

/// The GitHub repo whose latest release drives the update banner.
const GITHUB_REPO: &str = "WizenPainter/shuffle";
/// The stable "always the newest DMG" download link (same one the website uses).
pub(crate) const DMG_URL: &str = "https://github.com/WizenPainter/shuffle/releases/latest/download/Shuffle.dmg";

/// Parse a version like "v0.2.3" / "0.2.3" into numeric components for
/// comparison. `Vec<u32>` compares lexicographically, so [0,2,4] > [0,2,3].
/// Non-numeric junk in a component parses as 0 rather than failing.
pub(crate) fn parse_version(s: &str) -> Vec<u32> {
    s.trim()
        .trim_start_matches(['v', 'V'])
        .split('.')
        .map(|p| {
            p.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        })
        .collect()
}

/// Pull a top-level string field out of a JSON blob without a JSON dependency:
/// find `"key"`, then the first `"..."` after the following `:`. Good enough for
/// GitHub's `tag_name`; not a general JSON parser.
fn json_string_field(body: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let after_key = &body[body.find(&pat)? + pat.len()..];
    let after_colon = &after_key[after_key.find(':')? + 1..];
    let open = after_colon.find('"')? + 1;
    let rest = &after_colon[open..];
    let close = rest.find('"')?;
    Some(rest[..close].to_string())
}

/// Ask GitHub for the newest release tag (like "v0.2.6"). Blocking network
/// call — run it off the render thread.
pub(crate) fn fetch_latest_tag() -> Option<String> {
    let out = Command::new("curl")
        .args([
            "-sL",
            "--max-time",
            "8",
            "-H",
            "Accept: application/vnd.github+json",
            &format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest"),
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let body = String::from_utf8_lossy(&out.stdout).into_owned();
    json_string_field(&body, "tag_name").map(|t| t.trim().to_string())
}

/// The Apple Developer Team that legitimately signs Shuffle. The self-updater
/// refuses to install a download signed by anyone else, so a tampered or
/// spoofed DMG can never replace the app.
const EXPECTED_TEAM_ID: &str = "Z69U4AQSH3";

/// A downloaded, mounted, and verified update, ready to be swapped in.
pub(crate) struct PreparedUpdate {
    pub(crate) dmg: PathBuf,
    pub(crate) mount: PathBuf,
    pub(crate) app: PathBuf,
}

impl PreparedUpdate {
    /// Unmount the update DMG (used on the error path).
    pub(crate) fn detach(&self) {
        let _ = Command::new("hdiutil")
            .args(["detach", "-quiet"])
            .arg(&self.mount)
            .status();
    }
}

/// The `.app` bundle the running process lives in (…/Shuffle.app), if it can be
/// located from the executable path.
pub(crate) fn current_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .find(|a| a.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
}

/// Download the latest DMG, mount it, and verify the app inside is notarized and
/// signed by our Team ID. Returns the mounted, verified update or a short reason
/// on failure. Runs entirely off the UI thread.
pub(crate) fn download_and_verify_update() -> Result<PreparedUpdate, String> {
    let dir = std::env::temp_dir().join("shuffle-update");
    let _ = fs::create_dir_all(&dir);
    let dmg = dir.join("Shuffle-latest.dmg");

    // Download (follow redirects, fail on HTTP errors, cap the time).
    let ok = Command::new("curl")
        .args(["-sL", "--fail", "--max-time", "180", "-o"])
        .arg(&dmg)
        .arg(DMG_URL)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        return Err(tr("couldn't download the update").to_string());
    }

    // Mount it read-only.
    let out = Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-noverify"])
        .arg(&dmg)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(tr("couldn't mount the update").to_string());
    }
    let mount = parse_hdiutil_mount(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| tr("couldn't find the mounted volume").to_string())?;

    let app = mount.join("Shuffle.app");
    let prepared = PreparedUpdate { dmg, mount, app: app.clone() };
    if !app.exists() {
        prepared.detach();
        return Err(tr("the update didn't contain Shuffle.app").to_string());
    }
    // Only install a download that is genuinely, verifiably ours.
    if let Err(e) = verify_app(&app) {
        prepared.detach();
        return Err(e);
    }
    Ok(prepared)
}

/// Confirm `app` has a valid signature, passes Gatekeeper (i.e. is notarized),
/// and is signed by our Team ID. Any of these failing aborts the update.
fn verify_app(app: &Path) -> Result<(), String> {
    let sig_ok = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(app)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !sig_ok {
        return Err(tr("the update's signature was invalid").to_string());
    }

    let gatekeeper_ok = Command::new("spctl")
        .args(["-a", "-t", "exec", "-vv"])
        .arg(app)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !gatekeeper_ok {
        return Err(tr("the update wasn't notarized by Apple").to_string());
    }

    // codesign prints the signing info to stderr.
    let info = Command::new("codesign")
        .args(["-dv", "--verbose=4"])
        .arg(app)
        .output()
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&info.stderr);
    let team_matches = text
        .lines()
        .any(|l| l.trim() == format!("TeamIdentifier={EXPECTED_TEAM_ID}"));
    if !team_matches {
        return Err(tr("the update was signed by an unexpected developer").to_string());
    }
    Ok(())
}

/// Parse `hdiutil attach` output for the `/Volumes/…` mount point (the volume
/// name may contain spaces, so take everything from `/Volumes/` to line end).
fn parse_hdiutil_mount(output: &str) -> Option<PathBuf> {
    output.lines().find_map(|line| {
        line.find("/Volumes/")
            .map(|i| PathBuf::from(line[i..].trim_end()))
    })
}

/// Write and launch a detached helper that waits for this process to quit, then
/// replaces the installed bundle with the verified update and relaunches it. If
/// the replace fails (e.g. no write permission), it falls back to opening the
/// DMG so the user can install by hand. We must do this from a separate process
/// because a running app can't overwrite its own executable.
pub(crate) fn launch_swap_and_relaunch(bundle: &Path, ready: &PreparedUpdate) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let pid = std::process::id();
    let script = std::env::temp_dir().join("shuffle-selfupdate.sh");
    // $1 DEST bundle  $2 SRC app  $3 MOUNT  $4 DMG  $5 PID  $6 fallback URL
    // The swap NEVER deletes the old bundle — it renames it into the Trash
    // (Sparkle-style). Hard-deleting an app reads as an uninstall to macOS,
    // which revokes its TCC privacy grants and makes the updated app re-ask
    // for every folder permission. A rename keeps the identity alive, so
    // grants carry over. Both renames are atomic on the same volume.
    let body = r#"#!/bin/bash
DEST="$1"; SRC="$2"; MOUNT="$3"; DMG="$4"; PID="$5"; URL="$6"
# Wait (up to ~20s) for the old app to exit before touching its bundle.
for _ in $(seq 1 200); do kill -0 "$PID" 2>/dev/null || break; sleep 0.1; done
TRASH="$HOME/.Trash"
OLD="$TRASH/Shuffle-old-$$.app"
ok=""
if ditto "$SRC" "$DEST.updnew" 2>/dev/null; then
  # Defensive: a quarantined copy would launch translocated (and re-prompt).
  xattr -dr com.apple.quarantine "$DEST.updnew" 2>/dev/null
  # Move the old app aside (Trash first, sibling rename as fallback)…
  if ! mv "$DEST" "$OLD" 2>/dev/null; then
    OLD="${DEST%.app}.updold.app"
    mv "$DEST" "$OLD" 2>/dev/null
  fi
  # …then the new one into place; roll the old back if that fails.
  if [ ! -e "$DEST" ] && mv "$DEST.updnew" "$DEST" 2>/dev/null; then
    ok=1
  else
    [ -d "$OLD" ] && [ ! -e "$DEST" ] && mv "$OLD" "$DEST" 2>/dev/null
  fi
fi
if [ -n "$ok" ]; then
  hdiutil detach "$MOUNT" -quiet 2>/dev/null
  rm -f "$DMG" 2>/dev/null
  # If the Trash move had failed, try once more now; never hard-delete it.
  case "$OLD" in
    "$TRASH"/*) : ;;
    *) mv "$OLD" "$TRASH/Shuffle-old-$$.app" 2>/dev/null ;;
  esac
  open "$DEST"
else
  rm -rf "$DEST.updnew" 2>/dev/null
  hdiutil detach "$MOUNT" -quiet 2>/dev/null
  open "$DMG" 2>/dev/null || open "$URL" 2>/dev/null
fi
"#;
    fs::write(&script, body).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&script, fs::Permissions::from_mode(0o755));

    Command::new("/bin/bash")
        .arg(&script)
        .arg(bundle)
        .arg(&ready.app)
        .arg(&ready.mount)
        .arg(&ready.dmg)
        .arg(pid.to_string())
        .arg(DMG_URL)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}
