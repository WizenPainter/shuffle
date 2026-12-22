//! The sidebar's Favorites: the ones in Finder's own sidebar, in the same
//! order. macOS shares that list only through the deprecated LSSharedFileList
//! API, and only with a signed app bundle; when it gives nothing, the built-in
//! folders are listed instead.

use crate::*;
use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSString};
use std::ffi::c_void;

/// One row in the Favorites section.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Favorite {
    /// What hidden_favorites.txt stores: the slug of a standard folder (see
    /// [`SIDEBAR_FAVORITES`]), else the path.
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) path: PathBuf,
}

impl Favorite {
    fn new(path: PathBuf, finder_label: Option<String>) -> Self {
        let slug = SIDEBAR_FAVORITES.iter().copied().find(|slug| fav_path(slug) == path);
        match slug {
            Some(slug) => Favorite { id: slug.to_string(), label: localized_name(&path), path },
            None => Favorite {
                id: path.to_string_lossy().into_owned(),
                label: finder_label.filter(|l| !l.is_empty()).unwrap_or_else(|| path_label(&path)),
                path,
            },
        }
    }

    pub(crate) fn icon_key(&self) -> String {
        if self.id.starts_with('/') {
            self.id.clone()
        } else {
            fav_key(&self.id)
        }
    }
}

/// A folder's name in the user's language ("Documentos" for ~/Documents).
fn localized_name(path: &Path) -> String {
    let name = NSFileManager::defaultManager().displayNameAtPath(&NSString::from_str(&path.to_string_lossy()));
    if name.is_empty() { path_label(path) } else { name.to_string() }
}

/// Finder's list as Favorites, or the built-in ones if it has no folders.
/// AirDrop, Recents (a saved search) and files aren't folders to browse.
fn favorites_from(finder: Vec<(PathBuf, Option<String>)>) -> Vec<Favorite> {
    let mut out: Vec<Favorite> = Vec::new();
    for (path, label) in finder {
        let saved_search = path.extension().is_some_and(|e| e == "cannedSearch" || e == "savedSearch");
        if !saved_search && path.is_dir() && !out.iter().any(|f| f.path == path) {
            out.push(Favorite::new(path, label));
        }
    }
    if out.is_empty() {
        out = SIDEBAR_FAVORITES.iter().map(|slug| Favorite::new(fav_path(slug), None)).collect();
    }
    out
}

type Cached = Option<(Instant, Vec<Favorite>)>;
static FAVORITES: Mutex<Cached> = Mutex::new(None);
static SCANNING: AtomicBool = AtomicBool::new(false);

/// Every Favorite, hidden ones included. `render` calls this each frame, so
/// the list is cached and re-read on a background thread, like
/// `sidebar_locations`; only the very first call reads it in place.
pub(crate) fn sidebar_favorites() -> Vec<Favorite> {
    const TTL: Duration = Duration::from_secs(5);
    let cached = FAVORITES.lock().unwrap().clone();
    let Some((at, favorites)) = cached else {
        let favorites = favorites_from(finder_favorites());
        *FAVORITES.lock().unwrap() = Some((Instant::now(), favorites.clone()));
        return favorites;
    };
    if at.elapsed() > TTL && !SCANNING.swap(true, Ordering::SeqCst) {
        let favorites = favorites.clone();
        std::thread::spawn(move || {
            // Finder's list can't be read right now: keep what we have.
            let finder = objc2::rc::autoreleasepool(|_| finder_favorites());
            let fresh = if finder.is_empty() { favorites } else { favorites_from(finder) };
            *FAVORITES.lock().unwrap() = Some((Instant::now(), fresh));
            SCANNING.store(false, Ordering::SeqCst);
        });
    }
    favorites
}

/// The Favorites to list, without the ones hidden in Shuffle.
pub(crate) fn shown_favorites(all: Vec<Favorite>, hidden: &[String]) -> Vec<Favorite> {
    all.into_iter().filter(|f| !hidden.contains(&f.id)).collect()
}

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    static kLSSharedFileListFavoriteItems: *const c_void;
    fn LSSharedFileListCreate(allocator: *const c_void, list_type: *const c_void, options: *const c_void) -> *mut c_void;
    fn LSSharedFileListCopySnapshot(list: *const c_void, seed: *mut u32) -> *mut c_void;
    fn LSSharedFileListItemCopyDisplayName(item: *const c_void) -> *mut c_void;
    fn LSSharedFileListItemCopyResolvedURL(item: *const c_void, flags: u32, error: *mut *mut c_void) -> *mut c_void;
    fn CFRelease(cf: *const c_void);
}

