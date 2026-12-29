//! Unit tests for the crate root and the modules split from it.

use super::*;

#[test]
fn closing_a_tab_keeps_the_active_one_and_the_strip_where_it_is() {
    let tabs = |n: usize| (0..n).map(|_| Tab::new(PathBuf::from("/"))).collect::<Vec<_>>();
    let pin = |active| TabPin { active, label: "x".into(), width: 300 };
    let mut p = Pane::with_tabs(tabs(5), ColumnWidths::default());
    p.active = 3;
    *p.tab_pinned.borrow_mut() = Some(pin(3));
    // Closing one before it: same tab active, and nothing to re-scroll for.
    p.remove_tab(0);
    assert_eq!((p.active, p.tab_pinned.borrow().clone()), (2, Some(pin(2))));
    // Closing one after it changes nothing.
    p.remove_tab(3);
    assert_eq!((p.active, p.tab_pinned.borrow().clone()), (2, Some(pin(2))));
    // Closing the active, last one falls back to its neighbour.
    p.remove_tab(2);
    assert_eq!((p.active, p.tabs.len()), (1, 2));
}

#[test]
fn the_active_tab_scrolls_into_view() {
    // Six 100pt tabs in a 300pt strip: 300 to scroll at most.
    let at = |offset: f32, tab: f32| tab_reveal_offset(offset, 300.0, tab * 100.0, tab * 100.0 + 100.0, 300.0);
    assert_eq!(at(0.0, 1.0), 0.0); // already in view: stays put
    assert_eq!(at(0.0, 3.0), -120.0); // just far enough, clear of the fade
    assert_eq!(at(0.0, 5.0), -300.0); // the last tab: all the way
    assert_eq!(at(-300.0, 1.0), -80.0); // back to the left
    assert_eq!(at(-300.0, 0.0), 0.0);
    // Everything fits: never scrolled.
    assert_eq!(tab_reveal_offset(-50.0, 0.0, 0.0, 100.0, 300.0), 0.0);
    // Wider than the strip: its start shows.
    assert_eq!(tab_reveal_offset(0.0, 300.0, 200.0, 600.0, 300.0), -180.0);
}

#[test]
fn tab_strip_fades_only_the_edges_with_more_tabs() {
    assert_eq!(tab_fades(0.0, 0.0), (false, false));
    assert_eq!(tab_fades(0.0, 200.0), (false, true));
    assert_eq!(tab_fades(-80.0, 200.0), (true, true));
    assert_eq!(tab_fades(-200.0, 200.0), (true, false));
}

/// A file name built to break out of an AppleScript string literal stays
/// plain data: it reaches the script unchanged and runs nothing.
#[test]
fn osascript_argv_keeps_file_names_out_of_the_script() {
    let dir = std::env::temp_dir().join(format!("shuffle-osa-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("pwned");
    let evil = format!("x\" & (do shell script \"touch {}\") & \".jpg", marker.display());
    let mut cmd = osascript_argv(&["return item 1 of argv"], &[OsStr::new(&evil)]);
    // The name is only ever an argument after the script, never in it.
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(args.last().map(String::as_str), Some(evil.as_str()));
    assert!(args[..args.len() - 1].iter().all(|a| !a.contains("do shell script")));
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), evil);
    assert!(!marker.exists(), "the file name ran as code");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_with_deadline_kills_a_stalled_child() {
    let mut slow = Command::new("/bin/sleep");
    slow.arg("30");
    let t = Instant::now();
    let r = run_with_deadline(slow, Duration::from_millis(300));
    assert!(r.unwrap_err().contains("timed out"));
    assert!(t.elapsed() < Duration::from_secs(5), "should not wait for the child");

    assert_eq!(run_with_deadline(Command::new("/usr/bin/true"), Duration::from_secs(5)), Ok(()));

    let mut bad = Command::new("/bin/sh");
    bad.args(["-c", "echo 'download: nope' >&2; exit 1"]);
    assert_eq!(run_with_deadline(bad, Duration::from_secs(5)), Err("download: nope".to_string()));
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("shuffle-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn entry(name: &str, is_dir: bool, size: u64, modified: Option<SystemTime>) -> Entry {
    Entry { name: name.into(), is_dir, size, modified, created: None, loaded: true, package: false, tag_colors: Vec::new() }
}

fn names(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|e| e.name.as_str()).collect()
}

fn nat_sorted(list: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = list.iter().map(|s| s.to_string()).collect();
    v.sort_by_cached_key(|n| NatKey::new(n));
    v
}

#[test]
fn compress_option_names_keeps_all_originals() {
    let d = scratch("zip-option-names");
    let names: Vec<String> = ["-m", "-T", "--", "ordinary.txt", "лапки\".txt"]
        .into_iter().map(String::from).collect();
    for name in &names { fs::write(d.join(name), name).unwrap(); }
    let archive = d.join("archive.zip");
    let status = zip_command(&d, &archive, &names).status().unwrap();
    assert!(status.success());
    let list = Command::new("unzip").args(["-Z1"]).arg(&archive).output().unwrap();
    let entries = String::from_utf8(list.stdout).unwrap();
    for name in &names {
        assert_eq!(fs::read_to_string(d.join(name)).unwrap(), *name);
        assert!(entries.lines().any(|line| line == name), "missing {name}");
    }
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn copy_rejects_actual_descendant_and_accepts_external_symlink() {
    let d = scratch("copy-descendant");
    let src = d.join("src");
    let outside = d.join("outside");
    fs::create_dir_all(src.join("inside")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(src.join("file"), "kept").unwrap();
    let alias = d.join("alias");
    let external = d.join("external");
    std::os::unix::fs::symlink(src.join("inside"), &alias).unwrap();
    std::os::unix::fs::symlink(&outside, &external).unwrap();
    // Check the engine boundary first with copying cancelled. On the old
    // implementation this fails safely, without entering recursive staging.
    let prog = JobProgress::default();
    prog.cancel.store(true, Ordering::Relaxed);
    let cx = CopyCtx { prog: &prog, clone: false, durable: false };
    assert_eq!(copy_item(&src, &alias.join("staged"), &cx, None).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput);
    TEST_NO_CLONE.set(true);
    for kind in [TransferKind::Copy, TransferKind::Move] {
        TEST_FORCE_EXDEV.set(true);
        let out = run_transfer(&[(src.clone(), alias.join("copy"))], kind,
            ConflictPolicy::Skip, &JobProgress::default());
        TEST_FORCE_EXDEV.set(false);
        assert!(out.placed.is_empty());
        assert!(out.err.as_deref().is_some_and(|e| e.contains("own descendant")));
        assert!(fs::read_dir(src.join("inside")).unwrap().next().is_none());
    }
    let out = run_transfer(&[(src.clone(), external.join("copy"))], TransferKind::Copy,
        ConflictPolicy::Skip, &JobProgress::default());
    TEST_NO_CLONE.set(false);
    assert!(out.err.is_none(), "{:?}", out.err);
    assert_eq!(fs::read_to_string(outside.join("copy/file")).unwrap(), "kept");
    // A source symlink itself is copied as a symlink, not walked.
    let out = run_transfer(&[(alias, outside.join("link"))], TransferKind::Copy,
        ConflictPolicy::Skip, &JobProgress::default());
    assert_eq!(out.placed.len(), 1);
    assert!(fs::symlink_metadata(outside.join("link")).unwrap().file_type().is_symlink());
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn undo_detects_each_edited_entry_beside_future_mtime() {
    let d = scratch("undo-future-mtime");
    let copy = d.join("copy");
    fs::create_dir(&copy).unwrap();
    fs::write(copy.join("future"), "x").unwrap();
    fs::write(copy.join("edited"), "old").unwrap();
    let future = fs::File::open(copy.join("future")).unwrap();
    future.set_modified(SystemTime::now() + Duration::from_secs(86_400)).unwrap();
    let stamp = tree_stamp(&copy);
    std::thread::sleep(Duration::from_millis(10));
    fs::write(copy.join("edited"), "NEW").unwrap();
    let (trashed, changed) = trash_unchanged(vec![(copy.clone(), Some(stamp))]);
    assert!(trashed.is_empty());
    assert_eq!(changed, vec![copy.clone()]);
    assert_eq!(fs::read_to_string(copy.join("edited")).unwrap(), "NEW");
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn cross_volume_move_reports_cleanup_permission_failure() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("cleanup-permission");
    let src = d.join("src");
    let dst = d.join("dst");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("kept"), "original").unwrap();
    fs::set_permissions(&src, fs::Permissions::from_mode(0o555)).unwrap();
    TEST_FORCE_EXDEV.set(true);
    let out = run_transfer(&[(src.clone(), dst.join("copy"))], TransferKind::Move,
        ConflictPolicy::Skip, &JobProgress::default());
    TEST_FORCE_EXDEV.set(false);
    fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.placed.len(), 1);
    assert!(src.join("kept").exists());
    assert!(out.err.is_some(), "cleanup failure must be visible");
    remove_staged(&d);
    assert!(!d.exists());
}

#[test]
fn unreadable_snapshot_never_authorizes_undo() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("unreadable-stamp");
    let copy = d.join("copy");
    fs::create_dir(&copy).unwrap();
    fs::write(copy.join("file"), "data").unwrap();
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o000)).unwrap();
    let stamp = tree_stamp(&copy);
    assert!(!stamp.complete);
    let (trashed, changed) = trash_unchanged(vec![(copy.clone(), Some(stamp))]);
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(trashed.is_empty());
    assert_eq!(changed, vec![copy.clone()]);
    assert_eq!(fs::read_to_string(copy.join("file")).unwrap(), "data");
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn partial_move_undo_redo_preserves_retained_sources() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("partial-undo");
    let src = d.join("src");
    let dest = d.join("dest");
    let trash = d.join("trash");
    fs::create_dir_all(src.join("locked")).unwrap();
    fs::create_dir(&trash).unwrap();
    fs::write(src.join("moved"), "moved data").unwrap();
    fs::write(src.join("locked/kept"), "retained data").unwrap();
    fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
    TEST_FORCE_EXDEV.set(true);
    let out = run_transfer(&[(src.clone(), dest.clone())], TransferKind::Move,
        ConflictPolicy::Skip, &JobProgress::default());
    TEST_FORCE_EXDEV.set(false);
    assert!(out.err.is_some());
    assert!(!src.join("moved").exists());
    assert!(src.join("locked/kept").exists());
    // A later edit to the retained source must survive undo and redo.
    fs::write(src.join("locked/kept"), "user edit").unwrap();
    let UndoOp::Steps(steps) = transfer_undo_op(TransferKind::Move, out.placed, false) else { panic!("partial move needs exact undo"); };
    TEST_TRASH.with(|t| *t.borrow_mut() = Some(trash));
    let (redo, err) = reverse_steps(steps, &JobProgress::default());
    assert!(err.is_none(), "{err:?}");
    assert!(!dest.exists());
    assert_eq!(fs::read_to_string(src.join("moved")).unwrap(), "moved data");
    assert_eq!(fs::read_to_string(src.join("locked/kept")).unwrap(), "user edit");
    let (undo, err) = reverse_steps(redo, &JobProgress::default());
    assert!(err.is_none(), "{err:?}");
    assert!(dest.join("moved").exists());
    assert!(!src.join("moved").exists());
    assert_eq!(fs::read_to_string(src.join("locked/kept")).unwrap(), "user edit");
    let (_, err) = reverse_steps(undo, &JobProgress::default());
    assert!(err.is_none(), "{err:?}");
    assert!(!dest.exists());
    TEST_TRASH.with(|t| *t.borrow_mut() = None);
    fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    remove_staged(&d);
    assert!(!d.exists());
}

#[test]
fn partial_move_undo_keeps_complete_copy_when_restore_is_blocked() {
    let d = scratch("partial-undo-conflict");
    let src = d.join("src");
    let dest = d.join("dest");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("removed"), "original").unwrap();
    fs::write(src.join("retained"), "old").unwrap();
    let retained = src.join("retained");
    TEST_BEFORE_DELETE.with(|h| *h.borrow_mut() = Some(Box::new(move || {
        fs::write(&retained, "changed during copy").unwrap();
    })));
    TEST_FORCE_EXDEV.set(true);
    let out = run_transfer(&[(src.clone(), dest.clone())], TransferKind::Move,
        ConflictPolicy::Skip, &JobProgress::default());
    TEST_FORCE_EXDEV.set(false);
    TEST_BEFORE_DELETE.with(|h| *h.borrow_mut() = None);
    assert!(out.err.is_some());
    fs::write(src.join("removed"), "newcomer").unwrap();
    let UndoOp::Steps(steps) = transfer_undo_op(TransferKind::Move, out.placed, false) else { panic!(); };
    let (inverse, err) = reverse_steps(steps, &JobProgress::default());
    assert!(err.is_some());
    assert!(inverse.is_empty());
    assert_eq!(fs::read_to_string(src.join("removed")).unwrap(), "newcomer");
    assert_eq!(fs::read_to_string(dest.join("removed")).unwrap(), "original");
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn read_only_folders_copy_move_and_rename() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("ro-folder");
    let ro = d.join("ro");
    fs::create_dir(&ro).unwrap();
    fs::write(ro.join("f"), "x").unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    // Copy (walked, as across volumes) keeps the read-only mode.
    TEST_NO_CLONE.set(true);
    let out = run_transfer(&[(ro.clone(), d.join("copy"))], TransferKind::Copy, ConflictPolicy::Skip, &JobProgress::default());
    TEST_NO_CLONE.set(false);
    assert!(out.err.is_none(), "{:?}", out.err);
    assert_eq!(mode(&d.join("copy")), 0o555);
    // Cloned copy too.
    let out = run_transfer(&[(ro.clone(), d.join("clone"))], TransferKind::Copy, ConflictPolicy::Skip, &JobProgress::default());
    assert!(out.err.is_none(), "{:?}", out.err);
    assert_eq!(mode(&d.join("clone")), 0o555);
    // Rename and move keep it as well.
    rename_excl(&ro, &d.join("renamed")).unwrap();
    assert_eq!(mode(&d.join("renamed")), 0o555);
    fs::create_dir(d.join("sub")).unwrap();
    rename_excl(&d.join("renamed"), &d.join("sub/moved")).unwrap();
    assert_eq!(mode(&d.join("sub/moved")), 0o555);
    remove_staged(&d);
}

#[test]
fn natural_sort_numbers_case_and_unicode() {
    // Digit runs compare numerically, not lexically.
    assert_eq!(nat_sorted(&["file10", "file2", "file1"]), ["file1", "file2", "file10"]);
    assert_eq!(nat_sorted(&["v1.10", "v1.9", "v1.2"]), ["v1.2", "v1.9", "v1.10"]);
    // Equal numbers: leading zeros only break the tie, deterministically.
    assert_eq!(nat_sorted(&["a1", "a01", "a001"]), ["a001", "a01", "a1"]);
    assert_eq!(nat_sorted(&["a01c", "a1b"]), ["a1b", "a01c"]);
    // Case-insensitive, with the raw name settling exact folds.
    assert_eq!(nat_sorted(&["banana", "Apple", "cherry"]), ["Apple", "banana", "cherry"]);
    assert_eq!(nat_sorted(&["readme", "README", "Readme"]), ["README", "Readme", "readme"]);
    // Non-ASCII names fold case too (Ö/ö sort together), numbers included.
    assert_eq!(nat_sorted(&["öl10", "Öl2", "ÖL1"]), ["ÖL1", "Öl2", "öl10"]);
    assert_eq!(nat_sorted(&["Ärger", "zebra", "ärger"]), ["zebra", "Ärger", "ärger"]);
    // Huge digit runs don't overflow.
    assert_eq!(
        nat_sorted(&["x99999999999999999999999", "x100000000000000000000000"]),
        ["x99999999999999999999999", "x100000000000000000000000"]
    );
    assert_eq!(natural_compare(b"abc", b"abc"), std::cmp::Ordering::Equal);
    assert_eq!(natural_compare(b"ab", b"abc"), std::cmp::Ordering::Less);
}

#[test]
fn group_by_kind_row_mapping() {
    let t = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1000));
    let mut v = vec![
        entry("b.pdf", false, 1, t),
        entry("a.png", false, 1, t),
        entry("dir", true, 0, t),
        entry("a.pdf", false, 1, t),
    ];
    sort_entries(&mut v, SortKey::Name, true);
    let marks = group_entries_by_kind(&mut v, false);
    // Broad categories in a fixed order: Folders, Images, PDF.
    assert_eq!(marks.iter().map(|m| m.1.as_str()).collect::<Vec<_>>(), ["Folders", "Images", "PDF"]);
    assert_eq!(marks.iter().map(|m| m.2).collect::<Vec<_>>(), [1, 1, 2]);
    let n: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(n, ["dir", "a.png", "a.pdf", "b.pdf"]);
    let mut tab = Tab::new(PathBuf::from("/"));
    tab.entries = v;
    set_active_prefs(Prefs { group_by_kind: true, ..Prefs::default() });
    tab.group_marks = marks;
    assert!(tab.grouped());
    assert_eq!(tab.rows_len(), 9);
    let refs: Vec<_> = (0..9).map(|r| tab.row_ref(r).unwrap()).collect();
    assert_eq!(
        refs,
        [
            RowRef::Header(0), RowRef::Entry(0),
            RowRef::Spacer, RowRef::Header(1), RowRef::Entry(1),
            RowRef::Spacer, RowRef::Header(2), RowRef::Entry(2), RowRef::Entry(3),
        ]
    );
    assert!(tab.row_ref(9).is_none());
    for e in 0..4 {
        assert_eq!(tab.row_ref(tab.entry_row(e)), Some(RowRef::Entry(e)));
    }
}

#[test]
fn sort_ties_break_by_natural_name_deterministically() {
    let t = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1000));
    let later = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(2000));
    let base = vec![
        entry("file10", false, 5, t),
        entry("File2", false, 5, t),
        entry("dir", true, 0, later),
        entry("file1", false, 9, t),
    ];
    // Any input order gives the same output, for every key and direction.
    for key in [SortKey::None, SortKey::Name, SortKey::Kind, SortKey::Modified, SortKey::Size] {
        for asc in [true, false] {
            let mut a = base.clone();
            let mut b: Vec<Entry> = base.iter().rev().cloned().collect();
            sort_entries(&mut a, key, asc);
            sort_entries(&mut b, key, asc);
            assert_eq!(names(&a), names(&b), "{:?} asc={asc}", key.label());
        }
    }
    let mut v = base.clone();
    sort_entries(&mut v, SortKey::None, true);
    assert_eq!(names(&v), ["dir", "file1", "File2", "file10"]);
    // Equal sizes keep natural A→Z even when sorting descending.
    sort_entries(&mut v, SortKey::Size, false);
    assert_eq!(names(&v), ["file1", "File2", "file10", "dir"]);
    sort_entries(&mut v, SortKey::Modified, false);
    assert_eq!(names(&v), ["dir", "file1", "File2", "file10"]);
    sort_entries(&mut v, SortKey::Name, false);
    assert_eq!(names(&v), ["file10", "File2", "file1", "dir"]);
}

