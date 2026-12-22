//! Which folders Shuffle may read on its own. macOS asks the user before an
//! app reads Desktop, Documents, Downloads, a cloud drive and so on, and the
//! index, folder sizes and sidebar trees would trigger all of those questions
//! at launch. So background work leaves such a folder alone until the user has
//! opened it once; opening it is what makes macOS ask.

use crate::*;

/// Folders in the home directory that macOS guards itself, or that hold a
/// library it guards (Photos, Music, TV).
const HOME_FOLDERS: &[&str] = &["Desktop", "Documents", "Downloads", "Pictures", "Music", "Movies"];

/// One guarded folder per line, or `*` for all of them.
const OPENED_FILE: &str = "opened_folders.txt";
const ALL: &str = "*";

#[derive(Clone, Default)]
pub(crate) struct FolderAccess {
    home: PathBuf,
    /// Every folder counts as opened.
    all: bool,
    opened: HashSet<PathBuf>,
    /// The guarded folders that existed at launch.
    roots: Vec<PathBuf>,
}

impl FolderAccess {
    fn new(home: PathBuf, saved: &[String], providers: Vec<PathBuf>) -> Self {
        let mut roots: Vec<PathBuf> = HOME_FOLDERS.iter().map(|n| home.join(n)).collect();
        roots.push(home.join("Library/Mobile Documents"));
        roots.retain(|p| p.is_dir());
        roots.extend(providers);
        FolderAccess {
            home,
            all: saved.iter().any(|s| s == ALL),
            opened: saved.iter().filter(|s| *s != ALL).map(PathBuf::from).collect(),
            roots,
        }
    }

    /// The guarded folder `path` is or lies in, if any.
    fn guarded_root(&self, path: &Path) -> Option<PathBuf> {
        let mut names = path.strip_prefix(&self.home).ok()?.iter();
        let first = names.next()?;
        if HOME_FOLDERS.iter().any(|n| first == *n) {
            return Some(self.home.join(first));
        }
        let library = (first == "Library").then(|| self.home.join(first))?;
        let second = names.next()?;
        if second == "Mobile Documents" {
            return Some(library.join(second));
        }
        // Each cloud drive is guarded on its own.
        (second == "CloudStorage").then(|| names.next().map(|provider| library.join(second).join(provider)))?
    }

    /// Whether `path` is in a guarded folder the user hasn't opened yet.
    pub(crate) fn is_closed(&self, path: &Path) -> bool {
        !self.all && self.guarded_root(path).is_some_and(|r| !self.opened.contains(&r))
    }

    /// Whether everything under `dir` may be read: neither in nor above a
    /// guarded folder the user hasn't opened yet.
    fn may_walk(&self, dir: &Path) -> bool {
        self.all || !(self.is_closed(dir) || self.roots.iter().any(|r| r.starts_with(dir) && self.is_closed(r)))
    }

    /// The user opened `dir`. Returns true if that opened a guarded folder for
    /// the first time.
    fn open(&mut self, dir: &Path) -> bool {
        if !self.is_closed(dir) {
            return false;
        }
        self.guarded_root(dir).is_some_and(|r| self.opened.insert(r))
    }

    fn saved(&self) -> Vec<String> {
        if self.all {
            return vec![ALL.to_string()];
        }
        let mut v: Vec<String> = self.opened.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }
}

/// `None` until [`init_folder_access`]: nothing is held back.
static ACCESS: Mutex<Option<FolderAccess>> = Mutex::new(None);

/// Load the opened folders. An install from before this file existed has
/// already read (and been asked about) everything, so all of it stays open.
pub(crate) fn init_folder_access() {
    let has = |name: &str| config_file(name).is_some_and(|p| p.exists());
    let mut saved = read_string_list(OPENED_FILE);
    if !has(OPENED_FILE) {
        if has("session.txt") || has("last_dir.txt") {
            saved.push(ALL.to_string());
        }
        write_string_list(OPENED_FILE, &saved);
    }
    let home = home_dir();
    let providers = fs::read_dir(home.join("Library/CloudStorage"))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    *ACCESS.lock().unwrap() = Some(FolderAccess::new(home, &saved, providers));
}