/// kLSSharedFileListNoUserInteraction | kLSSharedFileListDoNotMountVolumes: a
/// Favorite on a server that isn't mounted is skipped, not connected to.
const RESOLVE_QUIETLY: u32 = 1 | 2;

/// The folders and files in Finder's sidebar Favorites, with their labels.
/// Empty if macOS won't say. The API is thread safe (since 10.5).
fn finder_favorites() -> Vec<(PathBuf, Option<String>)> {
    let mut out = Vec::new();
    // SAFETY: each Create/Copy result is null-checked and owned (+1): released
    // here or handed to Retained. CFArray, CFString and CFURL are toll-free
    // bridged to the NS types used, and the items stay alive in `items`.
    unsafe {
        let list = LSSharedFileListCreate(std::ptr::null(), kLSSharedFileListFavoriteItems, std::ptr::null());
        if list.is_null() {
            return out;
        }
        let mut seed = 0u32;
        let items: Option<Retained<NSArray>> = Retained::from_raw(LSSharedFileListCopySnapshot(list, &mut seed).cast());
        for item in items.iter().flat_map(|a| a.iter()) {
            let item = Retained::as_ptr(&item).cast::<c_void>();
            let url: Option<Retained<NSURL>> =
                Retained::from_raw(LSSharedFileListItemCopyResolvedURL(item, RESOLVE_QUIETLY, std::ptr::null_mut()).cast());
            let Some(path) = url.filter(|u| u.isFileURL()).and_then(|u| u.path()) else { continue };
            let label: Option<Retained<NSString>> = Retained::from_raw(LSSharedFileListItemCopyDisplayName(item).cast());
            out.push((PathBuf::from(path.to_string()), label.map(|l| l.to_string())));
        }
        CFRelease(list);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finder_order_and_labels_are_kept() {
        let dir = std::env::temp_dir().join(format!("shuffle-favs-{}", std::process::id()));
        fs::create_dir_all(dir.join("work")).unwrap();
        fs::create_dir_all(dir.join("Recents.cannedSearch")).unwrap();
        fs::write(dir.join("a.txt"), b"x").unwrap();
        let favs = favorites_from(vec![
            (dir.join("Recents.cannedSearch"), Some("Recents".into())),
            (dir.join("work"), Some("My Work".into())),
            (PathBuf::from("/Applications"), Some("Apps".into())),
            (dir.join("a.txt"), None),
            (dir.join("gone"), Some("Gone".into())),
            (dir.join("work"), Some("Again".into())),
            (dir.clone(), None),
        ]);
        let ids: Vec<&str> = favs.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, [dir.join("work").to_str().unwrap(), "applications", dir.to_str().unwrap()], "only folders, once, in order");
        assert_eq!(favs[0].label, "My Work");
        assert_eq!(favs[1].label, localized_name(Path::new("/Applications")), "a standard folder has its localized name");
        assert_eq!(favs[2].label, path_label(&dir), "no label: the folder's name");
        assert_eq!((favs[0].icon_key(), favs[1].icon_key()), (favs[0].id.clone(), fav_key("applications")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn built_in_folders_stand_in_for_an_empty_list() {
        let ids: Vec<String> = favorites_from(Vec::new()).into_iter().map(|f| f.id).collect();
        assert_eq!(ids, SIDEBAR_FAVORITES);
    }

    #[test]
    fn removed_favorites_drop_out_in_order_and_come_back() {
        let all = favorites_from(Vec::new());
        let ids = |hidden: &[String]| -> Vec<String> { shown_favorites(all.clone(), hidden).into_iter().map(|f| f.id).collect() };
        assert_eq!(ids(&[]).len(), SIDEBAR_FAVORITES.len(), "nothing hidden by default");
        let hidden = with_favorite_hidden(with_favorite_hidden(Vec::new(), "music", true), "movies", true);
        let hidden = with_favorite_hidden(hidden, "music", true);
        assert_eq!(hidden, vec!["movies".to_string(), "music".to_string()], "hiding twice keeps one entry");
        assert_eq!(ids(&hidden), ["applications", "desktop", "documents", "downloads", "pictures"]);
        let hidden = with_favorite_hidden(hidden, "music", false);
        assert!(ids(&hidden).contains(&"music".to_string()), "shown again");
    }

    /// macOS only answers a signed bundle, so copy the test binary into one
    /// (see the module docs) and run it with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn read_finder_favorites() {
        let found = finder_favorites();
        println!("{} from Finder", found.len());
        assert!(!found.is_empty());
        let shown = favorites_from(found.clone());
        println!("{} shown, {} standard", shown.len(), shown.iter().filter(|f| !f.id.starts_with('/')).count());
        assert!(shown.iter().all(|f| found.iter().any(|(p, _)| *p == f.path)), "not the fallback");
    }
}
