//! User shell scripts offered in the right-click menu.

use crate::*;

// ----- user shell-script actions (the "Scripts" extension point) -----

/// A user-provided shell-script action discovered in the Scripts folder. The
/// user drops an executable script there; Shuffle offers it in the right-click
/// menu for matching items and runs it with the selected paths as arguments.
pub(crate) struct ScriptAction {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    /// Type matchers (OR'd): `any`, `folder`/`file`, a kind word (image/video/
    /// pdf/…), or a bare extension (`png`).
    pub(crate) types: Vec<String>,
}

/// The folder scripts live in: `…/Application Support/Shuffle/actions`.
fn script_actions_dir() -> Option<PathBuf> {
    config_dir().map(|d| d.join("actions"))
}

/// A regular file the current user can execute (a runnable script).
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(m) => m.is_file() && (m.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

/// Match a `@shuffle.KEY: value` metadata line (case-insensitive key).
fn script_header_value(line: &str, key: &str) -> Option<String> {
    let prefix = format!("@shuffle.{key}:");
    line.to_lowercase()
        .starts_with(&prefix)
        .then(|| line[prefix.len()..].trim().to_string())
}

/// Read a script's leading metadata: display name (defaults to the file stem)
/// and the item types it applies to (defaults to `any`).
fn parse_script_header(path: &Path, fname: &str) -> (String, Vec<String>) {
    let mut name = fname.rsplit_once('.').map(|(s, _)| s).unwrap_or(fname).to_string();
    let mut types = vec!["any".to_string()];
    if let Ok(f) = fs::File::open(path) {
        for line in BufReader::new(f).lines().take(40).map_while(Result::ok) {
            let Some(rest) = line.trim().strip_prefix('#') else {
                continue;
            };
            let rest = rest.trim();
            if let Some(v) = script_header_value(rest, "name") {
                if !v.is_empty() {
                    name = v;
                }
            } else if let Some(v) = script_header_value(rest, "types") {
                let parsed: Vec<String> = v
                    .split(',')
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !parsed.is_empty() {
                    types = parsed;
                }
            }
        }
    }
    (name, types)
}

/// Scan the Scripts folder for executable actions. Cheap (small folder), called
/// when a context menu opens. Skips dotfiles, the README, and non-executables.
pub(crate) fn discover_script_actions() -> Vec<ScriptAction> {
    let Some(dir) = script_actions_dir() else {
        return Vec::new();
    };
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        let fname = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if fname.starts_with('.') || fname.eq_ignore_ascii_case("readme.md") {
            continue;
        }
        if !is_executable_file(&path) {
            continue;
        }
        let (name, types) = parse_script_header(&path, &fname);
        out.push(ScriptAction { name, path, types });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Whether a script action applies to an item of this name/kind.
pub(crate) fn script_action_applies(a: &ScriptAction, name: &str, is_dir: bool) -> bool {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase());
    a.types.iter().any(|t| match t.as_str() {
        "any" | "*" | "all" => true,
        "folder" | "dir" | "directory" => is_dir,
        "file" => !is_dir,
        other => match KindClass::from_word(other) {
            Some(k) => k.matches(name, is_dir),
            None => ext.as_deref() == Some(other),
        },
    })
}

/// Create the Scripts folder (and, on first creation, a README + a couple of
/// safe example scripts) and return its path. Idempotent.
pub(crate) fn ensure_scripts_dir() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dir = script_actions_dir()?;
    let fresh = !dir.exists();
    fs::create_dir_all(&dir).ok()?;
    if fresh {
        let readme = r#"# Shuffle — Script Actions

Drop an **executable** script in this folder and Shuffle shows it in the
right-click menu for matching items. The selected paths are passed as arguments
(`"$@"`), and also as `$SHUFFLE_PATHS` (newline-separated) with `$SHUFFLE_DIR`
set to the current folder.

Add an optional metadata header (any comment style) to control how it appears:

    # @shuffle.name: Optimize Image
    # @shuffle.types: png,jpg,jpeg      # extensions, or: image video audio pdf
    #                                   # doc archive code app folder file any

- No `name` → the file's name is used.
- No `types` → shows for everything (`any`).
- The file must be executable: `chmod +x "your script"`.

Turn the feature on in Settings → Script Actions.
"#;
        let _ = fs::write(dir.join("README.md"), readme);

        let copy_path = "#!/bin/bash\n# @shuffle.name: Copy Path\n# @shuffle.types: any\nprintf '%s' \"$1\" | pbcopy\n";
        let open_term = "#!/bin/bash\n# @shuffle.name: Open in Terminal\n# @shuffle.types: folder\nopen -a Terminal \"$1\"\n";
        for (fname, body) in [("Copy Path.sh", copy_path), ("Open in Terminal.sh", open_term)] {
            let p = dir.join(fname);
            if fs::write(&p, body).is_ok() {
                if let Ok(md) = fs::metadata(&p) {
                    let mut perm = md.permissions();
                    perm.set_mode(0o755);
                    let _ = fs::set_permissions(&p, perm);
                }
            }
        }
    }
    Some(dir)
}