/// The current state, for a background walk to consult.
pub(crate) fn folder_access() -> FolderAccess {
    ACCESS.lock().unwrap().clone().unwrap_or(FolderAccess { all: true, ..Default::default() })
}

/// See [`FolderAccess::is_closed`].
pub(crate) fn folder_closed(path: &Path) -> bool {
    ACCESS.lock().unwrap().as_ref().is_some_and(|a| a.is_closed(path))
}

/// See [`FolderAccess::may_walk`].
pub(crate) fn may_walk_folder(dir: &Path) -> bool {
    ACCESS.lock().unwrap().as_ref().is_none_or(|a| a.may_walk(dir))
}

/// Remember that the user opened `dir`. Returns true the first time, when the
/// index needs a rebuild to include it.
pub(crate) fn folder_opened(dir: &Path) -> bool {
    let mut access = ACCESS.lock().unwrap();
    let Some(a) = access.as_mut().filter(|a| a.is_closed(dir)) else { return false };
    let first = a.open(dir);
    write_string_list(OPENED_FILE, &a.saved());
    first
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_home(name: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("shuffle-access-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        for d in ["Documents/Work", "Downloads", "code/app", "Library/CloudStorage/Dropbox/Team"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        home
    }

    fn access(home: &Path, saved: &[String]) -> FolderAccess {
        FolderAccess::new(home.to_path_buf(), saved, vec![home.join("Library/CloudStorage/Dropbox")])
    }

    #[test]
    fn guarded_folders_stay_closed_until_opened() {
        let home = test_home("open");
        let mut a = access(&home, &[]);
        assert!(a.is_closed(&home.join("Documents")) && a.is_closed(&home.join("Documents/Work")));
        assert!(!a.is_closed(&home) && !a.is_closed(&home.join("code/app")) && !a.is_closed(Path::new("/Applications")));
        assert!(!a.may_walk(&home) && !a.may_walk(Path::new("/")), "walking home would enter Documents");
        assert!(a.may_walk(&home.join("code")));

        assert!(a.open(&home.join("Documents/Work")), "opening a subfolder opens its guarded folder");
        assert!(!a.open(&home.join("Documents")), "only the first time counts");
        assert!(!a.open(&home.join("code")));
        assert!(a.may_walk(&home.join("Documents")) && a.is_closed(&home.join("Downloads")));

        // Each cloud drive by itself, also one that appeared after launch.
        assert!(!a.may_walk(&home.join("Library")));
        a.open(&home.join("Library/CloudStorage/Dropbox"));
        assert!(a.may_walk(&home.join("Library")));
        assert!(a.is_closed(&home.join("Library/CloudStorage/Box/x")));

        a.open(&home.join("Downloads"));
        assert!(a.may_walk(&home), "folders that don't exist (Music here) hold nothing back");

        let again = access(&home, &a.saved());
        assert!(!again.is_closed(&home.join("Documents")) && again.is_closed(&home.join("Library/CloudStorage/Box")));
        let all = access(&home, &[ALL.to_string()]);
        assert!(all.may_walk(&home) && !all.is_closed(&home.join("Downloads")));
        assert_eq!(all.saved(), [ALL]);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn index_lists_closed_folders_without_reading_them() {
        let home = test_home("index");
        fs::write(home.join("Documents/secret.txt"), b"x").unwrap();
        fs::write(home.join("code/app/main.rs"), b"x").unwrap();
        let has = |a: &FolderAccess, p: &str| {
            FileIndex::build(home.clone(), a.clone()).entries.iter().any(|e| e.path == home.join(p))
        };
        let mut a = access(&home, &[]);
        assert!(has(&a, "code/app/main.rs"));
        assert!(has(&a, "Documents"), "the folder itself can still be found and opened");
        assert!(!has(&a, "Documents/secret.txt"));
        a.open(&home.join("Documents"));
        assert!(has(&a, "Documents/secret.txt"));
        let _ = fs::remove_dir_all(&home);
    }
}