#[test]
fn parallel_read_entries_matches_disk() {
    let d = scratch("par-read");
    for i in 0..300 {
        fs::write(d.join(format!("f{i}.txt")), vec![b'x'; i]).unwrap();
    }
    fs::create_dir(d.join("sub")).unwrap();
    let full = read_entries(&d);
    assert_eq!(full.len(), 301);
    assert!(full.iter().all(|e| e.loaded));
    // Folders first, then natural order.
    assert_eq!(full[0].name, "sub");
    assert!(full[0].is_dir);
    assert_eq!(names(&full[1..4]), ["f0.txt", "f1.txt", "f2.txt"]);
    assert_eq!(full[300].name, "f299.txt");
    for e in &full[1..] {
        let i: u64 = e.name[1..e.name.len() - 4].parse().unwrap();
        assert_eq!(e.size, i, "{}", e.name);
        assert!(e.modified.is_some());
    }
    // Same names and order as the cheap pass.
    assert_eq!(names(&full), names(&read_entries_fast(&d)));
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn caches_invalidate_on_fingerprint_change() {
    let d = scratch("cache-fp");
    let sub = d.join("sub");
    let file = d.join("a.txt");
    fs::create_dir(&sub).unwrap();
    fs::write(&file, "one").unwrap();
    let sub_mtime = fs::metadata(&sub).unwrap().modified().ok();
    folder_size_store(sub.clone(), sub_mtime, 42);
    info_cache_insert(file.clone(), gather_info(&file), fingerprint(&file));
    // Unchanged listing: both survive.
    validate_listing_caches(&d, &read_entries(&d));
    assert_eq!(folder_size_lookup(&sub), Some(42));
    assert!(lookup_info(&file).is_some());
    // A child added to `sub` bumps its mtime; the file grows in place.
    std::thread::sleep(Duration::from_millis(20));
    fs::write(sub.join("new"), "x").unwrap();
    fs::write(&file, "longer").unwrap();
    validate_listing_caches(&d, &read_entries(&d));
    assert_eq!(folder_size_lookup(&sub), None);
    assert!(lookup_info(&file).is_none());
    // Watcher-path invalidation drops every ancestor's total.
    folder_size_store(d.clone(), None, 7);
    folder_size_store(sub.clone(), None, 7);
    invalidate_path_caches(&sub.join("new"));
    assert_eq!((folder_size_lookup(&d), folder_size_lookup(&sub)), (None, None));
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn lru_evicts_least_recently_used() {
    let mut c: Lru<u32, u32> = Lru::new(8);
    for i in 0..8 {
        c.insert(i, i);
    }
    // Touch 0 so it's the most recent; inserting past the cap evicts the
    // oldest quarter (1 and 2), not 0.
    assert_eq!(c.get(&0), Some(&0));
    c.insert(100, 100);
    assert!(c.len() <= 8);
    assert_eq!(c.get(&0), Some(&0));
    assert_eq!(c.get(&1), None);
    assert_eq!(c.get(&100), Some(&100));
}

#[test]
fn anchor_falls_back_to_previous_row() {
    let old: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
    let alive = |keep: &'static [&'static str]| move |n: &str| keep.contains(&n);
    assert_eq!(fallback_anchor(&old, "c", alive(&["a", "b", "c", "d"])), AnchorFallback::Keep);
    // "c" deleted → the row above it.
    assert_eq!(fallback_anchor(&old, "c", alive(&["a", "b", "d"])), AnchorFallback::Move(1));
    // "b" and "c" deleted → still walks up past the gap.
    assert_eq!(fallback_anchor(&old, "c", alive(&["a", "d"])), AnchorFallback::Move(0));
    // Nothing above survives → the next row below.
    assert_eq!(fallback_anchor(&old, "a", alive(&["c", "d"])), AnchorFallback::Move(2));
    assert_eq!(fallback_anchor(&old, "b", alive(&[])), AnchorFallback::Clear);
    // An anchor the old listing never had (e.g. just created) is left be.
    assert_eq!(fallback_anchor(&old, "zz", alive(&["a"])), AnchorFallback::Keep);
}

#[test]
fn watcher_reports_new_and_growing_files() {
    let d = scratch("watch");
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let w = FolderWatcher::spawn(tx).expect("watcher");
    w.set(vec![d.clone()]);
    // Wait until the thread has the folder watched.
    let t0 = Instant::now();
    while !w.covered.lock().unwrap().contains(&d) {
        assert!(t0.elapsed() < Duration::from_secs(2), "watch never registered");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(200));
    let next_batch = |rx: &mut futures::channel::mpsc::UnboundedReceiver<FsBatch>| {
        let t0 = Instant::now();
        loop {
            if let Ok(b) = rx.try_recv() {
                return Some(b);
            }
            if t0.elapsed() > Duration::from_secs(2) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let f = d.join("download.part");
    fs::write(&f, "abc").unwrap();
    let b = next_batch(&mut rx).expect("no event for a new file within 2 s");
    assert!(b.dirs.contains(&d), "{b:?}");
    // Drain, then an in-place append (a growing download) reports too.
    std::thread::sleep(Duration::from_millis(300));
    while rx.try_recv().is_ok() {}
    {
        use std::io::Write;
        let mut h = fs::OpenOptions::new().append(true).open(&f).unwrap();
        h.write_all(b"more bytes").unwrap();
    }
    let b = next_batch(&mut rx).expect("no event for an in-place write within 2 s");
    assert!(b.dirs.contains(&d), "{b:?}");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn fit_fills_wide_panes_with_name() {
    let w = ColumnWidths::default().fit(1200.0);
    assert_eq!((w.kind, w.date, w.size), (165.0, 185.0, 90.0));
    assert_eq!(w.name, 1200.0 - 440.0);
}

#[test]
fn fit_shrinks_then_scrolls_never_hides() {
    // Squeezed but everything still fits above minimums.
    let w = ColumnWidths::default().fit(560.0);
    assert!(w.kind > 0.0 && w.date > 0.0 && w.size > 0.0);
    assert!((w.name + w.kind + w.date + w.size - 560.0).abs() < 0.01);
    assert!(w.name >= 180.0 - 0.01);
    // Narrower than the minimums: every column stays, at its minimum,
    // and the total overflows the pane (horizontal scroll).
    let w = ColumnWidths::default().fit(260.0);
    assert_eq!((w.name, w.kind, w.date, w.size), (180.0, 70.0, 110.0, 60.0));
    assert!(w.name + w.kind + w.date + w.size > 260.0);
    // Unmeasured pane: preferences untouched.
    assert_eq!(ColumnWidths::default().fit(0.0).name, 320.0);
}

#[test]
fn batch_plan_modes_and_conflicts() {
    let d = scratch("batch");
    let a = d.join("IMG_001.jpg");
    let b = d.join("IMG_002.jpg");
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    fs::write(d.join("taken.jpg"), "x").unwrap();
    let mut br = BatchRename {
        pane: 0,
        targets: vec![a.clone(), b.clone()],
        mode: BatchMode::Replace,
        a: "IMG_".into(),
        b: "Trip ".into(),
        field: 0,
        after: true,
    };
    let names: Vec<String> = br.plan().iter().map(|(_, t, _)| path_label(t)).collect();
    assert_eq!(names, ["Trip 001.jpg", "Trip 002.jpg"]);

    br.mode = BatchMode::Number;
    br.a = "Beach".into();
    br.b = "7".into();
    let names: Vec<String> = br.plan().iter().map(|(_, t, _)| path_label(t)).collect();
    assert_eq!(names, ["Beach 7.jpg", "Beach 8.jpg"]);

    br.mode = BatchMode::Add;
    br.a = "-v2".into();
    let names: Vec<String> = br.plan().iter().map(|(_, t, _)| path_label(t)).collect();
    assert_eq!(names, ["IMG_001-v2.jpg", "IMG_002-v2.jpg"]);

    // Everything → the same name, or onto an existing file: blocked.
    br.mode = BatchMode::Replace;
    br.a = "IMG_00".into();
    br.b = "".into();
    br.targets = vec![a.clone()];
    br.a = "IMG_001".into();
    br.b = "taken".into();
    assert!(br.plan()[0].2.is_some());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn transfer_copy_move_and_no_clobber() {
    let d = scratch("xfer");
    let src = d.join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("sub/f.txt"), "hello").unwrap();
    std::os::unix::fs::symlink("sub/f.txt", src.join("link")).unwrap();
    let dst = d.join("dst");
    fs::create_dir(&dst).unwrap();
    let skip = ConflictPolicy::Skip;

    let prog = JobProgress::default();
    let out = run_transfer(&[(src.clone(), dst.join("copy"))], TransferKind::Copy, skip, &prog);
    assert!(out.err.is_none(), "{:?}", out.err);
    assert_eq!(out.placed.len(), 1);
    assert_eq!(fs::read_to_string(dst.join("copy/sub/f.txt")).unwrap(), "hello");
    assert!(fs::symlink_metadata(dst.join("copy/link")).unwrap().file_type().is_symlink());
    assert_eq!(prog.done.load(Ordering::Relaxed), 5);

    // Destination exists → skipped, nothing overwritten.
    let out = run_transfer(&[(src.clone(), dst.join("copy"))], TransferKind::Copy, skip, &prog);
    assert!(out.placed.is_empty() && out.err.is_some());

    // Same-volume move is a rename.
    let out = run_transfer(&[(src.clone(), dst.join("moved"))], TransferKind::Move, skip, &prog);
    assert_eq!(out.placed.len(), 1);
    assert!(!src.exists() && dst.join("moved/sub/f.txt").exists());

    // Cancelled before starting: nothing copied, no partial left behind.
    let cancelled = JobProgress::default();
    cancelled.cancel.store(true, Ordering::Relaxed);
    let out = run_transfer(&[(dst.join("moved"), dst.join("c2"))], TransferKind::Copy, skip, &cancelled);
    assert!(out.placed.is_empty() && !dst.join("c2").exists());
    assert!(partials(&dst).is_empty());
    let _ = fs::remove_dir_all(&d);
}

/// Leftover `.shuffle-partial-*` names in `dir`.
fn partials(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(STAGE_PREFIX))
        .collect()
}

#[test]
fn racing_transfers_never_clobber() {
    let d = scratch("race");
    let dst = d.join("dst");
    fs::create_dir(&dst).unwrap();
    let srcs: Vec<PathBuf> = (0..8)
        .map(|i| {
            let p = d.join(format!("s{i}"));
            fs::create_dir(&p).unwrap();
            fs::write(p.join("t.txt"), format!("writer {i}")).unwrap();
            p.join("t.txt")
        })
        .collect();
    let race = |kind: TransferKind, policy: ConflictPolicy| -> usize {
        let gate = std::sync::Barrier::new(srcs.len());
        std::thread::scope(|s| {
            let hs: Vec<_> = srcs
                .iter()
                .map(|src| {
                    let (gate, dest) = (&gate, dst.join("t.txt"));
                    s.spawn(move || {
                        gate.wait();
                        run_transfer(&[(src.clone(), dest)], kind, policy, &JobProgress::default()).placed.len()
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).sum()
        })
    };
    // Eight copies race for one name: exactly one wins, intact.
    assert_eq!(race(TransferKind::Copy, ConflictPolicy::Skip), 1);
    assert!(fs::read_to_string(dst.join("t.txt")).unwrap().starts_with("writer "));
    assert!(partials(&dst).is_empty());
    // Moves onto the now-taken name all fail and keep their sources.
    assert_eq!(race(TransferKind::Move, ConflictPolicy::Skip), 0);
    assert!(srcs.iter().all(|s| s.exists()));
    // Keep Both: everyone lands, each under its own name.
    fs::remove_file(dst.join("t.txt")).unwrap();
    assert_eq!(race(TransferKind::Copy, ConflictPolicy::KeepBoth), 8);
    let mut names: Vec<String> =
        fs::read_dir(&dst).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    let mut want: Vec<String> = std::iter::once("t.txt".to_string()).chain((2..=8).map(|n| format!("t {n}.txt"))).collect();
    want.sort();
    assert_eq!(names, want);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn failed_copy_never_appears_under_final_name() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("staged");
    let src = d.join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), "a").unwrap();
    fs::write(src.join("sub/locked.txt"), "secret").unwrap();
    fs::set_permissions(src.join("sub/locked.txt"), fs::Permissions::from_mode(0o000)).unwrap();
    let dst = d.join("dst");
    fs::create_dir(&dst).unwrap();
    TEST_NO_CLONE.set(true);
    let out = run_transfer(&[(src.clone(), dst.join("src"))], TransferKind::Copy, ConflictPolicy::Skip, &JobProgress::default());
    TEST_NO_CLONE.set(false);
    fs::set_permissions(src.join("sub/locked.txt"), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(out.placed.is_empty() && out.err.is_some());
    assert!(!dst.join("src").exists());
    assert!(partials(&dst).is_empty());
    // A dead process's partial is only swept once it's a day old.
    let stale = dst.join(format!("{STAGE_PREFIX}999999-0-x"));
    fs::create_dir(&stale).unwrap();
    sweep_stale_partials(&dst);
    assert!(stale.exists(), "too fresh to sweep");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn cancel_stops_mid_file() {
    let d = scratch("cancel");
    let big = d.join("big.bin");
    let size = 512u64 << 20;
    {
        let f = fs::File::create(&big).unwrap();
        f.set_len(size).unwrap();
    }
    let dst = d.join("dst");
    fs::create_dir(&dst).unwrap();
    let prog = JobProgress::default();
    TEST_NO_CLONE.set(true);
    let started = Instant::now();
    let out = std::thread::scope(|s| {
        s.spawn(|| {
            // Cancel as soon as the copy is visibly under way.
            while prog.done.load(Ordering::Relaxed) == 0 && started.elapsed() < Duration::from_secs(10) {
                std::thread::yield_now();
            }
            prog.cancel.store(true, Ordering::Relaxed);
        });
        run_transfer(&[(big.clone(), dst.join("big.bin"))], TransferKind::Copy, ConflictPolicy::Skip, &prog)
    });
    TEST_NO_CLONE.set(false);
    let done = prog.done.load(Ordering::Relaxed);
    assert!(out.placed.is_empty());
    assert!(done > 0 && done < size, "progress inside the file, stopped early: {done}");
    assert!(!dst.join("big.bin").exists());
    assert!(partials(&dst).is_empty());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn cross_volume_move_keeps_changed_sources() {
    let d = scratch("xvol");
    let make = |root: &Path| {
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.txt"), "aaa").unwrap();
        fs::write(root.join("b.txt"), "bbb").unwrap();
        fs::write(root.join("sub/c.txt"), "ccc").unwrap();
    };
    let dst = d.join("dst");
    fs::create_dir(&dst).unwrap();
    TEST_FORCE_EXDEV.set(true);

    // Clean copy + delete: everything arrives, the source is gone.
    let clean = d.join("clean");
    make(&clean);
    let out = run_transfer(&[(clean.clone(), dst.join("clean"))], TransferKind::Move, ConflictPolicy::Skip, &JobProgress::default());
    assert!(out.err.is_none(), "{:?}", out.err);
    assert!(!clean.exists());
    assert_eq!(fs::read_to_string(dst.join("clean/sub/c.txt")).unwrap(), "ccc");

    // A source edited mid-move is kept (and so is its folder).
    let src = d.join("src");
    make(&src);
    let a = src.join("a.txt");
    TEST_BEFORE_DELETE.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            std::thread::sleep(Duration::from_millis(5));
            fs::write(&a, "edited during the move").unwrap();
        }))
    });
    let out = run_transfer(&[(src.clone(), dst.join("src"))], TransferKind::Move, ConflictPolicy::Skip, &JobProgress::default());
    TEST_BEFORE_DELETE.with(|h| *h.borrow_mut() = None);
    TEST_FORCE_EXDEV.set(false);
    assert_eq!(out.placed.len(), 1);
    assert!(out.err.as_deref().is_some_and(|e| e.contains("changed during the move")), "{:?}", out.err);
    assert_eq!(fs::read_to_string(dst.join("src/a.txt")).unwrap(), "aaa");
    assert_eq!(fs::read_to_string(dst.join("src/sub/c.txt")).unwrap(), "ccc");
    assert_eq!(fs::read_to_string(src.join("a.txt")).unwrap(), "edited during the move");
    assert!(!src.join("b.txt").exists() && !src.join("sub").exists());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn folder_metadata_survives_copy() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let d = scratch("meta");
    let src = d.join("src");
    fs::create_dir_all(src.join("inner")).unwrap();
    fs::write(src.join("inner/f.txt"), "x").unwrap();
    let set_mtime = |p: &Path, secs: i64| {
        let c = c_path(p).unwrap();
        let ts = [libc::timespec { tv_sec: secs, tv_nsec: 0 }, libc::timespec { tv_sec: secs, tv_nsec: 0 }];
        assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), ts.as_ptr(), 0) }, 0);
    };
    let c = c_path(&src).unwrap();
    let (xname, val) = (c"com.shuffle.test", b"kept");
    assert_eq!(
        unsafe { libc::setxattr(c.as_ptr(), xname.as_ptr(), val.as_ptr().cast(), val.len(), 0, 0) },
        0
    );
    fs::set_permissions(&src, fs::Permissions::from_mode(0o750)).unwrap();
    set_mtime(&src.join("inner"), 978_307_200); // 2001-01-01
    set_mtime(&src, 1_000_000_000);
    let dst = d.join("dst");
    fs::create_dir(&dst).unwrap();
    // Walked (no clone) and cloned copies alike.
    for (no_clone, name) in [(true, "walked"), (false, "cloned")] {
        TEST_NO_CLONE.set(no_clone);
        let out = run_transfer(&[(src.clone(), dst.join(name))], TransferKind::Copy, ConflictPolicy::Skip, &JobProgress::default());
        TEST_NO_CLONE.set(false);
        assert!(out.err.is_none(), "{:?}", out.err);
        let copy = dst.join(name);
        let md = fs::metadata(&copy).unwrap();
        assert_eq!(md.mode() & 0o777, 0o750, "{name}");
        assert_eq!(md.mtime(), 1_000_000_000, "{name}");
        assert_eq!(fs::metadata(copy.join("inner")).unwrap().mtime(), 978_307_200, "{name}");
        let mut buf = [0u8; 16];
        let cc = c_path(&copy).unwrap();
        let n = unsafe { libc::getxattr(cc.as_ptr(), xname.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0) };
        assert_eq!(&buf[..n.max(0) as usize], b"kept", "{name}");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn undo_redo_round_trips() {
    let d = scratch("undo");
    let trash = d.join("trash");
    fs::create_dir(&trash).unwrap();
    TEST_TRASH.with(|t| *t.borrow_mut() = Some(trash.clone()));
    let dst = d.join("dst");
    fs::create_dir(&dst).unwrap();
    fs::write(d.join("f.txt"), "original").unwrap();

    // Copy → undo trashes the untouched copy → redo puts it back.
    let out = run_transfer(&[(d.join("f.txt"), dst.join("f.txt"))], TransferKind::Copy, ConflictPolicy::Skip, &JobProgress::default());
    let UndoOp::Placed(items) = transfer_undo_op(TransferKind::Copy, out.placed, false) else { panic!() };
    let (trashed, changed) = trash_unchanged(items);
    assert!(changed.is_empty() && trashed.len() == 1 && !dst.join("f.txt").exists());
    let back: Vec<_> = trashed.into_iter().map(|(orig, now)| (now, orig)).collect();
    let mut out = run_transfer(&back, TransferKind::Move, ConflictPolicy::Skip, &JobProgress::default());
    for p in &mut out.placed {
        p.stamp.get_or_insert_with(|| tree_stamp(&p.dest));
    }
    assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "original");
    // Edited since → undo leaves it alone.
    let UndoOp::Placed(items) = transfer_undo_op(TransferKind::Move, out.placed, true) else { panic!() };
    std::thread::sleep(Duration::from_millis(10));
    fs::write(dst.join("f.txt"), "edited!!").unwrap();
    let (trashed, changed) = trash_unchanged(items);
    assert!(trashed.is_empty() && changed.len() == 1 && dst.join("f.txt").exists());

    // A batch that swapped two names reverts, and the inverse redoes it.
    let (a, b) = (d.join("a"), d.join("b"));
    fs::write(&a, "was b").unwrap();
    fs::write(&b, "was a").unwrap();
    let swapped = vec![(a.clone(), b.clone()), (b.clone(), a.clone())];
    let done = revert_renames(&swapped);
    assert_eq!(done.len(), 2);
    assert_eq!(fs::read_to_string(&a).unwrap(), "was a");
    let inverse: Vec<_> = done.into_iter().map(|(from, to)| (to, from)).collect();
    assert_eq!(revert_renames(&inverse).len(), 2);
    assert_eq!(fs::read_to_string(&a).unwrap(), "was b");

    // Undoing a rename never clobbers whatever took the old name since.
    let (x, y) = (d.join("x"), d.join("y"));
    fs::write(&y, "renamed").unwrap();
    fs::write(&x, "newcomer").unwrap();
    assert!(revert_renames(&[(x.clone(), y.clone())]).is_empty());
    assert_eq!(fs::read_to_string(&x).unwrap(), "newcomer");
    assert_eq!(fs::read_to_string(&y).unwrap(), "renamed");
    // Case-only renames are staged, not refused.
    let (lower, upper) = (d.join("case.txt"), d.join("CASE.txt"));
    fs::write(&lower, "c").unwrap();
    rename_no_clobber(&lower, &upper).unwrap();
    assert!(fs::read_dir(&d).unwrap().flatten().any(|e| e.file_name() == "CASE.txt"));
    TEST_TRASH.with(|t| *t.borrow_mut() = None);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn keep_both_names() {
    assert_eq!(keep_both_name("alpha.txt", 1), "alpha 2.txt");
    assert_eq!(keep_both_name("alpha.txt", 2), "alpha 3.txt");
    assert_eq!(keep_both_name("alpha 2.txt", 1), "alpha 3.txt");
    assert_eq!(keep_both_name("Folder", 1), "Folder 2");
    assert_eq!(keep_both_name(".hidden", 1), ".hidden 2");
    assert_eq!(keep_both_name("x copy", 1), "x copy 2");
    assert_eq!(keep_both_name("v 01.txt", 1), "v 01 2.txt");
    let d = scratch("keepboth");
    fs::write(d.join("n.txt"), "1").unwrap();
    let dst = d.join("dst");
    fs::create_dir(&dst).unwrap();
    let pairs = vec![(d.join("n.txt"), dst.join("n.txt")), (d.join("n.txt"), dst.join("n.txt"))];
    let out = run_transfer(&pairs, TransferKind::Copy, ConflictPolicy::KeepBoth, &JobProgress::default());
    let names: Vec<_> = out.placed.iter().map(|p| path_label(&p.dest)).collect();
    assert_eq!(names, ["n.txt", "n 2.txt"]);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn mode_and_digits_formatting() {
    assert_eq!(mode_string(0o755, true), "drwxr-xr-x (755)");
    assert_eq!(mode_string(0o640, false), "-rw-r----- (640)");
    assert_eq!(group_digits(1234567), "1,234,567");
    assert_eq!(group_digits(12), "12");
}

#[test]
fn preview_content_kinds() {
    let d = scratch("preview");
    fs::write(d.join("main.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
    fs::write(d.join("notes.md"), "# Title\n\nSome **bold** and `code`.\n\n- one\n- two\n").unwrap();
    fs::write(d.join("data.csv"), "name,qty\n\"Smith, J\",3\n\"say \"\"hi\"\"\",4\n").unwrap();
    fs::write(d.join("blob.bin"), [0u8, 159, 146, 150, 0, 1, 2]).unwrap();
    fs::create_dir(d.join("sub")).unwrap();
    fs::write(d.join("sub/a.txt"), "a").unwrap();

    match build_preview_content(&d.join("main.rs"), true) {
        PreviewContent::Text { lines, truncated } => {
            assert_eq!(lines.len(), 3);
            assert!(!truncated);
            assert!(!lines[0].spans.is_empty(), "Rust should be highlighted");
            assert_eq!(lines[1].text.as_ref(), "    println!(\"hi\");");
        }
        _ => panic!("expected text"),
    }
    match build_preview_content(&d.join("notes.md"), false) {
        PreviewContent::Markdown(b) => {
            assert!(matches!(&b[0], MdBlock::Heading(1, t) if t.text == "Title"));
            assert!(matches!(&b[1], MdBlock::Para(t) if t.text == "Some bold and code." && t.spans.len() == 2));
            assert!(b.iter().filter(|x| matches!(x, MdBlock::Item(..))).count() == 2);
        }
        _ => panic!("expected markdown"),
    }
    match build_preview_content(&d.join("data.csv"), false) {
        PreviewContent::Table { rows, .. } => {
            assert_eq!(rows[1], vec!["Smith, J".to_string(), "3".to_string()]);
            assert_eq!(rows[2][0], "say \"hi\"");
        }
        _ => panic!("expected table"),
    }
    assert!(read_text_prefix(&d.join("blob.bin")).is_none());
    match build_preview_content(&d, false) {
        PreviewContent::Listing { total, items, archive } => {
            assert!(!archive);
            assert_eq!(total, 5);
            assert_eq!(items[0], ("sub".to_string(), true), "folders first");
        }
        _ => panic!("expected listing"),
    }
    // zip listing via zipinfo.
    let zip = d.join("a.zip");
    Command::new("zip").current_dir(&d).args(["-q", "-r"]).arg(&zip).arg("sub").status().unwrap();
    match build_preview_content(&zip, false) {
        PreviewContent::Listing { archive: true, items, .. } => {
            assert!(items.iter().any(|(n, _)| n == "sub/a.txt"));
        }
        _ => panic!("expected archive listing"),
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn ql_thumbnail_renders_in_process() {
    let d = scratch("qlthumb");
    let png = d.join("red.png");
    image::RgbaImage::from_pixel(64, 48, image::Rgba([255, 0, 0, 255])).save(&png).unwrap();
    let img = ql_thumbnail(&png, 512.0).expect("QuickLook thumbnail");
    let s = img.size(0);
    assert!(s.width.0 > 0 && s.height.0 > 0);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn pdf_meta_and_cg_render() {
    let d = scratch("pdf");
    let txt = d.join("doc.txt");
    let body: String = (0..400).map(|i| format!("line {i}\n")).collect();
    fs::write(&txt, body).unwrap();
    let out = Command::new("/usr/sbin/cupsfilter").arg(&txt).output().unwrap();
    let pdf = d.join("doc.pdf");
    fs::write(&pdf, out.stdout).unwrap();
    let meta = pdf_meta(&pdf).expect("meta");
    assert!(meta.count >= 2, "multi-page: {}", meta.count);
    assert!(meta.h > meta.w, "portrait page");
    let img = render_pdf_page_cg(&pdf, 1, 700).expect("render page 2");
    let s = img.size(0);
    assert_eq!(s.width.0, 700);
    assert!((s.height.0 as f64 - 700.0 * meta.h / meta.w).abs() <= 1.0);
    assert!(render_pdf_page_cg(&pdf, meta.count + 5, 700).is_none());
    assert_eq!(pdf_width_bucket(300.0), 700);
    assert_eq!(pdf_width_bucket(600.0), 1400);
    assert_eq!(pdf_width_bucket(5000.0), 2800);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn media_detection_and_details() {
    assert_eq!(media_kind(Path::new("a/clip.MOV")), Some(true));
    assert_eq!(media_kind(Path::new("song.m4a")), Some(false));
    assert_eq!(media_kind(Path::new("doc.pdf")), None);
    assert_eq!(format_duration(65.2), "1:05");
    assert_eq!(format_duration(3725.4), "1:02:05");
    let d = scratch("media");
    let aiff = d.join("hello.aiff");
    let ok = Command::new("say").arg("-o").arg(&aiff).arg("hello").status().map(|s| s.success()).unwrap_or(false);
    if ok {
        match build_preview_content(&aiff, false) {
            PreviewContent::Media { video, playable, .. } => assert!(!video && playable),
            _ => panic!("expected media"),
        }
    }
    match build_preview_content(&d.join("x.mkv").tap_write(), false) {
        PreviewContent::Media { playable, .. } => assert!(!playable),
        _ => panic!("expected media"),
    }
    let _ = fs::remove_dir_all(&d);
}

trait TapWrite {
    fn tap_write(self) -> Self;
}
impl TapWrite for PathBuf {
    fn tap_write(self) -> Self {
        fs::write(&self, b"not really a video").unwrap();
        self
    }
}

#[test]
fn pretty_keystroke_handles_minus() {
    assert_eq!(pretty_keystroke("cmd--"), "⌘-");
    assert_eq!(pretty_keystroke("cmd-shift-z"), "⌘⇧Z");
    assert_eq!(pretty_keystroke("-"), "-");
    assert_eq!(pretty_keystroke("f1"), "F1");
}

#[test]
fn context_menu_root_never_moves_for_its_flyout() {
    let item = || MenuNode::Disabled("x".into());
    let tags = MenuNode::Sub { label: "Tags".into(), items: (0..8).map(|_| item()).collect() };
    let mut nodes: Vec<MenuNode> = (0..10).map(|_| item()).collect();
    nodes.push(tags);
    nodes.push(item());
    let win = (1100.0, 720.0);
    // Opened near the bottom: root is clamped up by its own height only.
    let closed = menu_layout(win, (300.0, 650.0), &nodes, None);
    let open = menu_layout(win, (300.0, 650.0), &nodes, Some(10));
    assert_eq!((closed.root_x, closed.root_y), (open.root_x, open.root_y), "opening the flyout moved the root");
    let root_h = 12.0 * MENU_ROW_H + 10.0;
    assert!(closed.root_y + root_h <= 720.0 - 8.0 + 0.01);
    // The tall flyout slid up to fit inside the window.
    let fly_h = 8.0 * MENU_ROW_H + 10.0;
    let off = open.fly_off.unwrap();
    assert!(open.root_y + off + fly_h <= 720.0 - 8.0 + 0.01);
    assert!(off < 10.0 * MENU_ROW_H, "flyout should slide up from its parent row");
    // Near the right edge the flyout flips to the left.
    assert!(menu_layout(win, (1000.0, 100.0), &nodes, Some(10)).flip);
    assert!(!menu_layout(win, (200.0, 100.0), &nodes, Some(10)).flip);
}

#[test]
fn keymap_conflicts() {
    let mut k = Keymap::defaults();
    // Defaults are conflict-free (⌘A in the palette and the browser is
    // fine: different contexts).
    for a in KeyAction::ALL {
        let (others, fixed) = k.conflicts(*a);
        assert!(others.is_empty() && fixed.is_none(), "{} conflicts by default", a.key());
    }
    k.set(KeyAction::Duplicate, Some("cmd-c".into()));
    assert!(k.conflicts(KeyAction::CopyFiles).0 == vec![KeyAction::Duplicate]);
    k.set(KeyAction::GetInfo, Some("space".into()));
    assert!(k.conflicts(KeyAction::GetInfo).1.is_some());
}

#[test]
fn session_keys_roundtrip() {
    for v in [ViewMode::List, ViewMode::Icons, ViewMode::Columns, ViewMode::Gallery] {
        assert!(view_mode_from_key(view_mode_key(v)) == Some(v));
    }
    for k in [SortKey::None, SortKey::Name, SortKey::Kind, SortKey::Modified, SortKey::Created, SortKey::Size] {
        assert!(sort_key_from_name(sort_key_name(k)) == Some(k));
    }
}

/// A synthetic index rooted at `/u` (paths given relative to it).
fn test_index(paths: &[(&str, bool)]) -> FileIndex {
    let root = PathBuf::from("/u");
    FileIndex {
        entries: paths
            .iter()
            .map(|&(p, is_dir)| IndexEntry::new(&root, root.join(p), is_dir))
            .collect(),
        root,
        partial: false,
    }
}

/// Home-relative paths of the hits for `q`, best first.
fn hits(index: &FileIndex, q: &str) -> Vec<String> {
    index
        .search(q, 10, &Frecency::default())
        .into_iter()
        .map(|h| h.path.strip_prefix("/u").unwrap().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn search_multi_term_any_order() {
    let index = test_index(&[
        ("Projects/shuffle/src/main.rs", false),
        ("Projects/other/main.rs", false),
        ("Projects/shuffle/README.md", false),
    ]);
    for q in ["main shuffle", "shuffle main", "src shuf main"] {
        assert_eq!(hits(&index, q), vec!["Projects/shuffle/src/main.rs"], "{q}");
    }
}

#[test]
fn search_name_terms_outrank_path_terms() {
    let index = test_index(&[
        ("a/b/c/report/notes.txt", false),
        ("deep/er/still/report.txt", false),
    ]);
    // "report" hits the second's basename (one tier up) despite depth.
    assert_eq!(hits(&index, "report")[0], "deep/er/still/report.txt");
    // A path term narrows to files under a matching folder.
    assert_eq!(hits(&index, "report notes"), vec!["a/b/c/report/notes.txt"]);
}

#[test]
fn search_ignores_scattered_matches() {
    let index = test_index(&[
        (
            "books/(Mathematics, Finance and Risk) Mark S. Joshi - The Concepts \
                 and Practice of Mathematical Finance (2008).pdf",
            false,
        ),
        ("Documents/Projects/finder2/src/main.rs", false),
        ("Documents/Projects/finder2/src", true),
        ("projects", true),
    ]);
    assert_eq!(hits(&index, "finder2 main.rs"), vec!["Documents/Projects/finder2/src/main.rs"]);
    // A path-shaped single term matches the path, with no typo noise.
    assert_eq!(hits(&index, "projects/finder2/src")[0], "Documents/Projects/finder2/src");
    // Real abbreviations still count.
    assert_eq!(hits(&index, "fndr2")[0], "Documents/Projects/finder2/src");
}

#[test]
fn search_fzf_operators() {
    let index = test_index(&[
        ("a/notes.md", false),
        ("a/notes.txt", false),
        ("a/old-notes.md", false),
        ("old/todo.md", false),
    ]);
    let sorted = |q: &str| {
        let mut v = hits(&index, q);
        v.sort();
        v
    };
    assert_eq!(sorted("notes !old"), vec!["a/notes.md", "a/notes.txt"]);
    assert_eq!(sorted("^notes"), vec!["a/notes.md", "a/notes.txt"]);
    assert_eq!(sorted("notes md$"), vec!["a/notes.md", "a/old-notes.md"]);
    assert_eq!(hits(&index, "'d-no"), vec!["a/old-notes.md"]);
    // Negation only: nothing to rank.
    assert!(hits(&index, "!old").is_empty());
}

#[test]
fn search_folds_nfd_and_nfc() {
    let index = test_index(&[
        ("Docs/cafe\u{301}.txt", false), // NFD, as macOS stores it
        ("Docs/Me\u{301}xico", true),
        ("Docs/plain.txt", false),
    ]);
    assert_eq!(hits(&index, "café"), vec!["Docs/cafe\u{301}.txt"]);
    assert_eq!(hits(&index, "CAFÉ"), vec!["Docs/cafe\u{301}.txt"]);
    assert_eq!(hits(&index, "cafe\u{301}"), vec!["Docs/cafe\u{301}.txt"]);
    assert_eq!(hits(&index, "cafe")[0], "Docs/cafe\u{301}.txt");
    assert_eq!(hits(&index, "méx")[0], "Docs/Me\u{301}xico");
    assert_eq!(fold_query("Cafe\u{301}"), "café");
}

#[test]
fn search_stem_and_exact_signals() {
    let index = test_index(&[
        ("x/report-final.pdf", false),
        ("x/y/report.pdf", false),
        ("x/reports", true),
    ]);
    let got = hits(&index, "report");
    assert_eq!(got[0], "x/y/report.pdf");
    assert!(got.iter().position(|p| p == "x/report-final.pdf").unwrap() > 0);
    assert_eq!(hits(&index, "reports")[0], "x/reports");
}

#[test]
fn search_typo_fallback() {
    let index = test_index(&[
        ("Documents", true),
        ("Downloads", true),
        ("Music", true),
        ("Documents/foo/DocumentSummaryInformation", false),
    ]);
    assert_eq!(hits(&index, "dcouments")[0], "Documents");
    assert_eq!(hits(&index, "dwnloads")[0], "Downloads");
    assert_eq!(hits(&index, "musc")[0], "Music");
}

#[test]
fn search_highlight_ranges() {
    let index = test_index(&[("Docs/Report.pdf", false), ("Docs/Cafe\u{301}.txt", false)]);
    let f = Frecency::default();
    let hit = &index.search("rep", 1, &f)[0];
    assert_eq!(hit.title_hl, vec![0..3]);
    assert!(hit.subtitle_hl.is_empty());
    // A path-only term lights up the folder in the full-path subtitle.
    let hit = &index.search("docs rep", 1, &f)[0];
    assert_eq!(hit.title_hl, vec![0..3]);
    assert_eq!(hit.subtitle_hl, vec![3..7]); // "/u/Docs/Report.pdf"
    // NFD: the composed match maps back over base char + combining mark.
    let hit = &index.search("café", 1, &f)[0];
    assert_eq!(hit.name, "Cafe\u{301}.txt");
    assert_eq!(hit.title_hl, vec![0..6]);
}

#[test]
fn search_frecency_breaks_near_ties() {
    let index = test_index(&[("a/notes.txt", false), ("b/notes.txt", false)]);
    assert_eq!(hits(&index, "notes")[0], "a/notes.txt"); // index order
    let mut f = Frecency {
        root: PathBuf::from("/u"),
        ..Default::default()
    };
    f.folders.insert(PathBuf::from("/u/b"), 10.0);
    let top = &index.search("notes", 2, &f)[0];
    assert_eq!(top.path, PathBuf::from("/u/b/notes.txt"));
    assert!(f.bias(Path::new("/u/b/notes.txt"), false) as f64 <= MAX_FRECENCY_BIAS);
    // Never enough to lift a path-only match over a name match.
    let index = test_index(&[("b/notes/x.txt", false), ("a/notes.txt", false)]);
    assert_eq!(index.search("notes", 1, &f)[0].path, PathBuf::from("/u/a/notes.txt"));
}

#[test]
fn top_k_keeps_best_deterministically() {
    let mut t = TopK::new(3);
    for (i, r) in [5i64, 9, 1, 9, 7, 3].into_iter().enumerate() {
        t.push(r, 4, i);
    }
    assert_eq!(t.into_sorted(), vec![(9, 1), (9, 3), (7, 4)]);
}

#[test]
fn creating_in_the_read_only_system_root_explains_why_it_failed() {
    let err = fs::create_dir("/shuffle-test-untitled-folder").expect_err("/ is read-only on macOS");
    assert_eq!(
        create_failed_notice(true, Path::new("/"), &err),
        "Couldn\u{2019}t create a folder in \u{201c}Macintosh HD\u{201d}: macOS keeps the top level of the system disk read-only."
    );
}

#[test]
fn create_failed_notice_names_the_reason() {
    let dir = Path::new("/Volumes/STICK");
    let read_only = std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem);
    let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    assert_eq!(create_failed_notice(false, dir, &read_only), "Couldn\u{2019}t create a file in \u{201c}STICK\u{201d}: the disk is read-only.");
    assert_eq!(create_failed_notice(true, dir, &denied), "Couldn\u{2019}t create a folder in \u{201c}STICK\u{201d}: you don\u{2019}t have permission to write there.");
}

#[test]
fn a_refused_rename_keeps_both_items_and_names_the_reason() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("rename-refused");
    let (a, b, c) = (d.join("a.txt"), d.join("b.txt"), d.join("c.txt"));
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    let taken = rename_no_clobber(&a, &b).unwrap_err();
    assert_eq!(rename_failed_notice(&a, &b, &taken), "Couldn\u{2019}t rename \u{201c}a.txt\u{201d}: \u{201c}b.txt\u{201d} already exists there.");
    fs::set_permissions(&d, fs::Permissions::from_mode(0o555)).unwrap();
    let denied = rename_no_clobber(&a, &c).unwrap_err();
    fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(rename_failed_notice(&a, &c, &denied), "Couldn\u{2019}t rename \u{201c}a.txt\u{201d}: you don\u{2019}t have permission to change its folder.");
    assert_eq!((fs::read_to_string(&a).unwrap(), fs::read_to_string(&b).unwrap()), ("a".into(), "b".into()));
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn folder_app_refusal_explains_that_macos_blocks_the_change() {
    // -50 (paramErr) is what macOS 26 returns for every app, Finder included.
    assert_eq!(
        folder_app_refusal(-50),
        "this version of macOS doesn\u{2019}t let apps replace Finder for folders. Open With and dropping folders on Shuffle\u{2019}s Dock icon still work."
    );
    assert_eq!(folder_app_refusal(-10814), "macOS refused the change (error -10814)");
}

#[test]
fn open_with_suggests_apps_for_source_files() {
    let d = std::env::temp_dir().join(format!("shuffle-openwith-{}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    let f = d.join("main.rs");
    fs::write(&f, "fn main() {}\n").unwrap();
    let apps = apps_for_file(&f);
    let _ = fs::remove_dir_all(&d);
    assert!(!apps.is_empty(), "no Open With suggestions for a .rs file");
}

#[test]
fn copy_base_name_puts_copy_before_the_extension() {
    assert_eq!(copy_base_name(Path::new("/d/report.txt")), "report copy.txt");
    assert_eq!(copy_base_name(Path::new("/d/photos")), "photos copy");
}

#[test]
fn plan_paste_sorts_sources_by_what_they_need() {
    let taken = |p: &Path| p == Path::new("/dest/report.txt");
    let srcs = vec![
        PathBuf::from("/dest/own.txt"),       // already in the destination
        PathBuf::from("/src/report.txt"),     // name taken there
        PathBuf::from("/src/new.txt"),        // name free
        PathBuf::from("/"),                   // the destination's own ancestor
    ];
    let copy = plan_paste(TransferKind::Copy, Path::new("/dest"), srcs.clone(), taken);
    assert_eq!(copy.beside_original, [PathBuf::from("/dest/own.txt")]);
    assert_eq!(copy.clear, [(PathBuf::from("/src/new.txt"), PathBuf::from("/dest/new.txt"))]);
    assert_eq!(copy.conflicts, [(PathBuf::from("/src/report.txt"), PathBuf::from("/dest/report.txt"))]);
    // Moving an item into the folder it is already in does nothing.
    let mv = plan_paste(TransferKind::Move, Path::new("/dest"), srcs, taken);
    assert!(mv.beside_original.is_empty());
    assert_eq!((mv.clear.len(), mv.conflicts.len()), (1, 1));
}

#[test]
fn transfer_done_label_says_what_happened() {
    assert_eq!(transfer_done_label(TransferKind::Copy, 3), "Copied 3 items");
    assert_eq!(transfer_done_label(TransferKind::Move, 1), "Moved 1 item");
}

#[test]
fn boot_disk_location_is_macintosh_hd_at_root() {
    let (label, icon_key, path) = boot_disk_location();
    assert_eq!((label.as_str(), path), ("Macintosh HD", PathBuf::from("/")));
    assert_eq!(icon_key, fav_key("computer"));
}
#[test]
fn boot_disk_is_a_local_volume_and_a_missing_path_is_not() {
    assert!(is_local_volume(Path::new("/")));
    assert!(!is_local_volume(Path::new("/no/such/mount")));
}

#[test]
fn split_local_volumes_puts_drives_in_devices_and_shares_in_servers() {
    let vols = vec![
        ("NAS".to_string(), PathBuf::from("/Volumes/NAS")),
        ("STICK".to_string(), PathBuf::from("/Volumes/STICK")),
    ];
    let (devices, shares) = split_local_volumes(vols, |p| p.ends_with("STICK"));
    assert_eq!(devices, [("STICK".to_string(), PathBuf::from("/Volumes/STICK"))]);
    assert_eq!(shares, [("NAS".to_string(), PathBuf::from("/Volumes/NAS"))]);
}

#[test]
fn folder_status_shows_count_and_total_size_once_known() {
    assert_eq!(folder_status(3, Some(2_500_000)), "3 items, 2.5 MB");
    assert_eq!(folder_status(1, None), "1 item");
    // Past the walk cap the total is unknown, so only the count shows.
    assert_eq!(folder_status(5, Some(u64::MAX)), "5 items");
}

#[test]
fn volume_status_shows_available_and_total_space() {
    let space = VolumeSpace { available: 7_700_000_000, total: 494_400_000_000 };
    assert_eq!(volume_status(4, space), "4 items, 7.7 GB available of 494.4 GB");
}

#[test]
fn volume_space_is_read_only_at_a_mount_point() {
    let root = volume_space_at_mount(Path::new("/")).expect("/ is a mount point");
    assert!(root.total > 0 && root.available <= root.total);
    assert!(volume_space_at_mount(Path::new("/usr")).is_none());
    assert!(volume_space_at_mount(Path::new("/no/such/dir")).is_none());
}

#[test]
fn only_root_and_volumes_entries_can_be_drive_roots() {
    assert!(may_be_volume_root(Path::new("/")));
    assert!(may_be_volume_root(Path::new("/Volumes/STICK")));
    assert!(!may_be_volume_root(Path::new("/Volumes/STICK/photos")));
    assert!(!may_be_volume_root(Path::new("/Users")));
}

#[test]
fn saved_searches_roundtrip_through_their_file() {
    let searches = vec![
        SavedSearch { dir: PathBuf::from("/Users/me/Projects"), query: "ext:rs main".into() },
        SavedSearch { dir: PathBuf::from("/tmp"), query: "a\tb".into() },
    ];
    assert_eq!(parse_saved_searches(&format_saved_searches(&searches)), searches);
}

#[test]
fn saved_searches_skip_broken_lines() {
    assert_eq!(parse_saved_searches("garbage\n/x\t\n"), vec![]);
}

#[test]
fn theme_file_roundtrips_selected_row_colors() {
    for (_, preset) in PRESETS {
        assert!(parse_theme(&format_theme(preset)) == Some(*preset));
    }
}

#[test]
fn dark_theme_file_from_before_row_fields_selects_in_dark_blue() {
    let old = "1e1e22\n17171a\n2f2f3a\n2a2a30\n33334a\n303036\n3a3a44\nf0f0f4\n8a8a92\n6b6b73\n7aa2f7\n";
    let t = parse_theme(old).unwrap();
    assert_eq!(t.row_selected, SELECTION_BLUE_DARK);
    assert_eq!(t.row_selected_text, None);
    assert_eq!(t.row_text(true, t.accent), t.accent);
}

#[test]
fn finder_themes_use_white_text_on_blue_selection() {
    for name in ["Finder Light", "Finder Dark"] {
        let (_, t) = PRESETS.iter().find(|(n, _)| *n == name).unwrap();
        assert_eq!(t.row_text(true, t.accent), 0xffffff);
        assert_eq!(t.row_text(false, t.accent), t.accent);
    }
}

#[test]
fn light_theme_file_from_before_row_fields_selects_in_light_blue() {
    let old = "ffffff\nf2f2f2\ne5e5e5\nededed\nd6d6d6\ne0e0e0\ncccccc\n24292f\n2e353d\n39414b\n0969da\n";
    assert_eq!(parse_theme(old).unwrap().row_selected, SELECTION_BLUE_LIGHT);
}

#[test]
fn generated_themes_select_in_blue() {
    assert_eq!(light_theme(0xfafafa, 0x202020, 0x0969da).row_selected, SELECTION_BLUE_LIGHT);
    assert_eq!(dark_theme(0x1e1e22, 0xf0f0f4, 0x7aa2f7).row_selected, SELECTION_BLUE_DARK);
}

#[test]
fn search_defaults_to_cmd_f() {
    let k = Keymap::defaults();
    assert_eq!(k.action_for("cmd-f").map(|a| a.key()), Some("search"));
    assert_eq!(k.get(KeyAction::CommandPalette), Some("cmd-p"));
}

#[test]
fn search_result_entries_name_hits_by_their_path_and_drop_vanished_ones() {
    let root = std::env::temp_dir().join(format!("shuffle-search-entries-{}", std::process::id()));
    fs::create_dir_all(root.join("sub")).unwrap();
    let file = root.join("sub/alpha.txt");
    fs::write(&file, "hello").unwrap();
    let hits = vec![(file.clone(), false), (root.join("sub"), true), (root.join("gone.txt"), false)];
    let entries = search_result_entries(&hits);
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    let rel = |p: &Path| p.strip_prefix("/").unwrap().to_string_lossy().into_owned();
    assert_eq!(names, [rel(&file), rel(&root.join("sub"))]);
    assert_eq!((entries[0].size, entries[0].loaded, entries[1].is_dir), (5, true, true));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn entry_names_split_into_folder_and_file_name() {
    assert_eq!((entry_folder("Users/me/a.txt"), entry_file_name("Users/me/a.txt")), ("Users/me", "a.txt"));
    assert_eq!((entry_folder("a.txt"), entry_file_name("a.txt")), ("", "a.txt"));
}

#[test]
fn finder_tag_colors_are_parsed_in_order() {
    let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<array>
    <string>Work</string>
    <string>Red
6</string>
    <string>Blue
4</string>
    <string>Red
6</string>
    <string>Yellow
5</string>
    <string>Other
0</string>
</array>
</plist>
"#;
    assert_eq!(parse_tag_colors(xml), vec![6, 4, 5]);
    assert!(parse_tag_colors(b"not a plist").is_empty());
}

#[test]
fn finder_tags_are_read_from_the_file_xattr() {
    let d = scratch("tags");
    let f = d.join("tagged.txt");
    fs::write(&f, "x").unwrap();
    assert!(read_tag_colors(&f).is_empty());
    let c = c_path(&f).unwrap();
    let name = c"com.apple.metadata:_kMDItemUserTags";
    let value = b"<plist version=\"1.0\"><array><string>Green\n2</string><string>Orange\n7</string></array></plist>";
    assert_eq!(
        unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) },
        0
    );
    assert_eq!(read_tag_colors(&f), vec![2, 7]);
    let listed = read_entries(&d);
    assert_eq!(listed[0].name, "tagged.txt");
    assert_eq!(listed[0].tag_colors, vec![2, 7]);
    let fast_tagged = read_entries_fast_tagged(&d);
    assert_eq!(fast_tagged[0].tag_colors, vec![2, 7]);
    assert!(read_entries_fast(&d)[0].tag_colors.is_empty());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn legacy_finder_labels_are_read_from_finder_info() {
    let d = scratch("legacy-tags");
    let f = d.join("labeled.txt");
    fs::write(&f, "x").unwrap();
    let c = c_path(&f).unwrap();
    let name = c"com.apple.FinderInfo";
    let mut info = [0u8; 32];
    info[8] = 0x00;
    info[9] = 0x04; // color bits 2 -> Green
    assert_eq!(
        unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), info.as_ptr().cast(), info.len(), 0, 0) },
        0
    );
    assert_eq!(read_tag_colors(&f), vec![2]);
    assert_eq!(finder_info_label(&info), Some(2));
    info[9] = 0x0C; // color bits 6 -> Red
    assert_eq!(finder_info_label(&info), Some(6));
    info[9] = 0x00;
    assert_eq!(finder_info_label(&info), None);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn setting_color_tags_writes_and_clears_finder_tags() {
    let d = scratch("set-tags");
    let f = d.join("f.txt");
    fs::write(&f, "x").unwrap();
    for label in 1..=7 {
        set_tag_color(&f, label, true);
        assert_eq!(read_tag_colors(&f), vec![label], "label {label}");
        set_tag_color(&f, label, false);
        assert!(read_tag_colors(&f).is_empty());
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn multiple_color_tags_toggle_and_preserve_other_tags() {
    let d = scratch("multi-tags");
    let f = d.join("f.txt");
    fs::write(&f, "x").unwrap();
    let c = c_path(&f).unwrap();
    let name = c"com.apple.metadata:_kMDItemUserTags";
    let value = b"<plist version=\"1.0\"><array><string>Work</string><string>Red\n6</string></array></plist>";
    assert_eq!(
        unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) },
        0
    );
    set_tag_color(&f, 4, true);
    assert_eq!(read_tag_colors(&f), vec![6, 4]);
    let raw = xattr_bytes(&f, name).map(|data| parse_tag_entries(&data)).unwrap();
    assert_eq!(raw, ["Work", "Red\n6", "Blue\n4"]);
    set_tag_color(&f, 6, false);
    assert_eq!(read_tag_colors(&f), vec![4]);
    clear_tag_colors(&f);
    assert!(read_tag_colors(&f).is_empty());
    let raw = xattr_bytes(&f, name).map(|data| parse_tag_entries(&data)).unwrap();
    assert_eq!(raw, ["Work"]);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn adding_a_color_keeps_a_legacy_finder_label() {
    let d = scratch("legacy-add");
    let f = d.join("f.txt");
    fs::write(&f, "x").unwrap();
    let c = c_path(&f).unwrap();
    let name = c"com.apple.FinderInfo";
    let mut info = [0u8; 32];
    info[9] = 0x0C; // color bits 6 -> Red
    assert_eq!(
        unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), info.as_ptr().cast(), info.len(), 0, 0) },
        0
    );
    assert_eq!(read_tag_colors(&f), vec![6]);
    set_tag_color(&f, 4, true);
    assert_eq!(read_tag_colors(&f), vec![6, 4]);
    clear_tag_colors(&f);
    assert!(read_tag_colors(&f).is_empty());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn search_results_keep_their_ranking_until_a_column_is_sorted() {
    let entry = |name: &str| Entry { name: name.into(), is_dir: false, size: 0, modified: None, created: None, loaded: true, package: false, tag_colors: Vec::new() };
    let mut tab = Tab::new(PathBuf::from("/"));
    tab.search = Some("b".into());
    tab.entries = vec![entry("z/b.txt"), entry("a/c.txt"), entry("m/a.txt")];
    let names = |t: &Tab| t.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
    tab.resort();
    assert_eq!(names(&tab), ["z/b.txt", "a/c.txt", "m/a.txt"]);
    tab.sort_key = SortKey::Name;
    tab.resort();
    assert_eq!(names(&tab), ["m/a.txt", "z/b.txt", "a/c.txt"]);
    tab.sort_key = SortKey::Folder;
    tab.resort();
    assert_eq!(names(&tab), ["a/c.txt", "m/a.txt", "z/b.txt"]);
}

#[test]
fn title_path_is_the_full_folder_path_or_an_sftp_url() {
    assert_eq!(title_path(Path::new("/Users/me/Documents"), None), "/Users/me/Documents");
    let server = SftpServer { host: "example.org".into(), user: "me".into(), port: 2222, ..Default::default() };
    assert_eq!(title_path(Path::new("/srv/www"), Some(&server)), "sftp://me@example.org:2222/srv/www");
}

#[test]
fn long_title_paths_drop_leading_folders_first() {
    let up_to = |n: usize| move |s: &str| s.chars().count() <= n;
    let path = "/Users/me/Projects/shuffle/src/app";
    assert_eq!(shorten_path_start(path, up_to(100)), path);
    assert_eq!(shorten_path_start(path, up_to(20)), "…/shuffle/src/app");
    assert_eq!(shorten_path_start(path, up_to(3)), "…/app"); // the folder's own name always stays
    assert_eq!(shorten_path_start("sftp://me@host/srv/www", up_to(10)), "…/srv/www");
}

#[test]
fn packages_are_listed_as_files_and_plain_folders_as_folders() {
    let d = std::env::temp_dir().join(format!("shuffle-packages-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    for dir in ["Demo.app/Contents", "Notes.rtfd", "release.v2", "Plain"] {
        fs::create_dir_all(d.join(dir)).unwrap();
    }
    fs::write(d.join("a.txt"), "x").unwrap();
    // Like /Applications/Safari.app, which links into the Safari cryptex.
    std::os::unix::fs::symlink(d.join("Demo.app"), d.join("Linked.app")).unwrap();
    for entries in [read_entries(&d), read_entries_fast(&d)] {
        let kind = |n: &str| entries.iter().find(|e| e.name == n).map(|e| (e.is_dir, e.package)).unwrap();
        assert_eq!(kind("Demo.app"), (false, true), "an app opens, it isn't browsed");
        assert_eq!(kind("Notes.rtfd"), (false, true), "other package types too");
        assert_eq!(kind("Linked.app"), (false, true), "a symlink to an app opens the app too");
        assert_eq!(kind("release.v2"), (true, false), "a dot in a folder name doesn't make a package");
        assert_eq!(kind("Plain"), (true, false));
        assert_eq!(kind("a.txt"), (false, false));
    }
    assert!(!is_package(&d.join("missing.app")), "nothing on disk, no package");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn each_app_gets_its_own_icon_while_documents_share_one_per_type() {
    let a = icon_key(Path::new("/Applications/Safari.app"));
    let b = icon_key(Path::new("/Applications/Mail.app"));
    assert_ne!(a, b);
    assert_eq!(icon_key(Path::new("/x/one.pdf")), icon_key(Path::new("/y/two.PDF")));
}

#[test]
fn following_the_system_picks_the_light_or_dark_preset() {
    let mut f = ThemeFollow::default();
    assert!(!f.enabled, "off until turned on");
    assert!(f.theme_for(false).is_some_and(|t| Some(t) == preset_named("GitHub Light")), "default light preset exists");
    assert!(f.theme_for(true).is_some_and(|t| Some(t) == preset_named("Shuffle Dark")), "default dark preset exists");
    f.assign("Nord");
    f.assign("Mint");
    assert_eq!((f.light.as_str(), f.dark.as_str()), ("Mint", "Nord"), "each preset lands in its own mode");
    f.assign("No Such Theme");
    assert_eq!((f.light.as_str(), f.dark.as_str()), ("Mint", "Nord"));
    assert!(appearance_is_dark(gpui::WindowAppearance::VibrantDark) && !appearance_is_dark(gpui::WindowAppearance::Light));
}

#[test]
fn every_preset_has_a_mode_and_follow_settings_round_trip() {
    for (name, t) in PRESETS {
        let named_dark = name.contains("Dark") || name.contains("Night");
        let named_light = name.contains("Light") || name.contains("Dawn") || name.contains("Latte");
        assert!(!(named_dark && !is_dark_theme(t)), "{name} has a light background");
        assert!(!(named_light && is_dark_theme(t)), "{name} has a dark background");
    }
    let f = ThemeFollow { enabled: true, light: "Rosé Pine Dawn".into(), dark: "Nord".into() };
    assert_eq!(parse_theme_follow(&format_theme_follow(&f)), f);
    assert_eq!(parse_theme_follow("enabled = true\n"), ThemeFollow { enabled: true, ..ThemeFollow::default() }, "missing keys keep defaults");
    assert_eq!(parse_theme_follow("not toml"), ThemeFollow::default());
}

#[test]
fn launch_window_size_uses_settings_or_the_last_run() {
    let mut p = Prefs { window_w: 1300, window_h: 800, ..Prefs::default() };
    let display = Some((1728.0, 1117.0));
    assert_eq!(launch_window_size(&p, Some((900.0, 600.0)), display), (1300.0, 800.0));
    p.window_remember = true;
    assert_eq!(launch_window_size(&p, Some((900.0, 600.0)), display), (900.0, 600.0));
    // Nothing saved yet: fall back to the set size.
    assert_eq!(launch_window_size(&p, None, display), (1300.0, 800.0));
    // Never larger than the display, never below the minimum.
    assert_eq!(launch_window_size(&p, Some((3000.0, 100.0)), display), (1728.0, 400.0));
}

#[test]
fn saved_window_size_is_read_from_the_session_file() {
    let session = "ratio\t0.5\nactive\t0\nwindow\t1240\t780\npane\t0\n";
    assert_eq!(parse_saved_window_size(session), Some((1240.0, 780.0)));
    assert_eq!(parse_saved_window_size("ratio\t0.5\n"), None);
}

#[test]
fn sftp_quote_escapes_and_refuses_line_breaks() {
    assert_eq!(sftp_quote("/a b/c.txt").unwrap(), "\"/a b/c.txt\"");
    assert_eq!(sftp_quote("/q\"x").unwrap(), "\"/q\\\"x\"");
    assert_eq!(sftp_quote("/back\\slash").unwrap(), "\"/back\\\\slash\"");
    // Glob characters stay literal inside quotes; nothing to add.
    assert_eq!(sftp_quote("/p[1]*?.jpg").unwrap(), "\"/p[1]*?.jpg\"");
    // A newline would end the command and start another (`!` = local shell).
    assert!(sftp_quote("/x\n!touch /tmp/pwned").is_err());
    assert!(sftp_quote("/x\ry").is_err());
}

#[test]
fn parse_sftp_ls_keeps_exact_names_dates_and_links() {
    use chrono::TimeZone;
    let now = Local.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap();
    let out = "sftp> ls -la\n\
                   drwxr-xr-x    ? alex     staff         416 Mar  9 16:40 .\n\
                   drwxr-xr-x    5 1000     1000         4096 Feb 28 09:05 ..\n\
                   -rw-r--r--    1 alex     staff      123456 Jan 15  2024 a  b.txt\n\
                   -rw-r--r--    1 alex     staff           7 Dec 30 23:59 last year.txt\n\
                   lrwxr-xr-x    1 alex     staff           7 Mar  1 10:00 site -> /srv\n\
                   drwxr-xr-x    2 alex     staff          64 Mar  2 08:00 my folder\n\
                   -rw-r--r--    1 alex     staff           0 Mar  2 08:00  leading space\n";
    let (entries, links) = parse_sftp_ls(out, now);
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["my folder", " leading space", "a  b.txt", "last year.txt", "site"]);
    assert_eq!(links, ["site"]);
    let ab = &entries[2];
    assert_eq!(ab.size, 123456);
    let d = |e: &Entry| DateTime::<Local>::from(e.modified.unwrap()).format("%Y-%m-%d %H:%M").to_string();
    assert_eq!(d(ab), "2024-01-15 00:00");
    // "Dec 30 23:59" with no year, seen in March, is last December.
    assert_eq!(d(&entries[3]), "2025-12-30 23:59");
    assert!(entries[0].is_dir);
}

#[test]
fn parse_find_listing_reads_types_links_and_odd_names() {
    let out = "d/d/4096/1700000000.5/src\0\
                   f/f/12/1700000100.0/a  b.txt\0\
                   l/d/4/1700000200/www\0\
                   l/f/9/1700000200/latest.log\0\
                   l/N/9/1700000200/dangling\0\
                   f/f/3/1700000300/line\nbreak\0";
    let entries = parse_find_listing(out);
    let find = |n: &str| entries.iter().find(|e| e.name == n).unwrap();
    assert!(find("src").is_dir);
    assert!(find("www").is_dir, "a symlink to a folder opens as a folder");
    assert!(!find("latest.log").is_dir);
    assert!(!find("dangling").is_dir);
    assert_eq!(find("a  b.txt").size, 12);
    assert_eq!(find("line\nbreak").size, 3);
    assert_eq!(
        find("a  b.txt").modified,
        Some(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_100))
    );
    assert_eq!(entries.len(), 6);
}

#[test]
fn unique_name_among_keeps_both() {
    let taken: HashSet<String> = ["a.txt", "a 2.txt", "v1.2"].iter().map(|s| s.to_string()).collect();
    assert_eq!(unique_name_among("b.txt", false, &taken), "b.txt");
    assert_eq!(unique_name_among("a.txt", false, &taken), "a 3.txt");
    assert_eq!(unique_name_among("v1.2", true, &taken), "v1.2 2");
}

#[test]
fn friendly_ssh_errors() {
    let srv = parse_sftp_url("alex@example.com").unwrap();
    let e = friendly_ssh_error(&srv, "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\nHost key verification failed.\n", "x");
    assert!(e.contains("ssh-keygen -R example.com"), "{e}");
    let e = friendly_ssh_error(&srv, "alex@example.com: Permission denied (publickey).\n", "x");
    assert!(e.starts_with("Authentication failed"), "{e}");
    let e = friendly_ssh_error(&srv, "Warning: Permanently added 'x' (ED25519) to the list of known hosts.\nFile \"/a\" not found.\n", "x");
    assert_eq!(e, "File \"/a\" not found.");
}

/// End-to-end against a real server. Run with:
/// SHUFFLE_TEST_SFTP=host:port SHUFFLE_SFTP_KEY=key SHUFFLE_TEST_SFTP_DIR=/abs/empty/dir \
///   cargo test sftp_live -- --ignored
#[test]
#[ignore]
fn sftp_live_roundtrip() {
    let target = std::env::var("SHUFFLE_TEST_SFTP").expect("SHUFFLE_TEST_SFTP");
    let dir = std::env::var("SHUFFLE_TEST_SFTP_DIR").expect("SHUFFLE_TEST_SFTP_DIR");
    let mut srv = parse_sftp_url(&target).unwrap();
    srv.key = std::env::var("SHUFFLE_SFTP_KEY").unwrap_or_default();
    let sys = srv.key.is_empty();
    // SHUFFLE_TEST_CLI=1 exercises the ssh/sftp command path instead.
    let cli = std::env::var_os("SHUFFLE_TEST_CLI").is_some();
    ssh::ENABLED.store(!cli, Ordering::Relaxed);
    let names = ["a  b.txt", "photo[1]*?.jpg", "q\"uote's.txt", "back\\slash.txt", "#hash $var.txt", " lead.txt"];
    let local = scratch("sftp-live");
    for n in names {
        fs::write(local.join(n), n.as_bytes()).unwrap();
        sftp_upload(&srv, &local.join(n), &format!("{dir}/{n}"), sys).unwrap();
    }
    fs::create_dir_all(local.join("folder/sub")).unwrap();
    fs::write(local.join("folder/sub/x.txt"), b"x").unwrap();
    sftp_upload(&srv, &local.join("folder"), &format!("{dir}/folder"), sys).unwrap();
    sftp_mkdir(&srv, &format!("{dir}/new dir"), sys).unwrap();
    sftp_touch(&srv, &format!("{dir}/new dir/empty [1].txt"), sys).unwrap();
    let listed: HashSet<String> = sftp_list(&srv, &dir, sys).unwrap().into_iter().map(|e| e.name).collect();
    for n in names {
        assert!(listed.contains(n), "missing {n:?} in {listed:?}");
    }
    // Download each back and compare bytes.
    for n in names {
        let back = local.join(format!("back-{}", n.trim()));
        sftp_get(&srv, &format!("{dir}/{n}"), &back, sys).unwrap();
        assert_eq!(fs::read(&back).unwrap(), n.as_bytes(), "{n:?}");
    }
    sftp_rename(&srv, &format!("{dir}/a  b.txt"), &format!("{dir}/re\"named [x].txt"), sys).unwrap();
    let listed: HashSet<String> = sftp_list(&srv, &dir, sys).unwrap().into_iter().map(|e| e.name).collect();
    assert!(listed.contains("re\"named [x].txt"));
    // Folder deletes are recursive; the sftp-only walker too.
    sftp_delete(&srv, &format!("{dir}/folder"), sys).unwrap();
    sftp_delete_tree(&srv, &format!("{dir}/new dir"), sys, 0).unwrap();
    for n in sftp_list(&srv, &dir, sys).unwrap() {
        sftp_delete(&srv, &format!("{dir}/{}", n.name), sys).unwrap();
    }
    assert!(sftp_list(&srv, &dir, sys).unwrap().is_empty());
    // Upload jobs never overwrite: the same file twice lands as "x" and "x 2".
    let job = |locals: Vec<PathBuf>| RemoteJob::Upload {
        server: srv.clone(),
        dir: dir.clone(),
        locals,
        plan: Arc::new(Mutex::new(None)),
    };
    let one = local.join("a  b.txt");
    for _ in 0..2 {
        run_remote_job(&job(vec![one.clone()]), &Arc::new(JobProgress::default()), sys).unwrap();
    }
    let listed: HashSet<String> = sftp_list(&srv, &dir, sys).unwrap().into_iter().map(|e| e.name).collect();
    assert!(listed.contains("a  b.txt") && listed.contains("a  b 2.txt"), "{listed:?}");
    for n in ["a  b.txt", "a  b 2.txt"] {
        sftp_delete(&srv, &format!("{dir}/{n}"), sys).unwrap();
    }
    // The same through `Remote`, which server and phone tabs share.
    SSH_USE_SYSTEM.store(sys, Ordering::Relaxed);
    let remote = Remote::Sftp(srv.clone());
    let via = format!("{dir}/via remote");
    remote.make_folder(&via).unwrap();
    remote.upload(&one, &via).unwrap();
    remote.download(&format!("{via}/a  b.txt"), &local.join("via.txt")).unwrap();
    assert_eq!(fs::read(local.join("via.txt")).unwrap(), fs::read(&one).unwrap());
    remote.rename(&format!("{via}/a  b.txt"), &format!("{via}/moved.txt")).unwrap();
    let listed: Vec<String> = remote.list(&via).unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(listed, ["moved.txt"]);
    remote.delete(&via).unwrap();
    assert!(remote.list(&dir).unwrap().is_empty());
    SSH_USE_SYSTEM.store(true, Ordering::Relaxed);
    // Unless told to use the ssh commands, all of that ran natively.
    if !cli {
        assert!(ssh::active(&srv, sys), "native engine fell back to the ssh command");
    }
    ssh::ENABLED.store(true, Ordering::Relaxed);
    // A name with a line break is refused before anything runs.
    assert!(sftp_get(&srv, &format!("{dir}/x\n!touch /tmp/shuffle-pwned"), &local.join("n"), sys).is_err());
    assert!(!Path::new("/tmp/shuffle-pwned").exists());
}

#[test]
fn ssh_config_hosts_skip_patterns_and_find_includes() {
    let text = "# comment\nInclude config.d/*\nHost web db-1 *.internal !bad\n  HostName 10.0.0.1\nhost=\"bastion\"\nHost *\n  User x\nMatch host foo\n";
    assert_eq!(
        parse_ssh_config_hosts(text),
        vec![
            SshConfigItem::Include("config.d/*".into()),
            SshConfigItem::Host("web".into()),
            SshConfigItem::Host("db-1".into()),
            SshConfigItem::Host("bastion".into()),
        ]
    );
    assert!(wildcard_match("*.conf", "work.conf"));
    assert!(wildcard_match("h?st*", "host-a"));
    assert!(!wildcard_match("*.conf", "work.conf.bak"));
}

#[test]
fn remote_terminal_script_quotes_every_argument() {
    let mut srv = parse_sftp_url("al'ex@host.example:2200").unwrap();
    srv.key = "/keys/my key".into();
    let dir = "/srv/it's a \"dir\" $HOME `x`";
    let script = remote_terminal_script(&srv, dir, false).unwrap();
    let body = fs::read_to_string(&script).unwrap();
    let _ = fs::remove_file(&script);
    // Swap the ssh exec for printing its argv, then run it.
    let probe = body.replace("rm -f \"$0\"\nclear\nexec 'ssh'", "printf '%s\\n'");
    let out = Command::new("sh").arg("-c").arg(&probe).output().unwrap();
    let args: Vec<String> = String::from_utf8(out.stdout).unwrap().lines().map(String::from).collect();
    assert!(args.contains(&"/keys/my key".to_string()), "{args:?}");
    assert!(args.contains(&"2200".to_string()));
    let target_ix = args.iter().position(|a| a == "--").unwrap() + 1;
    assert_eq!(args[target_ix], "al'ex@host.example");
    // The remote command, run by a POSIX shell, cds into exactly `dir`.
    let remote = &args[target_ix + 1];
    let check = remote.replace("cd ", "printf '%s' ").replace(" && exec \"$SHELL\" -l", "");
    let out = Command::new("sh").arg("-c").arg(&check).output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), dir);
}

#[test]
fn a_two_finger_swipe_fires_once_per_gesture() {
    use gpui::TouchPhase::{Ended, Moved, Started};
    let mut swipe = SwipeTracker::default();
    assert_eq!(swipe.feed(Started, 0.0, 0.0), None);
    assert_eq!(swipe.feed(Moved, 50.0, 5.0), None);
    assert_eq!(swipe.feed(Moved, 40.0, 5.0), Some(Swipe::Left)); // 90 px sideways
    assert_eq!(swipe.feed(Moved, 100.0, 0.0), None); // same gesture: only once
    assert_eq!(swipe.feed(Ended, 0.0, 0.0), None);
    assert_eq!(swipe.feed(Moved, 200.0, 0.0), None); // momentum after lifting the fingers
}

#[test]
fn mostly_vertical_strokes_and_wheel_scrolls_do_not_fire() {
    use gpui::TouchPhase::{Moved, Started};
    let mut swipe = SwipeTracker::default();
    assert_eq!(swipe.feed(Moved, 300.0, 0.0), None); // a mouse wheel has no Started phase
    swipe.feed(Started, 0.0, 0.0);
    assert_eq!(swipe.feed(Moved, 100.0, 80.0), None); // diagonal, mostly scrolling
}

#[test]
fn a_tab_knows_the_subfolder_it_came_up_from() {
    let mut tab = Tab::new(PathBuf::from("/a/b/c"));
    tab.history = vec!["/a/b/c".into(), "/a/b".into()];
    tab.hist_pos = 1;
    tab.current_dir = "/a/b".into();
    assert_eq!(tab.came_up_from(), Some(Path::new("/a/b/c")));
    tab.history = vec!["/x/y".into(), "/a/b".into()]; // jumped here, not up
    assert_eq!(tab.came_up_from(), None);
    tab.hist_pos = 0;
    tab.current_dir = "/x/y".into();
    assert_eq!(tab.came_up_from(), None); // nothing before
}

#[test]
fn swipes_report_their_direction() {
    use gpui::TouchPhase::{Moved, Started};
    let mut swipe = SwipeTracker::default();
    swipe.feed(Started, 0.0, 0.0);
    assert_eq!(swipe.feed(Moved, -90.0, 0.0), Some(Swipe::Right));
    swipe.feed(Started, 0.0, 0.0);
    assert_eq!(swipe.feed(Moved, 90.0, 0.0), Some(Swipe::Left));
}

fn flat_fixture(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("shuffle-flat-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for dir in ["a/b", "Tool.app/Contents"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for file in ["top.txt", "a/mid.txt", "a/b/deep.txt", "Tool.app/Contents/Info.plist"] {
        fs::write(root.join(file), "x").unwrap();
    }
    root
}

#[test]
fn flat_view_lists_nested_files_by_relative_path() {
    let root = flat_fixture("all");
    let (entries, cut) = read_entries_flat(&root, FLAT_CAP);
    let _ = fs::remove_dir_all(&root);
    let mut names: Vec<String> = entries.into_iter().map(|e| e.name).collect();
    names.sort();
    assert_eq!(names, ["a/b/deep.txt", "a/mid.txt", "top.txt"]);
    assert!(!cut);
}

#[test]
fn flat_view_stops_at_the_cap_and_says_so() {
    let root = flat_fixture("cap");
    let (entries, cut) = read_entries_flat(&root, 2);
    let _ = fs::remove_dir_all(&root);
    assert_eq!(entries.len(), 2);
    assert!(cut);
}

#[test]
fn flat_view_skips_hidden_folders() {
    let root = flat_fixture("hidden");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git/config"), "x").unwrap();
    let (entries, _) = read_entries_flat(&root, FLAT_CAP);
    let _ = fs::remove_dir_all(&root);
    assert!(entries.iter().all(|e| !e.name.starts_with(".git")));
}

#[test]
fn flat_view_entries_resolve_to_real_files() {
    let root = flat_fixture("resolve");
    let (entries, _) = read_entries_flat(&root, FLAT_CAP);
    let all_exist = entries.iter().all(|e| root.join(&e.name).is_file());
    let _ = fs::remove_dir_all(&root);
    assert!(all_exist);
}

#[test]
fn flat_view_of_a_missing_folder_is_empty() {
    let (entries, cut) = read_entries_flat(Path::new("/no/such/folder/for/shuffle"), FLAT_CAP);
    assert!(entries.is_empty() && !cut);
}

#[test]
fn transfer_job_runs_each_group_with_its_policy() {
    let d = scratch("transferjob");
    let (src, dst) = (d.join("src"), d.join("dst"));
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();
    for name in ["a.txt", "b.txt"] {
        fs::write(src.join(name), "new").unwrap();
        fs::write(dst.join(name), "old").unwrap();
    }
    let job = TransferJob {
        skip_taken: vec![(src.join("a.txt"), dst.join("a.txt"))],
        keep_both: vec![(src.join("b.txt"), dst.join("b.txt"))],
        ..Default::default()
    };
    let out = run_transfer_job(&job, TransferKind::Copy, &JobProgress::default());
    let names: Vec<_> = out.placed.iter().map(|p| path_label(&p.dest)).collect();
    assert_eq!(names, ["b 2.txt"]);
    assert!(out.err.is_some(), "the skipped a.txt is reported");
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "old");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn replace_trashes_the_old_item_and_undo_brings_it_back() {
    let d = scratch("replace");
    let (src, dst, trash) = (d.join("src"), d.join("dst"), d.join("trash"));
    for dir in [&src, &dst, &trash] {
        fs::create_dir_all(dir).unwrap();
    }
    TEST_TRASH.with(|t| *t.borrow_mut() = Some(trash.clone()));
    fs::write(src.join("a.txt"), "new").unwrap();
    fs::write(dst.join("a.txt"), "old").unwrap();

    let job = TransferJob { replace: vec![(src.join("a.txt"), dst.join("a.txt"))], ..Default::default() };
    let out = run_transfer_job(&job, TransferKind::Copy, &JobProgress::default());
    assert_eq!((out.err, out.replaced.len()), (None, 1));
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "new");

    let UndoOp::Steps(steps) = paste_undo_op(TransferKind::Copy, out.placed, out.replaced) else { panic!("steps") };
    let (_redo, err) = reverse_steps(steps, &JobProgress::default());
    assert_eq!(err, None);
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "old");
    TEST_TRASH.with(|t| *t.borrow_mut() = None);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn replace_never_trashes_the_folder_its_source_is_in() {
    let d = scratch("replace-inside");
    fs::create_dir_all(d.join("x")).unwrap();
    fs::write(d.join("x").join("x"), "inner").unwrap();
    // Copying x/x up into d would replace d/x, which holds the source.
    let job = TransferJob { replace: vec![(d.join("x").join("x"), d.join("x"))], ..Default::default() };
    let out = run_transfer_job(&job, TransferKind::Copy, &JobProgress::default());
    assert!(out.replaced.is_empty());
    assert_eq!(fs::read_to_string(d.join("x 2")).unwrap(), "inner");
    assert_eq!(fs::read_to_string(d.join("x").join("x")).unwrap(), "inner");
    let _ = fs::remove_dir_all(&d);
}

fn pending_with_two_conflicts(kind: TransferKind) -> PendingPaste {
    let dest = PathBuf::from("/dst");
    let srcs = vec![PathBuf::from("/src/a"), PathBuf::from("/src/b"), PathBuf::from("/src/c")];
    let plan = plan_paste(kind, &dest, srcs, |p| p != Path::new("/dst/c"));
    PendingPaste::new(kind, dest, plan)
}

#[test]
fn each_conflict_gets_its_own_choice() {
    let mut p = pending_with_two_conflicts(TransferKind::Copy);
    assert_eq!(p.asking().map(|(s, _)| s.clone()), Some(PathBuf::from("/src/a")));
    assert_eq!(p.decide(ConflictChoice::Replace), false);
    assert_eq!(p.asking().map(|(s, _)| s.clone()), Some(PathBuf::from("/src/b")));
    assert_eq!(p.decide(ConflictChoice::Skip), true);
    let job = p.job;
    assert_eq!(job.replace, [(PathBuf::from("/src/a"), PathBuf::from("/dst/a"))]);
    assert_eq!(job.keep_both, [(PathBuf::from("/src/c"), PathBuf::from("/dst/c"))]);
    assert!(job.skip_taken.is_empty(), "skipped b is dropped");
}

#[test]
fn apply_to_all_decides_every_remaining_conflict() {
    let mut p = pending_with_two_conflicts(TransferKind::Move);
    p.apply_to_all = true;
    assert_eq!(p.decide(ConflictChoice::KeepBoth), true);
    assert_eq!(p.asking(), None);
    assert_eq!(p.job.keep_both.len(), 2);
    assert_eq!(p.job.skip_taken, [(PathBuf::from("/src/c"), PathBuf::from("/dst/c"))]);
}

#[test]
fn ssh_mode_leaves_out_the_in_app_key() {
    let server = SftpServer {
        host: "example.org".into(),
        key: "/keys/id_test".into(),
        ..Default::default()
    };
    assert!(ssh_options(&server, false).contains(&"/keys/id_test".to_string()));
    assert!(!ssh_options(&server, true).iter().any(|o| o == "-i"));
}

/// A virtual phone (mtp-rs's in-process MTP device) whose one storage,
/// "Internal shared storage", is the folder `dir`.
fn virtual_phone(name: &str, dir: &Path) -> Remote {
    let phone = MtpPhone { serial: Some(format!("virtual-{name}")), location: 0, name: "Test phone".into() };
    mtp_attach_virtual(&phone, dir);
    Remote::Mtp(phone)
}

#[test]
fn a_phone_lists_its_storages_at_the_root_and_their_files_below() {
    let dir = scratch("mtp-list");
    fs::create_dir(dir.join("DCIM")).unwrap();
    fs::write(dir.join("DCIM/a.jpg"), b"jpg").unwrap();
    fs::write(dir.join("notes.txt"), b"hello").unwrap();
    let phone = virtual_phone("list", &dir);

    let root = phone.list("/").unwrap();
    assert_eq!(root.iter().map(|e| (e.name.as_str(), e.is_dir)).collect::<Vec<_>>(), [("Internal shared storage", true)]);
    let top = phone.list("/Internal shared storage").unwrap();
    let mut seen: Vec<_> = top.iter().map(|e| (e.name.as_str(), e.is_dir, e.size)).collect();
    seen.sort();
    assert_eq!(seen, [("DCIM", true, 0), ("notes.txt", false, 5)]);
    let dcim = phone.list("/Internal shared storage/DCIM").unwrap();
    assert_eq!(dcim.iter().map(|e| (e.name.as_str(), e.size)).collect::<Vec<_>>(), [("a.jpg", 3)]);
    assert!(phone.list("/Internal shared storage/Nope").is_err());
}

#[test]
fn files_and_folders_travel_to_and_from_a_phone() {
    let dir = scratch("mtp-phone");
    let local = scratch("mtp-local");
    fs::create_dir_all(local.join("Album/Live")).unwrap();
    fs::write(local.join("Album/song.mp3"), vec![7u8; 300_000]).unwrap();
    fs::write(local.join("Album/Live/encore.mp3"), b"encore").unwrap();
    let phone = virtual_phone("travel", &dir);
    let st = "/Internal shared storage";

    phone.make_folder(&format!("{st}/Music")).unwrap();
    phone.upload(&local.join("Album"), &format!("{st}/Music")).unwrap();
    assert_eq!(fs::read(dir.join("Music/Album/song.mp3")).unwrap(), vec![7u8; 300_000]);
    assert_eq!(fs::read(dir.join("Music/Album/Live/encore.mp3")).unwrap(), b"encore");

    // A second upload of the same file is refused instead of overwriting it.
    let again = phone.upload(&local.join("Album/song.mp3"), &format!("{st}/Music/Album"));
    assert!(again.unwrap_err().contains("already"), "upload over an existing file must fail");

    // A download that fails leaves nothing that looks like the file (#129).
    use std::os::unix::fs::PermissionsExt;
    let back = scratch("mtp-back");
    let song = dir.join("Music/Album/song.mp3");
    fs::set_permissions(&song, fs::Permissions::from_mode(0)).unwrap();
    assert!(phone.download(&format!("{st}/Music/Album/song.mp3"), &back.join("song.mp3")).is_err());
    assert!(names_in(&back).is_empty(), "{:?}", names_in(&back));
    fs::set_permissions(&song, fs::Permissions::from_mode(0o644)).unwrap();
    phone.download(&format!("{st}/Music/Album"), &back.join("Album")).unwrap();
    assert!(quarantine_of(&back.join("Album/song.mp3")).unwrap().ends_with(";Shuffle;"));
    assert_eq!(fs::read(back.join("Album/song.mp3")).unwrap(), vec![7u8; 300_000]);
    assert_eq!(fs::read(back.join("Album/Live/encore.mp3")).unwrap(), b"encore");

    phone.make_file(&format!("{st}/Music/empty.txt")).unwrap();
    assert_eq!(fs::read(dir.join("Music/empty.txt")).unwrap(), b"");
    phone.rename(&format!("{st}/Music/empty.txt"), &format!("{st}/Music/blank.txt")).unwrap();
    assert!(dir.join("Music/blank.txt").exists() && !dir.join("Music/empty.txt").exists());

    phone.delete(&format!("{st}/Music/Album")).unwrap();
    assert!(!dir.join("Music/Album").exists());
    let names: Vec<_> = phone.list(&format!("{st}/Music")).unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["blank.txt"]);
}

#[test]
fn a_phone_tab_is_named_after_the_phone() {
    let phone = Remote::Mtp(MtpPhone { serial: Some("x".into()), location: 0, name: "Pixel 9".into() });
    assert_eq!(phone.name(), "Pixel 9");
}

#[test]
fn a_phone_tab_at_its_root_does_not_light_up_the_boot_disk() {
    let mut tab = Tab::new(PathBuf::from("/"));
    assert_eq!(tab.sidebar_folder(), Some(Path::new("/")));
    tab.remote = Some(Remote::Mtp(MtpPhone { serial: None, location: 1, name: "Pixel 9".into() }));
    assert_eq!(tab.sidebar_folder(), None, "a phone's `/` is not the Mac's `/`");
}

#[test]
fn a_phone_tab_sent_to_a_mac_folder_becomes_a_mac_tab() {
    let mut tab = Tab::new(PathBuf::from("/Internal shared storage/DCIM"));
    tab.remote = Some(Remote::Mtp(MtpPhone { serial: None, location: 1, name: "Pixel 9".into() }));
    tab.history.push(PathBuf::from("/Internal shared storage/DCIM/Camera"));
    tab.hist_pos = 1;
    tab.selection.insert(PathBuf::from("/Internal shared storage/DCIM/Camera/a.jpg"));
    tab.view = ViewMode::Icons;
    tab.sort_key = SortKey::Size;

    tab.leave_remote(PathBuf::from("/Users/me/Documents"));

    assert!(tab.remote.is_none());
    assert_eq!(tab.current_dir, PathBuf::from("/Users/me/Documents"));
    assert_eq!(tab.history, vec![PathBuf::from("/Users/me/Documents")], "Back must not lead to phone paths");
    assert!(tab.selection.is_empty());
    assert!(tab.view == ViewMode::Icons && tab.sort_key == SortKey::Size, "view and sort stay as chosen");
}

#[test]
fn failed_file_operations_say_what_failed() {
    let one = [PathBuf::from("/x/a.txt")];
    assert_eq!(quoted_items(&one), "\u{201c}a.txt\u{201d}");
    let two = [PathBuf::from("/x/a"), PathBuf::from("/x/b")];
    assert_eq!(quoted_items(&two), "2 items");
    assert!(ran_ok(&mut Command::new("/usr/bin/true")));
    assert!(!ran_ok(&mut Command::new("/usr/bin/false")) && !ran_ok(&mut Command::new("/no/such/tool")));
}

#[test]
fn a_phone_folder_counts_as_a_folder_though_the_mac_has_no_such_path() {
    let mut tab = Tab::new(PathBuf::from("/Internal shared storage/DCIM"));
    tab.remote = Some(Remote::Mtp(MtpPhone { serial: None, location: 1, name: "Pixel 9".into() }));
    tab.entries = vec![entry("Camera", true, 0, None), entry("a.jpg", false, 3, None)];

    assert!(tab.is_folder(Path::new("/Internal shared storage/DCIM/Camera")), "Enter must go into it, not download it");
    assert!(!tab.is_folder(Path::new("/Internal shared storage/DCIM/a.jpg")));

    let mac = Tab::new(std::env::temp_dir());
    assert!(mac.is_folder(&std::env::temp_dir()), "a Mac tab asks the disk");
}

#[test]
fn paste_downloads_copied_phone_items_and_uploads_mac_files_to_a_phone() {
    let phone = Remote::Mtp(MtpPhone { serial: None, location: 1, name: "Pixel 9".into() });
    let phone_items = RemoteItems { remote: phone.clone(), paths: vec![PathBuf::from("/Internal shared storage/DCIM/a.jpg")] };
    let mac_files = vec![PathBuf::from("/Users/me/song.mp3")];

    assert!(paste_source(false, mac_files.clone(), None) == PasteSource::Mac(mac_files.clone()), "Mac to Mac as before");
    assert!(paste_source(true, mac_files.clone(), None) == PasteSource::Upload(mac_files.clone()));
    assert!(paste_source(false, vec![], Some(&phone_items)) == PasteSource::Download(phone, phone_items.paths.clone()));
    assert!(paste_source(false, mac_files.clone(), Some(&phone_items)) == PasteSource::Mac(mac_files), "files copied in Finder later win");
    assert!(paste_source(true, vec![], Some(&phone_items)) == PasteSource::RemoteToRemote);
    assert!(paste_source(false, vec![], None) == PasteSource::Nothing);
}

#[test]
fn filter_shows_loose_matches_only_without_literal_ones() {
    let names = [
        "caci-digital-experience-formerly-cyber-d-92a91d_location-intelligence-analytics-consultant.md",
        "canonical_security-software-engineer.md",
        "american-bureau-of-shipping-abs_electrical-automation-and-cyber-engineer.md",
        "senior-engineer_Canonical.md",
    ];
    let hits = |q: &str| -> Vec<usize> {
        score_names(q, names.iter().copied().enumerate()).into_iter().map(|(_, i)| i).collect()
    };
    // The scattered letters of "canonical" in the first name don't count
    // while real matches exist; the given order is kept.
    assert_eq!(hits("canonical"), [1, 3]);
    // Every word has to appear, in any order.
    assert_eq!(hits("engineer canonical"), [1, 3]);
    assert_eq!(hits("security canonical"), [1]);
    // With no literal match, abbreviations still find something.
    assert_eq!(hits("cnncl_sec"), [1]);
}

#[test]
fn settings_index_anchors_exist() {
    let src = include_str!("settings.rs");
    for e in SETTINGS_INDEX {
        if let Some(sec) = e.anchor.strip_prefix("sec:") {
            assert_eq!(sec, e.section, "{}: section anchor names another section", e.title);
        } else if let Some(title) = e.anchor.strip_prefix("color:") {
            assert!(src.contains(&format!("color_block(\n                        tn!(\"{title}\")")), "no color block {title}");
        } else {
            // The id literal appears in the index and at least once more: the row.
            let lit = format!("\"{}\",", e.anchor);
            assert!(src.matches(&lit).count() >= 2, "no settings row with id {}", e.anchor);
        }
        assert!(
            src.contains(&format!("settings_section(\n                tn!(\"{}\")", e.section)) || src.contains(&format!("settings_section(tn!(\"{}\")", e.section)),
            "no settings section {}",
            e.section
        );
        if e.tab != 1 {
            assert!(tab_sections(e.tab).contains(&e.section), "{} missing from tab_sections", e.section);
        }
    }
}

#[test]
fn settings_search_ranks_and_filters() {
    let titles = |q: &str| search_settings(q).into_iter().map(|i| i.title).collect::<Vec<_>>();
    assert!(titles("").is_empty());
    assert_eq!(titles("terminal hist")[0], "Terminal history");
    // An alias finds a setting whose title doesn't contain the word.
    assert!(titles("scrollback").iter().any(|t| t == "Terminal history"));
    // Every query word must match.
    assert!(titles("terminal zzz").is_empty());
    // Shortcuts are searchable by label.
    let first = KeyAction::ALL[0].label();
    assert!(titles(first).iter().any(|t| t == first));
    assert!(search_settings("a").len() <= 8);
}

#[test]
fn tab_completion_keeps_file_names_plain_names() {
    let d = scratch("term-complete");
    for n in ["Old Documents", "Documents", "$(touch pwned)", "it's; rm x"] {
        fs::create_dir(d.join(n)).unwrap();
    }
    fs::write(d.join("-rf"), "").unwrap();
    fs::write(d.join("bad\nname"), "").unwrap();
    let done = |s: &str| complete_command(s, &d).and_then(|c| c.input);
    assert_eq!(done("rm -r Old").unwrap(), "rm -r Old\\ Documents/");
    // Completing again goes on inside the folder, not from "Documents/".
    fs::write(d.join("Old Documents/a b.txt"), "").unwrap();
    assert_eq!(done("rm -r Old\\ Documents/").unwrap(), "rm -r Old\\ Documents/a\\ b.txt");
    assert_eq!(done("cat \"Old Doc").unwrap(), "cat Old\\ Documents/");
    assert_eq!(done("rm \\$").unwrap(), "rm \\$\\(touch\\ pwned\\)/");
    assert_eq!(done("rm it").unwrap(), "rm it\\'s\\;\\ rm\\ x/");
    // A name isn't an option, and one that can't be escaped isn't offered.
    assert_eq!(done("rm -r").unwrap(), "rm ./-rf");
    assert_eq!(done("cat bad"), None);
    assert_eq!(done("ls $HOME/D"), None);
    // Inside backquotes the shell reads an escaped name twice: not completed.
    assert_eq!(done("echo `printf %s D"), None);
    assert_eq!(done("echo \"x\" `printf '%s' D"), None);
    assert_eq!(done("echo `date` '`' \\` Doc").unwrap(), "echo `date` '`' \\` Documents/");
    // The shell sees exactly the file's name.
    for n in ["Old Documents", "$(touch pwned)", "it's; rm x", "a\\b\"c`d`*?[x]~#!{}=^&|<>é"] {
        let out = Command::new("sh").arg("-lc").arg(format!("printf %s {}", shell_escape(n))).current_dir(&d).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), n);
    }
    assert!(!d.join("pwned").exists());
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn terminal_cd_reads_escaped_quoted_and_plain_names() {
    let d = scratch("term-cd");
    fs::create_dir(d.join("Old Documents")).unwrap();
    let want = d.join("Old Documents");
    for arg in ["Old Documents", "Old\\ Documents/", "'Old Documents'", "\"Old Documents\""] {
        let got = term_cd_target(&d, arg);
        assert!(got.is_dir() && got.components().eq(want.components()), "{arg}: {got:?}");
    }
    assert_eq!(term_cd_target(&d, "~"), home_dir());
    assert_eq!(term_cd_target(&want, ".."), d);
    assert_eq!(trim_command("  rm a  "), "rm a");
    assert_eq!(trim_command("rm a\\ "), "rm a\\ ");
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_second_file_keeps_its_extension() {
    let d = scratch("unique-file");
    assert_eq!(unique_file(&d, "foo.zip"), d.join("foo.zip"));
    fs::write(d.join("foo.zip"), "").unwrap();
    assert_eq!(unique_file(&d, "foo.zip"), d.join("foo 2.zip"));
    std::os::unix::fs::symlink("/no/such/target", d.join("foo 2.zip")).unwrap();
    assert_eq!(unique_file(&d, "foo.zip"), d.join("foo 3.zip"));
    fs::create_dir(d.join("v1.2")).unwrap();
    assert_eq!(unique_child(&d, "v1.2"), d.join("v1.2 2"));
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn paste_moves_only_the_items_that_were_cut() {
    let (a, b) = (PathBuf::from("/a"), PathBuf::from("/b"));
    assert!(is_cut_paste(Some(&[a.clone(), b.clone()]), &[b.clone(), a.clone()]));
    assert!(!is_cut_paste(Some(&[a.clone()]), &[a.clone(), b.clone()]));
    assert!(!is_cut_paste(None, &[a]));
}

#[test]
fn archive_preview_reads_the_named_file_not_a_pattern() {
    let d = scratch("zip-brackets");
    for (zip, file) in [("report[1].zip", "réal.txt"), ("report1.zip", "other.txt")] {
        fs::write(d.join(file), "x").unwrap();
        assert!(Command::new("zip").current_dir(&d).args(["-q", zip, file]).status().unwrap().success());
    }
    match build_preview_content(&d.join("report[1].zip"), false) {
        PreviewContent::Listing { items, archive: true, .. } => {
            assert_eq!(items.len(), 1);
            assert!(items[0].0.ends_with("al.txt") && !items[0].0.contains('\\'), "{:?}", items[0]);
        }
        _ => panic!("expected archive listing"),
    }
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn text_preview_skips_a_fifo_instead_of_waiting() {
    let d = scratch("fifo");
    let p = d.join("a.txt");
    assert!(Command::new("mkfifo").arg(&p).status().unwrap().success());
    let (tx, rx) = std::sync::mpsc::channel();
    let q = p.clone();
    std::thread::spawn(move || tx.send(read_text_prefix(&q).is_none()));
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn an_unreadable_folder_says_why() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("unreadable");
    assert_eq!(unreadable_reason(&d), None);
    fs::set_permissions(&d, fs::Permissions::from_mode(0o000)).unwrap();
    let denied = unreadable_reason(&d);
    fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(denied.unwrap(), "You don\u{2019}t have permission to see what\u{2019}s in this folder.");
    assert!(unreadable_reason(&d.join("gone")).unwrap().starts_with("This folder can\u{2019}t be found"));
    let on_disk = Path::new("/Volumes/No Such Disk 7f3a/Photos");
    assert_eq!(disconnected_volume(on_disk).as_deref(), Some("No Such Disk 7f3a"));
    assert_eq!(unreadable_reason(on_disk).unwrap(), "The disk \u{201c}No Such Disk 7f3a\u{201d} isn\u{2019}t connected.");
    assert_eq!(disconnected_volume(&d), None);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn quitting_names_the_work_it_would_cut_off() {
    assert_eq!(unfinished_work_text(&[], &[]), None);
    assert!(unfinished_work_text(&["Copying 3 items to USB"], &[]).unwrap().contains("Copying 3 items to USB."));
    let both = unfinished_work_text(&["Copying a", "Moving b"], &["conf.yml".to_string()]).unwrap();
    assert!(both.contains("and 1 more") && both.contains("conf.yml"));
}

#[test]
fn size_search_looks_past_the_first_names() {
    let d = scratch("size-search");
    let names: Vec<String> = (0..3000).map(|i| format!("a{i:04}.bin")).chain(["z-big.bin".to_string()]).collect();
    for n in &names {
        fs::write(d.join(n), if n.starts_with('z') { vec![0u8; 5000] } else { Vec::new() }).unwrap();
    }
    let paths: Vec<String> = names.iter().map(|n| d.join(n).to_string_lossy().into_owned()).collect();
    let index = test_index(&paths.iter().map(|p| (p.as_str(), false)).collect::<Vec<_>>());
    let fq = FilterQuery::parse("size:>4kb");
    let found = palette_operator_search(&fq, Some(&index), &d, 40, &|| true);
    assert_eq!(found.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["z-big.bin"]);
    // An outdated query stops early.
    assert!(palette_operator_search(&fq, Some(&index), &d, 40, &|| false).is_empty());
    fs::remove_dir_all(d).unwrap();
}

/// A small throwaway APFS volume, detached by its own device id on drop.
struct SmallDisk {
    dev: String,
    mount: PathBuf,
}

impl SmallDisk {
    fn new(dir: &Path, name: &str, mb: u32) -> SmallDisk {
        let (image, mount) = (dir.join(format!("{name}.dmg")), dir.join(name));
        fs::create_dir_all(&mount).unwrap();
        let made = Command::new("hdiutil")
            .args(["create", "-quiet", "-size", &format!("{mb}m"), "-fs", "APFS", "-volname", name])
            .arg(&image)
            .status()
            .unwrap();
        assert!(made.success());
        let out = Command::new("hdiutil")
            .args(["attach", "-nobrowse", "-owners", "on", "-mountpoint"])
            .arg(&mount)
            .arg(&image)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        // The first line names the whole disk ("/dev/disk9  GUID_partition_scheme").
        let dev = String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap().to_string();
        assert!(dev.starts_with("/dev/disk"), "{dev}");
        SmallDisk { dev, mount }
    }
}

impl Drop for SmallDisk {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil").args(["detach", "-quiet", "-force", &self.dev]).status();
    }
}

fn partials_in(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(STAGE_PREFIX)).count()
}

/// Run with `--ignored`: mounts a disk image.
#[test]
#[ignore]
fn copying_to_a_full_disk_stops_with_the_reason() {
    let d = scratch("full-disk");
    let disk = SmallDisk::new(&d, "SMALL", 20);
    let folder = d.join("folder");
    fs::create_dir(&folder).unwrap();
    let noise: Vec<u8> = (0..24u32 << 18).flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()).collect();
    fs::write(folder.join("big.bin"), &noise).unwrap();
    for kind in [TransferKind::Copy, TransferKind::Move] {
        for src in [folder.join("big.bin"), folder.clone()] {
            let dest = disk.mount.join(src.file_name().unwrap());
            let out = run_transfer(&[(src, dest.clone())], kind, ConflictPolicy::Skip, &JobProgress::default());
            assert!(out.placed.is_empty());
            assert!(out.err.as_ref().is_some_and(|e| e.contains("No space left")), "{:?}", out.err);
            assert!(!dest.exists());
            assert_eq!(partials_in(&disk.mount), 0);
            assert!(fs::read(folder.join("big.bin")).unwrap() == noise, "source untouched");
        }
    }
    drop(disk);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn locked_and_delete_protected_items_copy_with_their_locks() {
    use std::os::macos::fs::MetadataExt;
    let d = scratch("locked");
    let (dst, trash) = (d.join("dst"), d.join("trash"));
    let (file, inner) = (d.join("file"), d.join("folder").join("inner"));
    for dir in [&dst, &trash, &d.join("folder")] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(&file, "locked").unwrap();
    fs::write(&inner, "inner").unwrap();
    let run = |cmd: &str, args: &[&str], p: &Path| {
        assert!(Command::new(cmd).args(args).arg(p).status().unwrap().success());
    };
    let protected = |p: &Path| {
        let out = Command::new("ls").arg("-lde").arg(p).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains("deny delete")
    };
    let locked = |p: &Path| fs::symlink_metadata(p).unwrap().st_flags() & libc::UF_IMMUTABLE != 0;
    run("chmod", &["+a", "everyone deny delete"], &file);
    run("chmod", &["+a", "everyone deny delete"], &d.join("folder"));
    for p in [&file, &inner] {
        run("chflags", &["uchg"], p);
    }
    TEST_TRASH.with(|t| *t.borrow_mut() = Some(trash.clone()));
    for (i, no_clone) in [false, true].into_iter().enumerate() {
        TEST_NO_CLONE.set(no_clone);
        let (f, dir) = (dst.join(format!("file{i}")), dst.join(format!("folder{i}")));
        let pairs = [(file.clone(), f.clone()), (d.join("folder"), dir.clone())];
        let out = run_transfer(&pairs, TransferKind::Copy, ConflictPolicy::Skip, &JobProgress::default());
        assert_eq!((out.err, out.placed.len()), (None, 2));
        assert_eq!(fs::read_to_string(&f).unwrap(), "locked");
        assert!(locked(&f) && protected(&f) && locked(&dir.join("inner")));
        // clonefile leaves a folder's access list out.
        assert!(protected(&dir) || !no_clone);
        // Undo still takes the copies away.
        let UndoOp::Placed(items) = transfer_undo_op(TransferKind::Copy, out.placed, false) else { panic!() };
        let (trashed, left) = trash_unchanged(items);
        assert_eq!((trashed.len(), left.len()), (2, 0));
        for (_, t) in trashed {
            remove_staged(&t);
            assert!(!t.exists());
        }
    }
    TEST_NO_CLONE.set(false);

    // A name taken meanwhile: the locked partial goes too.
    fs::write(dst.join("taken"), "old").unwrap();
    let staged = dst.join(format!("{STAGE_PREFIX}1-1-x"));
    copy_item(&d.join("folder"), &staged, &CopyCtx { prog: &JobProgress::default(), clone: false, durable: false }, None).unwrap();
    assert!(protected(&staged));
    remove_staged(&staged);
    assert_eq!(partials_in(&dst), 0);

    // A locked original can't be deleted, so a move to another disk is refused.
    TEST_FORCE_EXDEV.set(true);
    let out = run_transfer(&[(file.clone(), dst.join("moved"))], TransferKind::Move, ConflictPolicy::Skip, &JobProgress::default());
    TEST_FORCE_EXDEV.set(false);
    assert!(out.placed.is_empty() && out.err.unwrap().contains("locked"));
    assert!(file.exists() && !dst.join("moved").exists());
    TEST_TRASH.with(|t| *t.borrow_mut() = None);
    remove_staged(&d);
    assert!(!d.exists());
}

/// `src` and `dst` folders with the same `names` ("new" and "old") and a
/// stand-in Trash.
fn replace_setup(test: &str, names: &[&str]) -> (PathBuf, PathBuf, PathBuf, TransferJob) {
    let d = scratch(test);
    let (src, dst, trash) = (d.join("src"), d.join("dst"), d.join("trash"));
    for dir in [&src, &dst, &trash] {
        fs::create_dir(dir).unwrap();
    }
    for name in names {
        fs::write(src.join(name), "new").unwrap();
        fs::write(dst.join(name), "old").unwrap();
    }
    TEST_TRASH.with(|t| *t.borrow_mut() = Some(trash));
    let job = TransferJob { replace: names.iter().map(|n| (src.join(n), dst.join(n))).collect(), ..Default::default() };
    (d, src, dst, job)
}

fn replace_cleanup(d: &Path) {
    TEST_TRASH.with(|t| *t.borrow_mut() = None);
    TEST_FORCE_EXDEV.set(false);
    TEST_NO_CLONE.set(false);
    remove_staged(d);
}

fn read(p: PathBuf) -> String {
    fs::read_to_string(p).unwrap()
}

#[test]
fn a_replace_that_fails_or_is_cancelled_keeps_the_old_items() {
    // A source that can't be read, one that is gone, and a good one.
    let (d, src, dst, job) = replace_setup("replace-fails", &["bad", "gone", "good"]);
    fs::set_permissions(src.join("bad"), std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    fs::remove_file(src.join("gone")).unwrap();
    TEST_NO_CLONE.set(true);
    let out = run_transfer_job(&job, TransferKind::Copy, &JobProgress::default());
    assert!(out.err.is_some());
    assert_eq!((out.placed.len(), out.replaced.len()), (1, 1));
    let kept = ["bad", "gone", "good"].map(|n| read(dst.join(n)));
    assert_eq!(kept, ["old", "old", "new"]);
    assert_eq!(partials_in(&dst), 0);
    replace_cleanup(&d);

    // Cancelled after some: what wasn't reached still has its old item.
    let names: Vec<String> = (0..200).map(|i| format!("f{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    for kind in [TransferKind::Copy, TransferKind::Move] {
        let (d, _, dst, job) = replace_setup("replace-cancel", &names);
        TEST_FORCE_EXDEV.set(true);
        let prog = Arc::new(JobProgress::default());
        let (p, watched) = (prog.clone(), d.join("trash"));
        let stopper = std::thread::spawn(move || {
            while fs::read_dir(&watched).unwrap().count() < 5 {
                std::thread::yield_now();
            }
            p.cancel.store(true, Ordering::Relaxed);
        });
        let out = run_transfer_job(&job, kind, &prog);
        stopper.join().unwrap();
        assert_eq!(out.placed.len(), out.replaced.len());
        assert!(out.placed.len() >= 5);
        let new = names.iter().filter(|n| read(dst.join(n)) == "new").count();
        assert_eq!(new, out.placed.len(), "every other name still has its old item");
        let UndoOp::Steps(steps) = paste_undo_op(kind, out.placed, out.replaced) else { panic!() };
        assert_eq!(reverse_steps(steps, &JobProgress::default()).1, None);
        assert!(names.iter().all(|n| read(dst.join(n)) == "old" && read(d.join("src").join(n)) == "new"));
        replace_cleanup(&d);
    }
}

#[test]
fn a_replace_whose_last_rename_fails_puts_the_old_item_back() {
    let (d, src, dst, _) = replace_setup("replace-last", &["a"]);
    let trash = d.join("trash");
    let (dest, mut replaced) = (dst.join("a"), Vec::new());
    let mut calls = 0;
    let e = publish(&dest, ConflictPolicy::Replace, &mut replaced, |to| {
        calls += 1;
        if calls == 1 { rename_excl(&src.join("a"), to) } else { Err(std::io::Error::from_raw_os_error(libc::EIO)) }
    })
    .unwrap_err();
    assert_eq!((calls, e.raw_os_error(), replaced.len()), (2, Some(libc::EIO), 0));
    assert_eq!((read(dest.clone()), read(src.join("a"))), ("old".into(), "new".into()));

    // Someone took the name meanwhile: said so, and undo knows where it is.
    let e = publish(&dest, ConflictPolicy::Replace, &mut replaced, |to| {
        if !to.exists() {
            fs::write(to, "newcomer").unwrap();
        }
        Err(std::io::ErrorKind::AlreadyExists.into())
    })
    .unwrap_err();
    assert!(e.to_string().contains("in the Trash"), "{e}");
    assert_eq!(read(replaced[0].1.clone()), "old");
    assert_eq!(read(dest.clone()), "newcomer");

    // No Trash: nothing is replaced.
    TEST_TRASH.with(|t| *t.borrow_mut() = Some(trash.join("missing")));
    for kind in [TransferKind::Copy, TransferKind::Move] {
        let job = TransferJob { replace: vec![(src.join("a"), dest.clone())], ..Default::default() };
        let out = run_transfer_job(&job, kind, &JobProgress::default());
        assert!(out.placed.is_empty() && out.replaced.is_empty() && out.err.unwrap().contains("left in place"));
        assert_eq!((read(dest.clone()), read(src.join("a"))), ("newcomer".into(), "new".into()));
        assert_eq!(partials_in(&dst), 0);
    }
    replace_cleanup(&d);
}

#[test]
fn replace_by_move_undoes_and_same_named_sources_dont_replace_each_other() {
    let (d, src, dst, mut job) = replace_setup("replace-move", &["a"]);
    fs::create_dir(src.join("sub")).unwrap();
    fs::write(src.join("sub").join("a"), "second").unwrap();
    job.replace.push((src.join("sub").join("a"), dst.join("a")));
    let out = run_transfer_job(&job, TransferKind::Move, &JobProgress::default());
    assert_eq!((out.placed.len(), out.replaced.len()), (1, 1));
    assert!(out.err.unwrap().contains("already exists"));
    assert_eq!((read(dst.join("a")), read(src.join("sub").join("a"))), ("new".into(), "second".into()));
    let UndoOp::Steps(steps) = paste_undo_op(TransferKind::Move, out.placed, out.replaced) else { panic!() };
    assert_eq!(reverse_steps(steps, &JobProgress::default()).1, None);
    assert_eq!((read(dst.join("a")), read(src.join("a"))), ("old".into(), "new".into()));
    replace_cleanup(&d);
}

/// Run with `--ignored`: mounts a disk image.
#[test]
#[ignore]
fn replacing_on_another_disk_keeps_the_old_item_until_the_copy_is_there() {
    let (d, src, _, _) = replace_setup("replace-disk", &["a"]);
    let disk = SmallDisk::new(&d, "SMALL", 20);
    let trash = disk.mount.join("trash");
    fs::create_dir(&trash).unwrap();
    TEST_TRASH.with(|t| *t.borrow_mut() = Some(trash));
    let noise: Vec<u8> = (0..24u32 << 18).flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()).collect();
    fs::write(src.join("big"), noise).unwrap();
    fs::write(disk.mount.join("a"), "old").unwrap();
    fs::write(disk.mount.join("big"), "old").unwrap();
    for kind in [TransferKind::Copy, TransferKind::Move] {
        let replace = ["big", "a"].map(|n| (src.join(n), disk.mount.join(n))).to_vec();
        let out = run_transfer_job(&TransferJob { replace, ..Default::default() }, kind, &JobProgress::default());
        assert!(out.err.as_ref().is_some_and(|e| e.contains("No space left")), "{:?}", out.err);
        assert_eq!((out.placed.len(), out.replaced.len()), (1, 1));
        assert_eq!((read(disk.mount.join("big")), read(disk.mount.join("a"))), ("old".into(), "new".into()));
        assert_eq!((src.join("big").exists(), src.join("a").exists()), (true, kind == TransferKind::Copy));
        let UndoOp::Steps(steps) = paste_undo_op(kind, out.placed, out.replaced) else { panic!() };
        assert_eq!(reverse_steps(steps, &JobProgress::default()).1, None);
        assert_eq!((read(disk.mount.join("a")), read(src.join("a"))), ("old".into(), "new".into()));
    }
    drop(disk);
    replace_cleanup(&d);
}

#[test]
fn replace_never_trashes_its_own_source_reached_another_way() {
    let (d, src, _, _) = replace_setup("replace-alias", &["a"]);
    let alias = d.join("alias");
    std::os::unix::fs::symlink(&src, &alias).unwrap();
    let mut ways = vec![alias.clone()];
    // Another letter case, where the disk ignores case.
    ways.extend(Some(d.join("SRC")).filter(|p| p.exists()));
    let exists = |p: &Path| fs::symlink_metadata(p).is_ok();
    for (i, way) in ways.iter().enumerate() {
        // Pasting there is pasting beside the original.
        let plan = plan_paste(TransferKind::Copy, way, vec![src.join("a")], exists);
        assert_eq!((plan.beside_original.len(), plan.conflicts.len()), (1, 0));
        assert_eq!(plan_paste(TransferKind::Move, way, vec![src.join("a")], exists), PastePlan::default());
        // And a replace that is asked for anyway keeps the source.
        let job = TransferJob { replace: vec![(src.join("a"), way.join("a"))], ..Default::default() };
        let moved = run_transfer_job(&job, TransferKind::Move, &JobProgress::default());
        assert!(moved.placed.is_empty() && moved.replaced.is_empty());
        let copied = run_transfer_job(&job, TransferKind::Copy, &JobProgress::default());
        assert_eq!((copied.placed.len(), copied.replaced.len()), (1, 0));
        assert_eq!((read(src.join("a")), read(src.join(format!("a {}", i + 2)))), ("new".into(), "new".into()));
    }
    // The folder the source is in, reached through the link.
    fs::create_dir(src.join("x")).unwrap();
    fs::write(src.join("x").join("x"), "inner").unwrap();
    let job = TransferJob { replace: vec![(src.join("x").join("x"), alias.join("x"))], ..Default::default() };
    let out = run_transfer_job(&job, TransferKind::Copy, &JobProgress::default());
    assert!(out.replaced.is_empty() && read(src.join("x").join("x")) == "inner");

    // Two hard links are two items: one can replace the other.
    let dst = d.join("dst");
    fs::remove_file(dst.join("a")).unwrap();
    fs::hard_link(src.join("a"), dst.join("a")).unwrap();
    let job = TransferJob { replace: vec![(src.join("a"), dst.join("a"))], ..Default::default() };
    let out = run_transfer_job(&job, TransferKind::Move, &JobProgress::default());
    assert_eq!((out.err, out.placed.len(), out.replaced.len()), (None, 1, 1));
    assert!(!src.join("a").exists() && read(dst.join("a")) == "new");
    replace_cleanup(&d);
}

#[test]
fn batch_rename_orders_chains_swaps_cycles_and_reports_failures() {
    let d = scratch("rename-batch");
    let p = |n: &str| d.join(n);
    for n in ["1", "2", "3", "s", "t", "x", "y", "z", "low"] {
        fs::write(p(n), n).unwrap();
    }
    let pairs: Vec<_> = [("1", "2"), ("2", "3"), ("3", "4"), ("s", "t"), ("t", "s"), ("x", "y"), ("y", "z"), ("z", "x"), ("low", "LOW"), ("gone", "new")]
        .map(|(a, b)| (p(a), p(b)))
        .to_vec();
    let (done, failed) = rename_batch(&pairs);
    assert_eq!((done.len(), failed.len()), (9, 1));
    assert_eq!(failed[0].0, p("gone"));
    let now = ["2", "3", "4", "s", "t", "x", "y", "z", "LOW"].map(|n| read(p(n)));
    assert_eq!(now, ["1", "2", "3", "t", "s", "z", "x", "y", "low"]);
    let inverse: Vec<_> = revert_renames(&done).into_iter().map(|(from, to)| (to, from)).collect();
    assert_eq!(inverse.len(), 9);
    for n in ["1", "2", "3", "s", "t", "x", "y", "z", "low"] {
        assert_eq!(read(p(n)), n);
    }
    assert_eq!(revert_renames(&inverse).len(), 9, "redo");
    assert_eq!(read(p("4")), "3");
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_cycle_that_cant_finish_goes_back_and_nothing_stays_hidden() {
    let d = scratch("rename-cycle");
    let p = |n: &str| d.join(n);
    for n in ["a", "b", "c"] {
        fs::write(p(n), n).unwrap();
    }
    // The locked "b" can't be renamed, so neither can the others.
    let lock = |flag: &str| assert!(Command::new("chflags").arg(flag).arg(p("b")).status().unwrap().success());
    lock("uchg");
    let (done, failed) = rename_batch(&[(p("a"), p("b")), (p("b"), p("c")), (p("c"), p("a"))]);
    lock("nouchg");
    assert_eq!((done.len(), failed.len()), (0, 3));
    assert_eq!(["a", "b", "c"].map(|n| read(p(n))), ["a", "b", "c"]);
    assert_eq!(fs::read_dir(&d).unwrap().count(), 3);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn compressing_items_of_several_folders_keeps_them_all() {
    let d = scratch("zip-folders");
    let mut paths = Vec::new();
    for (folder, name) in [("one", "a.pdf"), ("one", "a 2.pdf"), ("two", "A.pdf"), ("three", "-m b [x].pdf"), ("four", "sub/in"), ("five", "sub/in")] {
        let p = d.join(folder).join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, folder).unwrap();
        paths.push(if name == "sub/in" { d.join(folder).join("sub") } else { p });
    }
    let dest = d.join("one").join("Archive.zip");
    assert_eq!(zip_items(&paths, &dest).unwrap(), (dest.clone(), true));
    let out = d.join("out");
    assert!(Command::new("ditto").args(["-xk"]).arg(&dest).arg(&out).status().unwrap().success());
    let found = [("a.pdf", "one"), ("a 2.pdf", "one"), ("A 3.pdf", "two"), ("-m b [x].pdf", "three"), ("sub/in", "four"), ("sub 2/in", "five")];
    for (name, content) in found {
        assert_eq!(read(out.join(name)), content, "{name}");
    }
    assert_eq!(fs::read_dir(&out).unwrap().count(), 6);
    assert_eq!(partials_in(&d.join("one")), 0);

    // One gone meanwhile: an error, and no archive without it. Neither does
    // the finished one get touched.
    fs::remove_file(&paths[3]).unwrap();
    let size = fs::metadata(&dest).unwrap().len();
    assert!(zip_items(&paths, &dest).is_err());
    assert_eq!(fs::metadata(&dest).unwrap().len(), size);
    assert_eq!(fs::read_dir(d.join("one")).unwrap().count(), 3);
    // A taken archive name isn't overwritten.
    assert_eq!(zip_items(&paths[..2], &dest).unwrap(), (d.join("one").join("Archive 2.zip"), true));
    // An unreadable file is left out, and that is said.
    fs::set_permissions(&paths[1], std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    assert!(!zip_items(&paths[..3], &dest).unwrap().1);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_drop_moves_only_within_a_volume_unless_a_key_says_otherwise() {
    use TransferKind::{Copy, Move};
    // (own drag, one volume, ⌥, ⌘)
    assert_eq!(drop_kind(true, true, false, false), Move);
    assert_eq!(drop_kind(true, false, false, false), Copy);
    assert_eq!(drop_kind(false, true, false, false), Copy);
    assert_eq!(drop_kind(false, false, false, false), Copy);
    for (own, one_volume) in [(true, true), (true, false), (false, true), (false, false)] {
        assert_eq!(drop_kind(own, one_volume, true, false), Copy);
        assert_eq!(drop_kind(own, one_volume, false, true), Move);
        assert_eq!(drop_kind(own, one_volume, true, true), Copy);
    }
    let d = scratch("volumes");
    fs::write(d.join("a"), "a").unwrap();
    assert!(same_volume(&d.join("a"), &d));
    assert!(!same_volume(&d.join("a"), Path::new("/dev")));
    assert!(!same_volume(&d.join("gone"), &d));
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn trash_and_delete_jobs_count_items_stop_on_cancel_and_report_failures() {
    let (d, src, _, _) = replace_setup("delete-jobs", &["a", "b", "c"]);
    let load = |p: &JobProgress| (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
    let paths = ["a", "gone", "b"].map(|n| src.join(n));
    // Cancelled: nothing more goes.
    let cancelled = JobProgress::default();
    cancelled.cancel.store(true, Ordering::Relaxed);
    assert_eq!(trash_all(&paths, &cancelled), (vec![], vec![]));
    assert!(delete_all(&paths, &cancelled).is_empty() && src.join("a").exists());

    let prog = JobProgress::default();
    let (moved, failed) = trash_all(&paths, &prog);
    assert_eq!((moved.len(), failed.len(), load(&prog)), (2, 0, (3, 3)));
    assert!(!src.join("a").exists() && src.join("c").exists());
    let back: Vec<_> = moved.into_iter().map(|(orig, now)| (now, orig)).collect();
    let out = run_transfer(&back, TransferKind::Move, ConflictPolicy::Skip, &JobProgress::default());
    assert_eq!((out.placed.len(), read(src.join("a"))), (2, "new".into()));

    // A tree with a link out of it: the link goes, its target stays.
    let tree = src.join("tree");
    fs::create_dir_all(tree.join("x").join("y")).unwrap();
    for i in 0..50 {
        fs::write(tree.join("x").join(format!("f{i}")), "").unwrap();
    }
    std::os::unix::fs::symlink(d.join("dst"), tree.join("link")).unwrap();
    // A locked file can't be deleted: its item is reported, others go on.
    let stuck = src.join("stuck");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("f"), "").unwrap();
    assert!(Command::new("chflags").arg("uchg").arg(stuck.join("f")).status().unwrap().success());
    // Deeper than a path can name.
    let deep = src.join("deep");
    fs::create_dir(&deep).unwrap();
    let script = "cd \"$0\" && for i in 1 2 3 4 5 6 7 8; do n=$(printf 'd%.0s' $(seq 200)); mkdir $n && cd $n || exit 1; done";
    assert!(Command::new("sh").args(["-c", script]).arg(&deep).status().unwrap().success());
    let prog = JobProgress::default();
    let failed = delete_all(&[stuck.clone(), tree.clone(), tree.join("x"), src.join("c")], &prog);
    assert_eq!(failed, [stuck.clone()]);
    assert!(!tree.exists() && !src.join("c").exists() && d.join("dst").join("a").exists());
    assert!(delete_all(std::slice::from_ref(&deep), &JobProgress::default()).is_empty() && !deep.exists());

    // A cancel midway leaves the rest.
    fs::create_dir(&tree).unwrap();
    for i in 0..3000 {
        fs::write(tree.join(format!("f{i}")), "").unwrap();
    }
    let prog = Arc::new(JobProgress::default());
    let (p, t) = (prog.clone(), tree.clone());
    let worker = std::thread::spawn(move || delete_all(&[t], &p));
    while prog.done.load(Ordering::Relaxed) < 10 {
        std::thread::yield_now();
    }
    prog.cancel.store(true, Ordering::Relaxed);
    assert!(worker.join().unwrap().is_empty(), "stopped, not failed");
    let left = fs::read_dir(&tree).unwrap().count() as u64;
    assert_eq!((left + load(&prog).0, load(&prog).1), (3000, 3001));
    assert!(left > 0);
    replace_cleanup(&d);
}

#[test]
fn try_each_goes_on_past_failures_and_reports_them_together() {
    let items = ["/d/a", "/d/b", "/d/c"].map(String::from);
    let tried = RefCell::new(Vec::new());
    let run = |bad: &[&str], reachable: bool| {
        tried.borrow_mut().clear();
        try_each(
            &items,
            |p| remote_name(p),
            |p| {
                tried.borrow_mut().push(p.clone());
                if bad.contains(&p.as_str()) { Err("Permission denied.".into()) } else { Ok(()) }
            },
            || reachable,
        )
    };
    assert_eq!(run(&[], true), Ok(()));
    let e = run(&["/d/b"], true).unwrap_err();
    assert_eq!(tried.borrow().len(), 3, "the third item was skipped");
    assert_eq!(e, "1 of 3 items failed: “b”: Permission denied.");
    // The server went away: no point waiting out a timeout per item.
    let e = run(&["/d/a"], false).unwrap_err();
    assert_eq!(tried.borrow().len(), 1);
    assert!(e.contains("not tried"), "{e}");
}

#[test]
fn a_tab_is_found_by_id_after_others_close_or_move() {
    let tab = || Tab::new(PathBuf::from("/"));
    let (a, b, c) = (tab(), tab(), tab());
    let (ida, idb, idc) = (a.id, b.id, c.id);
    let mut panes = vec![
        Pane::with_tabs(vec![a, b], ColumnWidths::default()),
        Pane::with_tabs(vec![c], ColumnWidths::default()),
    ];
    assert_eq!(find_tab(&panes, idb), Some((0, 1)));
    panes[0].remove_tab(0);
    assert_eq!((find_tab(&panes, ida), find_tab(&panes, idb)), (None, Some((0, 0))));
    let moved = panes[0].tabs.remove(0);
    panes[1].tabs.insert(0, moved);
    assert_eq!((find_tab(&panes, idb), find_tab(&panes, idc)), (Some((1, 0)), Some((1, 1))));
    // Going back to a Mac folder keeps the tab's identity.
    panes[1].tabs[0].leave_remote(PathBuf::from("/tmp"));
    assert_eq!(find_tab(&panes, idb), Some((1, 0)));
}

#[test]
fn a_new_tab_from_a_server_tab_stays_on_the_server() {
    let mut tab = Tab::new(PathBuf::from("/var/www"));
    assert!(tab.another_here().remote.is_none());
    tab.remote = Some(Remote::Sftp(parse_sftp_url("alex@web").unwrap()));
    let new = tab.another_here();
    assert_eq!(new.current_dir, Path::new("/var/www"));
    assert!(new.remote == tab.remote);
    assert_ne!(new.id, tab.id);
}

/// Tests against a real sshd, started here as the current user on a free
/// 127.0.0.1 port with throwaway keys (~/.ssh is never written), behind a
/// proxy that can cut the connection after a number of bytes. Run with:
///   cargo test live_sshd -- --ignored --test-threads=1
mod live_sshd {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::atomic::AtomicI64;

    /// Bytes still let through, client → server and back; refuse new
    /// connections once cut, if asked.
    struct Wire {
        up: AtomicI64,
        down: AtomicI64,
        refuse: AtomicBool,
        cut: AtomicBool,
        /// Has it been cut since `cut_after`?
        hit: AtomicBool,
    }

    struct Sshd {
        child: std::process::Child,
        dir: PathBuf,
        srv: SftpServer,
        wire: Arc<Wire>,
    }

    impl Drop for Sshd {
        fn drop(&mut self) {
            ssh::reset();
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = Command::new("chmod").arg("-R").arg("u+rwX").arg(&self.dir).status();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn pump(mut from: TcpStream, mut to: TcpStream, wire: Arc<Wire>, up: bool) {
        let mut buf = [0u8; 65536];
        while let Ok(n) = from.read(&mut buf) {
            if n == 0 {
                break;
            }
            let left = if up { &wire.up } else { &wire.down };
            let had = left.fetch_sub(n as i64, Ordering::SeqCst);
            let pass = had.clamp(0, n as i64) as usize;
            if pass < n {
                wire.cut.store(true, Ordering::SeqCst);
                wire.hit.store(true, Ordering::SeqCst);
            }
            if to.write_all(&buf[..pass]).is_err() || pass < n {
                break;
            }
        }
        let _ = from.shutdown(Shutdown::Both);
        let _ = to.shutdown(Shutdown::Both);
    }

    impl Sshd {
        fn start(name: &str, sftp_args: &str) -> Self {
            let dir = scratch(name).canonicalize().unwrap();
            for key in ["host", "user"] {
                let ok = Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                    .arg(dir.join(key))
                    .status()
                    .unwrap();
                assert!(ok.success());
            }
            fs::copy(dir.join("user.pub"), dir.join("authorized")).unwrap();
            let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let d = dir.display();
            fs::write(
                dir.join("sshd_config"),
                format!(
                    "ListenAddress 127.0.0.1:{port}\nHostKey {d}/host\nAuthorizedKeysFile {d}/authorized\nPidFile none\n\
                     StrictModes no\nUsePAM no\nPasswordAuthentication no\nSubsystem sftp /usr/libexec/sftp-server {sftp_args}\n"
                ),
            )
            .unwrap();
            fs::write(dir.join("ssh_config"), "Host *\n  StrictHostKeyChecking accept-new\n").unwrap();
            // SAFETY: these tests run one at a time.
            unsafe {
                std::env::set_var("SHUFFLE_SSH_KNOWN_HOSTS", dir.join("known_hosts"));
                std::env::set_var("SHUFFLE_SSH_CONFIG", dir.join("ssh_config"));
            }
            let child = Command::new("/usr/sbin/sshd")
                .args(["-D", "-e", "-f"])
                .arg(dir.join("sshd_config"))
                .stderr(fs::File::create(dir.join("sshd.log")).unwrap())
                .spawn()
                .unwrap();
            let wire = Arc::new(Wire {
                up: AtomicI64::new(i64::MAX),
                down: AtomicI64::new(i64::MAX),
                refuse: AtomicBool::new(false),
                cut: AtomicBool::new(false),
                hit: AtomicBool::new(false),
            });
            let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
            let front = proxy.local_addr().unwrap().port();
            let w = wire.clone();
            std::thread::spawn(move || {
                for client in proxy.incoming().flatten() {
                    let was_cut = w.cut.swap(false, Ordering::SeqCst);
                    if w.refuse.load(Ordering::SeqCst) && (was_cut || w.up.load(Ordering::SeqCst) <= 0) {
                        w.up.store(0, Ordering::SeqCst); // stays refused until `heal`
                        continue;
                    }
                    if was_cut {
                        w.up.store(i64::MAX, Ordering::SeqCst);
                        w.down.store(i64::MAX, Ordering::SeqCst);
                    }
                    let Ok(server) = TcpStream::connect(("127.0.0.1", port)) else { continue };
                    let (c2, s2, w1, w2) = (client.try_clone().unwrap(), server.try_clone().unwrap(), w.clone(), w.clone());
                    std::thread::spawn(move || pump(client, server, w1, true));
                    std::thread::spawn(move || pump(s2, c2, w2, false));
                }
            });
            let mut srv = parse_sftp_url(&format!("{}@127.0.0.1:{front}", std::env::var("USER").unwrap())).unwrap();
            srv.key = dir.join("user").to_string_lossy().into_owned();
            fs::create_dir(dir.join("remote")).unwrap();
            fs::create_dir(dir.join("local")).unwrap();
            ssh::reset();
            ssh::ENABLED.store(true, Ordering::Relaxed);
            let me = Sshd { child, dir, srv, wire };
            for _ in 0..100 {
                if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(sftp_home(&me.srv, false).is_ok(), "{}", fs::read_to_string(me.dir.join("sshd.log")).unwrap());
            assert!(ssh::active(&me.srv, false));
            me
        }

        /// Cut the connection after so many more bytes each way. With
        /// `refuse`, reconnecting fails too until `heal`.
        fn cut_after(&self, up: i64, down: i64, refuse: bool) {
            self.wire.cut.store(false, Ordering::SeqCst);
            self.wire.hit.store(false, Ordering::SeqCst);
            self.wire.refuse.store(refuse, Ordering::SeqCst);
            self.wire.up.store(up, Ordering::SeqCst);
            self.wire.down.store(down, Ordering::SeqCst);
        }

        /// Everything passes again.
        fn heal(&self) {
            self.cut_after(i64::MAX, i64::MAX, false);
        }

        fn remote(&self, name: &str) -> String {
            self.dir.join("remote").join(name).to_string_lossy().into_owned()
        }

        fn local(&self, name: &str) -> PathBuf {
            self.dir.join("local").join(name)
        }

        /// Shuffle's temporary files left in `remote` or `local`.
        fn leftovers(&self) -> Vec<String> {
            let names = |d: &str| names_in(&self.dir.join(d));
            names("remote").into_iter().chain(names("local")).filter(|n| n.starts_with(".shuffle-")).collect()
        }
    }

    fn noise(len: usize, mut x: u64) -> Vec<u8> {
        std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .take(len)
        .collect()
    }

    fn mode(p: &str) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn replace(s: &Sshd, local: &Path, dest: &str, prog: &Arc<JobProgress>) -> Result<(), String> {
        sftp_upload_job(&s.srv, local, dest, true, prog, false)
    }

    /// #122: a save whose answer was lost, then another one: the second is sent.
    #[test]
    #[ignore]
    fn a_save_after_a_lost_answer_is_still_sent() {
        let s = Sshd::start("lost-answer", "");
        let (src, dest) = (s.local("f"), s.remote("f"));
        fs::write(&src, b"version 1").unwrap();
        fs::write(&dest, b"version 1").unwrap(); // it made it, unknown to us
        let md = fs::metadata(&src).unwrap();
        let prog = Arc::new(JobProgress::default());
        let part = Part { temp: s.remote(".shuffle-gone.part"), target: dest.clone(), stamp: (md.len(), md.modified().ok()), swapping: true, ..Default::default() };
        prog.set_part(&dest, Some(part));
        // What is there is our own version 1, not someone else's change.
        let now = sftp_version(&s.srv, &dest, false).unwrap();
        assert!(!changed_on_server(Some("7 1"), now.as_deref(), &prog, &dest));
        fs::write(&src, b"version 2, longer").unwrap();
        replace(&s, &src, &dest, &prog).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"version 2, longer");
        assert_eq!(s.leftovers(), Vec::<String>::new());
    }

    /// #123: a file changed on the server is told from the one downloaded.
    #[test]
    #[ignore]
    fn a_change_on_the_server_is_noticed() {
        let s = Sshd::start("version", "");
        let dest = s.remote("f");
        for native in [true, false] {
            ssh::ENABLED.store(native, Ordering::Relaxed);
            let version = || sftp_version(&s.srv, &dest, false).unwrap();
            let _ = fs::remove_file(&dest);
            assert_eq!(version(), None, "native={native}");
            fs::write(&dest, b"one").unwrap();
            let base = version();
            assert!(base.is_some() && base == version(), "native={native}");
            fs::write(&dest, b"three").unwrap();
            let p = JobProgress::default();
            assert!(changed_on_server(base.as_deref(), version().as_deref(), &p, &dest), "native={native}");
        }
    }

    /// #127, #128: one bad item doesn't stop the others, and cancelling keeps
    /// what is complete.
    #[test]
    #[ignore]
    fn an_upload_of_several_items_goes_on_and_keeps_what_is_done() {
        let s = Sshd::start("several", "");
        for n in ["a", "b", "c"] {
            fs::write(s.local(n), n).unwrap();
        }
        fs::set_permissions(s.local("a"), fs::Permissions::from_mode(0)).unwrap();
        let job = |names: &[&str]| RemoteJob::Upload {
            server: s.srv.clone(),
            dir: s.dir.join("remote").to_string_lossy().into_owned(),
            locals: names.iter().map(|n| s.local(n)).collect(),
            plan: Arc::default(),
        };
        let abc = job(&["a", "b", "c"]);
        let prog = Arc::new(JobProgress::default());
        let e = run_remote_job(&abc, &prog, false).unwrap_err();
        assert!(e.starts_with("1 of 3 items failed: “a”"), "{e}");
        assert_eq!((fs::read(s.remote("b")).unwrap(), fs::read(s.remote("c")).unwrap()), (b"b".to_vec(), b"c".to_vec()));
        // Retry sends only the missing one.
        fs::set_permissions(s.local("a"), fs::Permissions::from_mode(0o644)).unwrap();
        run_remote_job(&abc, &Arc::new(prog.retry()), false).unwrap();
        assert_eq!(names_in(&s.dir.join("remote")).len(), 3);

        fs::write(s.local("big"), noise(40 << 20, 3)).unwrap();
        fs::write(s.local("small"), b"small").unwrap();
        let prog = Arc::new(JobProgress::default());
        let p = prog.clone();
        let t = std::thread::spawn(move || {
            while p.done.load(Ordering::Relaxed) < 4 << 20 {
                std::thread::sleep(Duration::from_millis(1));
            }
            p.cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(run_remote_job(&job(&["small", "big"]), &prog, false).unwrap_err(), "cancelled");
        t.join().unwrap();
        discard_upload(&s.srv, &prog, false);
        assert_eq!(fs::read(s.remote("small")).unwrap(), b"small");
        assert!(!Path::new(&s.remote("big")).exists());
        assert_eq!(s.leftovers(), Vec::<String>::new());
    }

    /// #131: folders are deleted over SFTP, without following links.
    #[test]
    #[ignore]
    fn a_folder_is_deleted_without_a_shell() {
        let s = Sshd::start("delete", "");
        let conf = s.dir.join("sshd_config");
        assert!(fs::read_to_string(&conf).unwrap().contains("Subsystem"));
        for native in [true, false] {
            ssh::ENABLED.store(native, Ordering::Relaxed);
            let kept = s.dir.join("remote/kept");
            fs::create_dir_all(&kept).unwrap();
            fs::write(kept.join("f"), b"x").unwrap();
            let top = s.dir.join("remote/it's a \"tree\"");
            fs::create_dir_all(top.join("sub/deep")).unwrap();
            for i in 0..100 {
                fs::write(top.join(format!("sub/{i}")), b"x").unwrap();
            }
            std::os::unix::fs::symlink(&kept, top.join("sub/link")).unwrap();
            sftp_delete(&s.srv, &top.to_string_lossy(), false).unwrap();
            assert!(!top.exists(), "native={native}");
            assert_eq!(fs::read(kept.join("f")).unwrap(), b"x", "native={native}");
            assert!(sftp_delete(&s.srv, &top.to_string_lossy(), false).is_err(), "gone already: native={native}");
        }
    }

    /// GHSA-5694: what replaces a private file is private while it arrives.
    #[test]
    #[ignore]
    fn a_private_file_stays_private_while_it_is_replaced() {
        let s = Sshd::start("private", "");
        let (src, dest) = (s.local("f"), s.remote("f"));
        fs::write(&src, noise(60 << 20, 9)).unwrap();
        for native in [true, false] {
            ssh::ENABLED.store(native, Ordering::Relaxed);
            fs::write(&dest, b"old").unwrap();
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o600)).unwrap();
            let (dir, stop) = (s.dir.join("remote"), Arc::new(AtomicBool::new(false)));
            let watch = stop.clone();
            let t = std::thread::spawn(move || {
                let mut seen = Vec::new();
                while !watch.load(Ordering::Relaxed) {
                    for e in fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".shuffle-")) {
                        seen.extend(e.metadata().map(|m| m.permissions().mode() & 0o777));
                    }
                }
                seen
            });
            replace(&s, &src, &dest, &Arc::default()).unwrap();
            stop.store(true, Ordering::Relaxed);
            let seen = t.join().unwrap();
            assert!(!seen.is_empty() && seen.iter().all(|m| m & 0o077 == 0), "native={native}: {seen:x?}");
            assert_eq!(mode(&dest), 0o600);
        }
    }

    /// #132: a server that never answers doesn't hold up a cancelled job.
    #[test]
    #[ignore]
    fn a_job_is_cancelled_while_it_is_still_connecting() {
        let _s = Sshd::start("silent-config", ""); // (for its ssh_config)
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        ssh::ENABLED.store(true, Ordering::Relaxed);
        let srv = parse_sftp_url(&format!("x@127.0.0.1:{}", silent.local_addr().unwrap().port())).unwrap();
        let prog = Arc::new(JobProgress::default());
        let p = prog.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            p.cancel.store(true, Ordering::Relaxed);
        });
        let t = Instant::now();
        let e = sftp_get_job(&srv, "/f", &scratch("silent").join("f"), false, &prog, false).unwrap_err();
        assert_eq!(e, "cancelled");
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }

    /// The connection is cut at every point of a save over an existing file:
    /// the old or the new version is always there whole, and the save, retried,
    /// always lands. With and without the server's atomic replace.
    #[test]
    #[ignore]
    fn a_save_cut_anywhere_never_damages_the_file() {
        for args in ["", "-P posix-rename"] {
            let s = Sshd::start("cut", args);
            let (old, new) = (noise(3000, 7), noise(5000, 99));
            let (src, dest) = (s.local("f.conf"), s.remote("f.conf"));
            fs::write(&src, &new).unwrap();
            for refuse in [false, true] {
                for down in [false, true] {
                    let mut cut = 0;
                    loop {
                        fs::write(&dest, &old).unwrap();
                        sftp_home(&s.srv, false).unwrap();
                        let (a, b) = if down { (i64::MAX, cut) } else { (cut, i64::MAX) };
                        s.cut_after(a, b, refuse);
                        let prog = Arc::new(JobProgress::default());
                        let mut r = replace(&s, &src, &dest, &prog);
                        let hit = s.wire.hit.load(Ordering::SeqCst);
                        s.heal();
                        let at = format!("args={args:?} refuse={refuse} down={down} cut={cut} {r:?}");
                        if r.is_err() {
                            assert!(refuse, "{at}");
                            let whole = |p: PathBuf| fs::read(p).is_ok_and(|d| d == old || d == new);
                            let kept = whole(PathBuf::from(&dest))
                                || s.leftovers().iter().any(|n| n.ends_with(".old") && whole(s.remote(n).into()));
                            assert!(kept, "neither version is whole: {at}");
                            if cut % 200 == 0 {
                                // Given up instead of retried: the old one is back.
                                discard_upload(&s.srv, &prog, false);
                                assert!(whole(PathBuf::from(&dest)), "{at}");
                                assert_eq!(s.leftovers(), Vec::<String>::new(), "{at}");
                            }
                            r = replace(&s, &src, &dest, &Arc::new(prog.retry()));
                        }
                        assert_eq!(r, Ok(()), "{at}");
                        assert_eq!(fs::read(&dest).unwrap(), new, "{at}");
                        assert_eq!(s.leftovers(), Vec::<String>::new(), "{at}");
                        if !hit {
                            break; // the whole save fitted before the cut
                        }
                        cut += 100;
                    }
                    assert!(cut > 500);
                }
            }
        }
    }

    /// #88: a retry after a lost connection never keeps bytes of the version
    /// that was there before, nor of an earlier version of the local file.
    #[test]
    #[ignore]
    fn a_retry_only_continues_its_own_bytes() {
        let s = Sshd::start("resume", "");
        let (old, new) = (noise(20 << 20, 3), noise(20 << 20, 5));
        let (src, dest) = (s.local("big.bin"), s.remote("big.bin"));
        fs::write(&src, &new).unwrap();
        fs::write(&dest, &old).unwrap();
        // The connection is already dead when the save starts.
        s.cut_after(0, i64::MAX, false);
        replace(&s, &src, &dest, &Arc::default()).unwrap();
        assert!(fs::read(&dest).unwrap() == new, "old and new content mixed");
        // Cut at 12 MiB and refused: the retry continues, not from zero.
        fs::write(&dest, &old).unwrap();
        s.cut_after(12 << 20, i64::MAX, true);
        let prog = Arc::new(JobProgress::default());
        replace(&s, &src, &dest, &prog).unwrap_err();
        assert!(fs::read(&dest).unwrap() == old);
        s.heal();
        s.cut_after(16 << 20, i64::MAX, true); // too little for all 20 MiB again
        replace(&s, &src, &dest, &Arc::new(prog.retry())).unwrap();
        assert!(fs::read(&dest).unwrap() == new);
        s.heal();
        // The local file changed between the tries: all of it is sent anew.
        s.cut_after(12 << 20, i64::MAX, true);
        let prog = Arc::new(JobProgress::default());
        replace(&s, &src, &dest, &prog).unwrap_err();
        s.heal();
        fs::write(&src, &old).unwrap();
        replace(&s, &src, &dest, &Arc::new(prog.retry())).unwrap();
        assert!(fs::read(&dest).unwrap() == old);
        // Downloads: an unrelated file under the final name isn't "resumed".
        let back = s.local("back.bin");
        fs::write(&back, &new[..5 << 20]).unwrap();
        s.cut_after(i64::MAX, 0, false);
        sftp_get(&s.srv, &dest, &back, false).unwrap();
        assert!(fs::read(&back).unwrap() == old);
        let taken = sftp_get_job(&s.srv, &dest, &back, false, &Arc::default(), false);
        assert_eq!(taken.unwrap_err(), NAME_TAKEN);
        fs::remove_file(&back).unwrap();
        for f in s.leftovers() {
            let _ = fs::remove_file(s.local(&f));
        }
        // Cut half way: nothing under the final name until the retry is done.
        s.cut_after(i64::MAX, 12 << 20, true);
        let prog = Arc::new(JobProgress::default());
        sftp_get_job(&s.srv, &dest, &back, false, &prog, false).unwrap_err();
        assert!(!back.exists());
        s.heal();
        s.cut_after(i64::MAX, 14 << 20, true);
        sftp_get_job(&s.srv, &dest, &back, false, &Arc::new(prog.retry()), false).unwrap();
        s.heal();
        assert!(fs::read(&back).unwrap() == old);
        // Changed on the server between the tries.
        s.cut_after(i64::MAX, 12 << 20, true);
        let prog = Arc::new(JobProgress::default());
        sftp_get_job(&s.srv, &dest, &back, true, &prog, false).unwrap_err();
        s.heal();
        std::thread::sleep(Duration::from_millis(1100)); // SFTP dates have whole seconds
        fs::write(&dest, &new).unwrap();
        sftp_get_job(&s.srv, &dest, &back, true, &Arc::new(prog.retry()), false).unwrap();
        assert!(fs::read(&back).unwrap() == new);
        assert_eq!(s.leftovers(), Vec::<String>::new());
    }

    /// #93: what a save keeps (permissions, symlinks), where it falls back to
    /// writing in place, and what it refuses. Natively and with the commands,
    /// with and without the server's atomic replace.
    #[test]
    #[ignore]
    fn a_save_keeps_permissions_links_and_read_only_folders() {
        for args in ["", "-P posix-rename"] {
            let s = Sshd::start("keep", args);
            for native in [true, false] {
                ssh::ENABLED.store(native, Ordering::Relaxed);
                let at = format!("args={args:?} native={native}");
                let src = s.local("it's [a] \"file\" $x.conf");
                fs::write(&src, b"new").unwrap();
                let save = |dest: &str| replace(&s, &src, dest, &Arc::default());
                let put = |name: &str, perms: u32| {
                    let p = s.remote(name);
                    let _ = fs::remove_file(&p);
                    fs::write(&p, b"the old one").unwrap();
                    fs::set_permissions(&p, fs::Permissions::from_mode(perms)).unwrap();
                    p
                };
                for perms in [0o600, 0o640, 0o755, 0o4711] {
                    let p = put("it's [b] \"file\" $y.conf", perms);
                    let ino = fs::metadata(&p).unwrap().ino();
                    save(&p).unwrap();
                    assert_eq!((fs::read(&p).unwrap(), mode(&p)), (b"new".to_vec(), perms), "{at}");
                    assert_ne!(fs::metadata(&p).unwrap().ino(), ino, "swapped in, not rewritten: {at}");
                }
                // A symlink stays one; its target gets the content.
                let real = put("real.conf", 0o640);
                for (name, to) in [("rel", "real.conf"), ("abs", real.as_str()), ("twice", "rel")] {
                    let link = s.remote(name);
                    let _ = fs::remove_file(&link);
                    std::os::unix::fs::symlink(to, &link).unwrap();
                    fs::write(&real, b"the old one").unwrap();
                    save(&link).unwrap();
                    assert!(fs::symlink_metadata(&link).unwrap().is_symlink(), "{at}");
                    assert_eq!((fs::read(&real).unwrap(), mode(&real)), (b"new".to_vec(), 0o640), "{at}");
                }
                // The folder isn't writable, the file is: written in place.
                let ro = s.dir.join("remote/ro");
                fs::create_dir_all(&ro).unwrap();
                fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
                let p = put("ro/f", 0o644);
                fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
                save(&p).unwrap();
                assert_eq!(fs::read(&p).unwrap(), b"new", "{at}");
                fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
                // A read-only file is refused and left alone.
                let p = put("locked", 0o444);
                let e = save(&p).unwrap_err();
                assert!(e.contains("ermission denied"), "{at}: {e}");
                assert_eq!(fs::read(&p).unwrap(), b"the old one");
                // A new file; and a job never takes a name that is taken.
                let fresh = s.remote("fresh");
                let _ = fs::remove_file(&fresh);
                let job = || sftp_upload_job(&s.srv, &src, &fresh, false, &Arc::default(), false);
                job().unwrap();
                fs::write(&fresh, b"a colleague's").unwrap();
                assert_eq!(job().unwrap_err(), NAME_TAKEN, "{at}");
                assert_eq!(fs::read(&fresh).unwrap(), b"a colleague's");
                // And back down.
                let back = s.local("back");
                sftp_get(&s.srv, &real, &back, false).unwrap();
                assert_eq!(fs::read(&back).unwrap(), b"new");
                assert!(quarantine_of(&back).unwrap().ends_with(";Shuffle;"), "{at}");
                assert_eq!(s.leftovers(), Vec::<String>::new(), "{at}");
            }
        }
    }

    /// #97: a folder with links and unreadable parts uploads the rest and says
    /// what it left out.
    #[test]
    #[ignore]
    fn a_folder_upload_skips_and_reports_what_it_cannot_send() {
        let s = Sshd::start("folder", "");
        let top = s.local("proj");
        fs::create_dir_all(top.join("locked")).unwrap();
        fs::create_dir_all(top.join("sub [1]")).unwrap();
        fs::write(top.join("sub [1]/a \"b\".txt"), b"a").unwrap();
        fs::write(top.join("secret"), b"s").unwrap();
        fs::write(top.join("z.txt"), b"z").unwrap();
        std::os::unix::fs::symlink("sub [1]/a \"b\".txt", top.join("to-file")).unwrap();
        std::os::unix::fs::symlink("..", top.join("to-folder")).unwrap();
        std::os::unix::fs::symlink("nowhere", top.join("broken")).unwrap();
        for p in ["locked", "secret"] {
            fs::set_permissions(top.join(p), fs::Permissions::from_mode(0)).unwrap();
        }
        for native in [true, false] {
            ssh::ENABLED.store(native, Ordering::Relaxed);
            let dest = s.remote(&format!("proj {native}"));
            let prog = Arc::new(JobProgress::default());
            sftp_upload_job(&s.srv, &top, &dest, false, &prog, false).unwrap();
            let d = Path::new(&dest);
            assert_eq!(names_in(d), ["sub [1]", "z.txt", "to-file"].map(String::from).into_iter().collect());
            assert_eq!(fs::read(d.join("sub [1]/a \"b\".txt")).unwrap(), b"a");
            assert_eq!(fs::read(d.join("to-file")).unwrap(), b"a");
            assert_eq!(prog.done.load(Ordering::Relaxed), 3);
            let said = skipped_notice(&prog).unwrap();
            assert!(said.starts_with("4 items not uploaded"), "{said}");
            for n in ["“broken” (a broken link)", "“to-folder” (a link to a folder)", "“locked” (Permission", "“secret” (Permission"] {
                assert!(said.contains(n), "{said}");
            }
            // The same job again has nothing left to do; another finds the
            // name taken.
            sftp_upload_job(&s.srv, &top, &dest, false, &Arc::new(prog.retry()), false).unwrap();
            let e = sftp_upload_job(&s.srv, &top, &dest, false, &Arc::default(), false).unwrap_err();
            assert_eq!(e, NAME_TAKEN);
        }
    }

    /// #94: renaming, or making a file, never replaces what has the name.
    #[test]
    #[ignore]
    fn a_rename_or_new_file_never_replaces() {
        for args in ["", "-P posix-rename"] {
            let s = Sshd::start("rename", args);
            for native in [true, false] {
                ssh::ENABLED.store(native, Ordering::Relaxed);
                let at = format!("args={args:?} native={native}");
                let (draft, last) = (s.remote("draft [1].txt"), s.remote("final \"2\".txt"));
                fs::write(&draft, b"draft").unwrap();
                fs::write(&last, b"a colleague's").unwrap();
                assert_eq!(sftp_rename(&s.srv, &draft, &last, false).unwrap_err(), NAME_TAKEN, "{at}");
                assert!(sftp_touch(&s.srv, &last, false).is_err(), "{at}");
                assert_eq!((fs::read(&draft).unwrap(), fs::read(&last).unwrap()), (b"draft".to_vec(), b"a colleague's".to_vec()));
                fs::remove_file(&last).unwrap();
                sftp_rename(&s.srv, &draft, &last, false).unwrap();
                assert_eq!(fs::read(&last).unwrap(), b"draft", "{at}");
                fs::remove_file(&last).unwrap();
                sftp_touch(&s.srv, &last, false).unwrap();
                assert_eq!(fs::read(&last).unwrap(), b"", "{at}");
                // Folders too.
                let (d1, d2) = (s.remote("dir a"), s.remote("dir b"));
                for d in [&d1, &d2] {
                    let _ = fs::remove_dir_all(d);
                    fs::create_dir(d).unwrap();
                }
                assert_eq!(sftp_rename(&s.srv, &d1, &d2, false).unwrap_err(), NAME_TAKEN, "{at}");
                fs::remove_dir(&d2).unwrap();
                sftp_rename(&s.srv, &d1, &d2, false).unwrap();
                assert!(Path::new(&d2).is_dir() && !Path::new(&d1).exists(), "{at}");
                assert_eq!(s.leftovers(), Vec::<String>::new(), "{at}");
            }
        }
    }

    /// A folder upload cut half way and retried ends up complete.
    #[test]
    #[ignore]
    fn a_folder_upload_survives_lost_connections() {
        let s = Sshd::start("tree", "");
        let top = s.local("tree");
        for i in 0..20 {
            fs::create_dir_all(top.join(format!("d{i}"))).unwrap();
            fs::write(top.join(format!("d{i}/f")), noise(700, 40 + i)).unwrap();
        }
        for (n, cut) in (0..24_000).step_by(1500).enumerate() {
            let dest = s.remote(&format!("t{n}"));
            sftp_home(&s.srv, false).unwrap();
            let refuse = n % 2 == 0;
            s.cut_after(cut, i64::MAX, refuse);
            let prog = Arc::new(JobProgress::default());
            let r = sftp_upload_job(&s.srv, &top, &dest, false, &prog, false);
            s.heal();
            if r.is_err() {
                assert!(refuse, "{r:?}");
                sftp_upload_job(&s.srv, &top, &dest, false, &Arc::new(prog.retry()), false).unwrap();
            }
            for i in 0..20 {
                let f = Path::new(&dest).join(format!("d{i}/f"));
                assert!(fs::read(f).unwrap() == noise(700, 40 + i), "cut={cut}");
            }
        }
    }

    /// A cancelled upload or download leaves nothing behind, and the file it
    /// would have replaced untouched.
    #[test]
    #[ignore]
    fn cancelling_a_transfer_cleans_up() {
        let s = Sshd::start("cancel", "");
        let data = noise(40 << 20, 11);
        let (src, dest) = (s.local("big"), s.remote("big"));
        fs::write(&src, &data).unwrap();
        fs::write(&dest, b"old").unwrap();
        let cancel_midway = |prog: &Arc<JobProgress>| {
            let p = prog.clone();
            std::thread::spawn(move || {
                while p.done.load(Ordering::Relaxed) < 4 << 20 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                p.cancel.store(true, Ordering::Relaxed);
            })
        };
        let prog = Arc::new(JobProgress::default());
        let t = cancel_midway(&prog);
        assert_eq!(replace(&s, &src, &dest, &prog).unwrap_err(), "cancelled");
        t.join().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        fs::write(&dest, &data).unwrap();
        let prog = Arc::new(JobProgress::default());
        let t = cancel_midway(&prog);
        let back = s.local("back");
        assert_eq!(sftp_get_job(&s.srv, &dest, &back, false, &prog, false).unwrap_err(), "cancelled");
        t.join().unwrap();
        assert!(!back.exists());
        assert_eq!(s.leftovers(), Vec::<String>::new());
    }
}

#[test]
fn plan_upload_leaves_out_and_notes_what_it_cannot_send() {
    let d = scratch("plan-upload");
    let top = d.join("top");
    fs::create_dir_all(top.join("sub")).unwrap();
    fs::write(top.join("sub/f"), b"12345").unwrap();
    std::os::unix::fs::symlink("sub/f", top.join("file-link")).unwrap();
    std::os::unix::fs::symlink("sub", top.join("dir-link")).unwrap();
    std::os::unix::fs::symlink("gone", top.join("broken")).unwrap();
    let mut skipped = Vec::new();
    let plan = plan_upload(&top, "/srv/top", &mut skipped).unwrap();
    let got: Vec<(&str, Option<u64>)> = plan.iter().map(|p| (p.1.as_str(), p.2)).collect();
    assert_eq!(got, [("/srv/top", None), ("/srv/top/file-link", Some(5)), ("/srv/top/sub", None), ("/srv/top/sub/f", Some(5))]);
    assert_eq!(skipped, ["“broken” (a broken link)", "“dir-link” (a link to a folder)"]);
    // Asked for by itself, a link to a folder is followed; nothing at all is an error.
    let plan = plan_upload(&top.join("dir-link"), "/srv/x", &mut skipped).unwrap();
    assert_eq!(plan.len(), 2);
    assert!(plan_upload(&top.join("broken"), "/srv/x", &mut skipped).is_err());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn an_edited_server_file_is_sent_however_late_or_however_it_is_saved() {
    let d = scratch("remote-edit");
    fs::create_dir_all(d.join("ab12")).unwrap();
    let local = d.join("ab12/site.conf");
    let write = |text: &str, secs_ago: u64| {
        fs::write(&local, text).unwrap();
        let t = SystemTime::now() - Duration::from_secs(secs_ago);
        fs::File::options().write(true).open(&local).unwrap().set_modified(t).unwrap();
        file_mtime(&local)
    };
    let got = write("v1", 200_000); // downloaded more than two days ago
    mark_synced(&local, got, Some("2 100"));
    let mut e = RemoteEdit {
        server: SftpServer::default(),
        remote: "/etc/site.conf".into(),
        local: local.clone(),
        synced: got,
        base: None,
        seen: None,
        asked: None,
        replace: false,
        opening: false,
        uploading: false,
        retry_at: None,
        prog: Arc::default(),
    };
    assert!(!e.due(got) && !has_unsent_edits(&local));
    // An editor replacing the file: gone for a moment, then back changed.
    fs::remove_file(&local).unwrap();
    assert!(!e.due(file_mtime(&local)) && !has_unsent_edits(&local));
    let saved = write("v2", 5);
    assert!(e.due(saved));
    // Not sent yet: another run of the app must not download over it.
    assert!(has_unsent_edits(&local));
    e.uploading = true;
    assert!(!e.due(saved));
    e.uploading = false;
    (e.synced, e.retry_at) = (saved, None);
    mark_synced(&local, saved, None);
    assert!(!e.due(saved) && !has_unsent_edits(&local));
    // A save still in progress waits; so does a copy being downloaded.
    assert!(!e.due(write("v3", 0)));
    let saved = write("v3", 5);
    e.opening = true;
    assert!(!e.due(saved));
    e.opening = false;
    // Dated in the future: sent once it has stopped changing (#126).
    let t = SystemTime::now() + Duration::from_secs(9000);
    fs::File::options().write(true).open(&local).unwrap().set_modified(t).unwrap();
    let ahead = file_mtime(&local);
    assert!(!e.due(ahead));
    e.seen = ahead;
    assert!(e.due(ahead));
    // Asked about a change on the server: waits for the next save.
    e.asked = ahead;
    assert!(!e.due(ahead) && e.due(write("v4", 5)));
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn a_change_made_on_the_server_meanwhile_is_not_overwritten() {
    let (p, at) = (JobProgress::default(), "/srv/f");
    assert!(!changed_on_server(Some("5 100"), Some("5 100"), &p, at));
    assert!(changed_on_server(Some("5 100"), Some("5 101"), &p, at));
    assert!(changed_on_server(None, Some("5 100"), &p, at), "not known what it was made from");
    assert!(!changed_on_server(Some("5 100"), None, &p, at), "deleted there: nothing to lose");
    // Our own earlier try, whose answer was lost.
    p.set_part(at, Some(Part { swapping: true, stamp: (7, None), ..Default::default() }));
    assert!(!changed_on_server(Some("5 100"), Some("7 200"), &p, at));
    assert!(changed_on_server(Some("5 100"), Some("8 200"), &p, at));
    let p = JobProgress::default();
    p.touched.store(true, Ordering::Relaxed);
    assert!(!changed_on_server(Some("5 100"), Some("3 200"), &Arc::new(p.retry()), at));
    let ls = "sftp> ls -lan \"/srv/f\"\n-rw-r--r--    1 501      20             42 Dec 28 10:00 /srv/f\n";
    assert_eq!(parse_cli_version(ls).as_deref(), Some("42 Dec 28 10:00"));
}

#[test]
fn copies_of_server_files_are_kept_until_the_server_has_them() {
    let d = scratch("edits-dir");
    let (old, root) = (d.join("tmp"), d.join("kept"));
    let srv = SftpServer { host: "h".into(), ..Default::default() };
    let make = |root: &Path, remote: &str, synced: Option<u64>| {
        let f = remote_edit_path(root, &srv, remote).unwrap();
        fs::write(&f, remote).unwrap();
        if let Some(days) = synced {
            mark_synced(&f, file_mtime(&f), Some("1 2"));
            let t = SystemTime::now() - Duration::from_secs(days * 24 * 3600);
            fs::File::options().write(true).open(synced_marker(&f).unwrap()).unwrap().set_modified(t).unwrap();
        }
        f
    };
    // From 0.5.10 (no note of what was sent) and 0.6.0, in the old place.
    make(&old, "/unmarked", None);
    make(&old, "/moved", Some(1));
    make(&old, "/done", Some(30));
    let unsent = make(&old, "/unsent", Some(30));
    fs::write(&unsent, "changed since").unwrap();
    fs::File::options().write(true).open(&unsent).unwrap().set_modified(SystemTime::now() + Duration::from_secs(5)).unwrap();
    tidy_remote_edits(&old, &root);
    let at = |remote: &str| remote_edit_path(&root, &srv, remote).unwrap();
    assert!(at("/unmarked").exists() && has_unsent_edits(&at("/unmarked")), "may hold a change: kept, and not downloaded over");
    assert!(at("/moved").exists() && !has_unsent_edits(&at("/moved")));
    assert_eq!(read_synced(&at("/moved")).1.as_deref(), Some("1 2"));
    assert!(at("/unsent").exists() && has_unsent_edits(&at("/unsent")), "never removed, however old");
    assert!(!at("/done").exists());
    assert!(!has_unsent_edits(&at("/never-opened")));
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn editing_a_saved_server_replaces_it() {
    let srv = |addr: &str| parse_sftp_url(addr).unwrap();
    let mut list = vec![srv("a@one"), srv("b@two"), srv("c@three")];
    let old = put_server(&mut list, srv("z@two:22"), Some("b@two"));
    assert_eq!(old.unwrap().display(), "b@two");
    let shown = |l: &[SftpServer]| l.iter().map(|s| s.display()).collect::<Vec<_>>();
    assert_eq!(shown(&list), ["a@one", srv("z@two:22").display().as_str(), "c@three"]);
    // Onto the address of another one: that one goes.
    put_server(&mut list, srv("c@three"), Some("a@one"));
    assert_eq!(shown(&list), ["c@three", srv("z@two:22").display().as_str()]);
    assert!(put_server(&mut list, srv("new"), None).is_none());
    assert_eq!(list.len(), 3);
}

#[test]
fn a_port_is_a_port_or_an_error() {
    assert_eq!(["", " 22 ", "65535", "0", "70000", "22a", "-1"].map(parse_port), [Some(0), Some(22), Some(65535), None, None, None, None]);
    let at = |s: &str| parse_sftp_url(s).map(|s| (s.host, s.port));
    assert_eq!(at("me@host:2200/srv"), Some(("host".into(), 2200)));
    assert_eq!(at("host:"), Some(("host".into(), 0)));
    assert_eq!((at("host:70000"), at("host:22a")), (None, None));
    assert_eq!(at("me@[fe80::1]:22"), Some(("[fe80::1]".into(), 22)));
    assert_eq!(at("[fe80::1]"), Some(("[fe80::1]".into(), 0)));
    assert_eq!(at("fe80::1"), Some(("fe80::1".into(), 0)));
}

#[test]
fn a_colon_in_a_user_name_survives_a_restart() {
    let line = "nas\tnas\tacme:alex\t0\t\ttrue\tfalse\n";
    let (list, old) = parse_sftp_servers(line);
    assert!(old && list[0].user == "acme", "an old list may hold a password there");
    let (list, old) = parse_sftp_servers(&format!("# Shuffle servers 2\n{line}"));
    assert!(!old);
    assert_eq!((list.len(), list[0].user.as_str(), list[0].use_password), (1, "acme:alex", true));
}

#[test]
fn enter_acts_on_listed_items_of_a_server_too() {
    let mut tab = Tab::new(PathBuf::from("/srv/www"));
    tab.entries = vec![entry("index.html", false, 1, None)];
    assert!(tab.lists(Path::new("/srv/www/index.html")));
    assert!(!tab.lists(Path::new("/srv/www/gone")) && !tab.lists(Path::new("/srv/index.html")));
    assert_eq!((below_home("~"), below_home("~/a b"), below_home("~bob"), below_home("/x")), (Some(""), Some("a b"), None, None));
}

#[test]
fn saved_server_addresses_never_hold_a_password() {
    for (typed, kept) in [
        ("smb://host/share", Some("smb://host/share")),
        ("smb://alex@host/share", Some("smb://alex@host/share")),
        ("smb://alex:pw@host/share", Some("smb://alex@host/share")),
        ("smb://WORK;alex:pw@host/share", Some("smb://WORK;alex@host/share")),
        ("afp://alex:p%40ss%3Aw%2Frd@host:548/a%20b", Some("afp://alex@host:548/a%20b")),
        ("ftp://alex:p@ss:w@rd@host", Some("ftp://alex@host")),
        ("ftp://alex%3apw@host", Some("ftp://alex@host")),
        ("https://alex:pw@[fe80::1%25en0]:8443/dav", Some("https://alex@[fe80::1%25en0]:8443/dav")),
        ("smb://[fe80::1]/me@work", Some("smb://[fe80::1]/me@work")),
        ("smb://host/me@work", Some("smb://host/me@work")),
        ("smb://:pw@host/share", Some("smb://host/share")),
        ("sftp://alex:@host", Some("sftp://alex@host")),
        // Can't be told apart for sure: not kept at all.
        ("smb://alex:pa/ss@host/share", None),
        ("smb://alex:p@ss/word@host/share", None),
        ("smb://alex:pa#ss@host/share", None),
    ] {
        assert_eq!(without_password(typed).as_deref(), kept, "{typed}");
    }
}

#[test]
fn an_sftp_address_with_a_password_keeps_it_out_of_the_server() {
    let s = parse_sftp_url("alex:p@ss%2Fword@host:2200/srv").unwrap();
    assert_eq!((s.user.as_str(), s.host.as_str(), s.port, s.name.as_str()), ("alex", "host", 2200, "host"));
    assert_eq!(sftp_url_password("alex:p@ss%2Fword@host:2200/srv").as_deref(), Some("p@ss/word"));
    assert_eq!(sftp_url_password("alex:100%@host").as_deref(), Some("100%"));
    assert_eq!(sftp_url_password("alex@host:22"), None);
    assert_eq!(sftp_url_password("host:22"), None);
    // As an earlier version saved "alex:p@ss@host".
    let mut old = SftpServer { name: "ss@host".into(), user: "alex:p".into(), host: "ss@host".into(), ..Default::default() };
    assert!(drop_saved_password(&mut old));
    assert_eq!((old.name.as_str(), old.display().as_str()), ("host", "alex@host"));
    assert!(!drop_saved_password(&mut old));
}

#[test]
fn passwords_saved_before_are_scrubbed_and_the_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("server-history");
    let file = d.join("servers.txt");
    let mode = || fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    fs::write(&file, "smb://alex:hunter2@nas/a\nsmb://alex@nas/a\nftp://x:hunter2/3@h/y\nafp://old/b").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let want = ["smb://alex@nas/a", "afp://old/b"];
    assert_eq!(load_server_history(&file), want);
    assert_eq!(fs::read_to_string(&file).unwrap(), want.join("\n"));
    assert_eq!(mode(), 0o600);
    // Nothing to scrub: only the mode is put right.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(load_server_history(&file), want);
    assert_eq!(mode(), 0o600);
    fs::remove_file(&file).unwrap();
    save_server_history(&file, &[want[0].to_string()]);
    assert_eq!(mode(), 0o600);
    let _ = fs::remove_dir_all(&d);
}

fn quarantine_of(p: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(p).output().unwrap();
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[test]
fn downloads_are_quarantined_before_they_have_their_name() {
    let d = scratch("quarantine");
    let f = d.join("tool.command");
    fs::write(&f, b"#!/bin/sh\n").unwrap();
    let key = f.to_string_lossy().into_owned();
    // As downloads get their name: marked by then.
    let prog = JobProgress::default();
    fs::rename(&f, d.join("temp")).unwrap();
    prog.set_part(&key, Some(Part { temp: "temp".into(), ..Default::default() }));
    finish_download(&prog, &f, false).unwrap();
    let mark = quarantine_of(&f).unwrap();
    let fields: Vec<&str> = mark.split(';').collect();
    assert_eq!((fields[0], fields[2], fields.len()), ("0081", "Shuffle", 4), "{mark}");
    let when = i64::from_str_radix(fields[1], 16).unwrap();
    assert!((Local::now().timestamp() - when).abs() < 60);
    // One that is there already isn't replaced.
    assert!(Command::new("/usr/bin/xattr").args(["-w", "com.apple.quarantine", "0083;00000000;Safari;"]).arg(&f).status().unwrap().success());
    set_quarantine(&fs::File::open(&f).unwrap());
    assert_eq!(quarantine_of(&f).unwrap(), "0083;00000000;Safari;");
    let _ = fs::remove_dir_all(&d);
}

/// Every text the interface can show in another language: the literal in each
/// `tr("…")`, `trf!("…"` and `tn!("…")`, in source order.
fn source_texts() -> Vec<String> {
    let mut files: Vec<PathBuf> = fs::read_dir("src").unwrap().map(|e| e.unwrap().path()).collect();
    files.retain(|f| !matches!(f.file_name().unwrap().to_str(), Some("tests.rs" | "lang.rs")));
    files.sort_by_key(|f| (f.file_name().unwrap() != "main.rs", f.clone()));
    let mut out: Vec<String> = Vec::new();
    for f in files {
        let src = fs::read_to_string(&f).unwrap();
        for (at, _) in src.match_indices('"') {
            let before = src[..at].trim_end();
            let call = ["tr(", "trf!(", "tn!("].iter().any(|c| {
                before.strip_suffix(c).is_some_and(|b| !b.ends_with(|c: char| c.is_alphanumeric() || c == '_'))
            });
            if !call {
                continue;
            }
            let mut text = String::new();
            let mut chars = src[at + 1..].chars().peekable();
            loop {
                match chars.next().unwrap() {
                    '"' => break,
                    '\\' => match chars.next().unwrap() {
                        'n' => text.push('\n'),
                        'u' => {
                            let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                            text.push(char::from_u32(u32::from_str_radix(&hex, 16).unwrap()).unwrap());
                        }
                        '\n' => while chars.next_if(|c| c.is_whitespace()).is_some() {},
                        c => text.push(c),
                    },
                    c => text.push(c),
                }
            }
            if !out.contains(&text) {
                out.push(text);
            }
        }
    }
    out
}

fn translation_file(l: &lang::Language) -> String {
    format!("lang/{}.po", l.code)
}

/// Brings `lang/*.po` up to date with the source: adds new texts (still
/// untranslated), drops those no longer used, and keeps the rest as it is.
#[test]
#[ignore]
fn update_translations() {
    let texts = source_texts();
    for l in lang::LANGUAGES.iter().filter(|l| l.code != "en") {
        let old = fs::read_to_string(translation_file(l)).unwrap_or_default();
        let blocks: HashMap<String, &str> = old
            .split("\n\n")
            .filter_map(|b| lang::parse_po(b).pop().map(|(id, _)| (id, b.trim())))
            .collect();
        let header = format!("msgid \"\"\nmsgstr \"\"\n\"Language: {}\\n\"\n\"Content-Type: text/plain; charset=UTF-8\\n\"", l.code);
        let mut new = vec![blocks.get("").map_or(header, |b| b.to_string())];
        new.extend(texts.iter().map(|text| match blocks.get(text) {
            Some(block) => block.to_string(),
            None => {
                let id = text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
                format!("msgid \"{id}\"\nmsgstr \"\"")
            }
        }));
        fs::write(translation_file(l), new.join("\n\n") + "\n").unwrap();
    }
}

#[test]
fn translations_match_the_source() {
    let texts = source_texts();
    assert!(texts.len() > 500, "{}", texts.len());
    let holes = |s: &str| {
        let mut v: Vec<String> = s.split('{').skip(1).filter_map(|p| p.split_once('}')).map(|(n, _)| n.to_string()).collect();
        v.sort();
        v.dedup();
        v
    };
    for l in lang::LANGUAGES.iter().filter(|l| l.code != "en") {
        let mut pairs = lang::parse_po(&fs::read_to_string(translation_file(l)).unwrap());
        pairs.retain(|(id, _)| !id.is_empty());
        let ids: Vec<&String> = pairs.iter().map(|(id, _)| id).collect();
        assert!(ids.iter().copied().eq(&texts), "{} is out of date: run the update_translations test (see src/lang.rs)", translation_file(l));
        for (id, text) in pairs.iter().filter(|(_, t)| !t.is_empty()) {
            assert_eq!(holes(id), holes(text), "{}: the {{…}} of {id:?} and {text:?} differ", l.code);
            let ends = |s: &str| (s.starts_with(' '), s.ends_with(' '));
            assert!(id == ", " || ends(id) == ends(text), "{}: spaces around {text:?}", l.code);
            if id.starts_with('%') {
                let bad = chrono::format::StrftimeItems::new(text).any(|i| matches!(i, chrono::format::Item::Error));
                assert!(!bad, "{}: {text:?} isn't a date format", l.code);
            }
        }
    }
}

#[test]
fn values_are_filled_in_once() {
    let v = |s: &str| s.to_string();
    let values = [("name", v("a {items} {name}")), ("items", v("3 items"))];
    assert_eq!(lang::fill("{items}: “{name}” {other} {", &values), "3 items: “a {items} {name}” {other} {");
    assert_eq!(trf!("Copied {items}", items = 2), "Copied 2");
}

#[test]
fn the_macs_language_is_matched() {
    let code = |id: &str| lang::match_language(id).map(|i| lang::LANGUAGES[i].code);
    assert_eq!(code("es-MX"), Some("es"));
    assert_eq!(code("pt-PT"), Some("pt-BR"));
    assert_eq!(code("zh-Hans-CN"), Some("zh-Hans"));
    assert_eq!(code("zh"), Some("zh-Hans"));
    assert_eq!(code("zh-Hant-TW"), None);
    assert_eq!(code("en-GB"), Some("en"));
    assert_eq!(code("nl-NL"), None);
}
