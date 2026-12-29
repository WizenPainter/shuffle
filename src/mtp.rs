//! Android phones (and other MTP devices) over USB, through the pure-Rust
//! `mtp-rs`. A phone's files are addressed like any remote tab's paths: `/`
//! lists its storages as folders, `/Internal shared storage/DCIM/a.jpg` is a
//! file in one. Every function blocks on USB I/O, so callers run it on a
//! background thread.

use crate::*;
use chrono::TimeZone;
use futures::executor::block_on;
use mtp_rs::{ByteRange, MtpDevice, NewObjectInfo, ObjectHandle, ObjectInfo, Storage};
use std::io::{Read, Write};

/// A phone plugged in over USB. The serial number finds it again after it is
/// replugged; devices without one are found by their USB port instead.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct MtpPhone {
    pub(crate) serial: Option<String>,
    pub(crate) location: u64,
    /// "Pixel 9", as the phone reports itself.
    pub(crate) name: String,
}

/// Phones with an open MTP session. Opening one takes a moment and a phone
/// allows only one session, so it stays open until the phone goes away.
static OPEN: Mutex<Vec<(MtpPhone, Arc<MtpDevice>)>> = Mutex::new(Vec::new());

/// The phones plugged in right now (no session is opened to find them).
pub(crate) fn mtp_phones() -> Vec<MtpPhone> {
    let Ok(devices) = MtpDevice::list_devices() else {
        return Vec::new();
    };
    devices
        .into_iter()
        .map(|d| MtpPhone {
            name: d.product.or(d.manufacturer).unwrap_or_else(|| tr("Phone").into()),
            serial: d.serial_number,
            location: d.location_id,
        })
        .collect()
}

fn device(phone: &MtpPhone) -> Result<Arc<MtpDevice>, String> {
    let mut open = OPEN.lock().unwrap();
    if let Some((_, d)) = open.iter().find(|(p, _)| p == phone) {
        return Ok(d.clone());
    }
    let opened = match &phone.serial {
        Some(serial) => block_on(MtpDevice::open_by_serial(serial)),
        None => block_on(MtpDevice::open_by_location(phone.location)),
    }
    .map_err(|e| trf!("Couldn’t open {name}: {error}. Unlock the phone and choose “File transfer” for USB.", name = phone.name, error = e))?;
    let d = Arc::new(opened);
    open.push((phone.clone(), d.clone()));
    Ok(d)
}

/// Why a phone operation failed: the device said no, or something on the Mac
/// side (a local file, a name clash) did.
enum Failure {
    Device(mtp_rs::Error),
    Other(String),
}

impl From<mtp_rs::Error> for Failure {
    fn from(e: mtp_rs::Error) -> Self {
        Failure::Device(e)
    }
}

impl From<mtp_rs::UploadError> for Failure {
    fn from(e: mtp_rs::UploadError) -> Self {
        Failure::Device(e.source)
    }
}

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        Failure::Other(e.to_string())
    }
}

/// Run `op` on the phone's device; a phone that went away is forgotten, so
/// the next operation opens a fresh session once it is back.
fn with_device<T>(phone: &MtpPhone, op: impl FnOnce(&MtpDevice) -> Result<T, Failure>) -> Result<T, String> {
    let d = device(phone)?;
    op(&d).map_err(|failure| match failure {
        Failure::Device(e) => {
            if e.is_disconnected() {
                OPEN.lock().unwrap().retain(|(p, _)| p != phone);
            }
            e.to_string()
        }
        Failure::Other(message) => message,
    })
}

/// The storage a path starts with, and the rest of the path's names.
fn split_path(path: &str) -> (Option<&str>, Vec<&str>) {
    let mut names = path.split('/').filter(|n| !n.is_empty());
    let storage = names.next();
    (storage, names.collect())
}

fn storage_named(d: &MtpDevice, name: &str) -> Result<Storage, mtp_rs::Error> {
    block_on(d.storages())?
        .into_iter()
        .find(|s| s.info().description == name)
        .ok_or(mtp_rs::Error::NotFound)
}

fn child(st: &Storage, parent: Option<ObjectHandle>, name: &str) -> Result<Option<ObjectInfo>, mtp_rs::Error> {
    Ok(block_on(st.list_objects(parent))?.into_iter().find(|o| o.filename == name))
}

/// The object a path names below its storage (`None` = the storage root).
fn resolve(st: &Storage, names: &[&str]) -> Result<Option<ObjectInfo>, mtp_rs::Error> {
    let mut at: Option<ObjectInfo> = None;
    for name in names {
        let parent = at.as_ref().map(|o| o.handle);
        at = Some(child(st, parent, name)?.ok_or(mtp_rs::Error::NotFound)?);
    }
    Ok(at)
}

/// The storage, the handle of the folder holding the last name, and that name.
fn locate_parent<'a>(d: &MtpDevice, path: &'a str) -> Result<(Storage, Option<ObjectHandle>, &'a str), mtp_rs::Error> {
    let (Some(storage), names) = split_path(path) else {
        return Err(mtp_rs::Error::NotFound);
    };
    let Some((last, dirs)) = names.split_last() else {
        return Err(mtp_rs::Error::NotFound); // a storage itself can't be made or removed
    };
    let st = storage_named(d, storage)?;
    let parent = resolve(&st, dirs)?.map(|o| o.handle);
    Ok((st, parent, last))
}

fn to_system_time(t: Option<mtp_rs::DateTime>) -> Option<SystemTime> {
    let t = t?;
    Local
        .with_ymd_and_hms(t.year.into(), t.month.into(), t.day.into(), t.hour.into(), t.minute.into(), t.second.into())
        .single()
        .map(SystemTime::from)
}

pub(crate) fn mtp_list(phone: &MtpPhone, path: &str) -> Result<Vec<Entry>, String> {
    with_device(phone, |d| {
        let (storage, names) = split_path(path);
        let Some(storage) = storage else {
            let storages = block_on(d.storages())?;
            return Ok(storages
                .iter()
                .map(|s| Entry { name: s.info().description.clone(), is_dir: true, size: 0, modified: None, created: None, loaded: true, package: false, tag_colors: Vec::new() })
                .collect());
        };
        let st = storage_named(d, storage)?;
        let parent = match resolve(&st, &names)? {
            Some(o) if !o.is_folder() => return Err(mtp_rs::Error::NotFound.into()),
            o => o.map(|o| o.handle),
        };
        let mut entries: Vec<Entry> = block_on(st.list_objects(parent))?
            .into_iter()
            .map(|o| Entry {
                is_dir: o.is_folder(),
                size: if o.is_folder() { 0 } else { o.size },
                modified: to_system_time(o.modified),
                created: to_system_time(o.created),
                loaded: true,
                package: false,
                name: o.filename,
                tag_colors: Vec::new(),
            })
            .collect();
        sort_default(&mut entries);
        Ok(entries)
    })
}

pub(crate) fn mtp_mkdir(phone: &MtpPhone, path: &str) -> Result<(), String> {
    with_device(phone, |d| {
        let (st, parent, name) = locate_parent(d, path)?;
        block_on(st.create_folder(parent, name))?;
        Ok(())
    })
}

/// Create an empty file.
pub(crate) fn mtp_touch(phone: &MtpPhone, path: &str) -> Result<(), String> {
    with_device(phone, |d| {
        let (st, parent, name) = locate_parent(d, path)?;
        let empty = futures::stream::iter(Vec::<std::io::Result<bytes::Bytes>>::new());
        block_on(st.upload(parent, NewObjectInfo::file(name, 0), empty))?;
        Ok(())
    })
}

/// Rename in place (`from` and `to` share a folder, as inline rename does).
pub(crate) fn mtp_rename(phone: &MtpPhone, from: &str, to: &str) -> Result<(), String> {
    let (Some(from_dir), Some(new_name)) = (Path::new(from).parent(), Path::new(to).file_name()) else {
        return Err(tr("Nothing to rename").into());
    };
    if Path::new(to).parent() != Some(from_dir) {
        return Err(tr("A phone item can only be renamed within its folder").into());
    }
    let new_name = new_name.to_string_lossy().into_owned();
    with_device(phone, |d| {
        let (st, parent, name) = locate_parent(d, from)?;
        let obj = child(&st, parent, name)?.ok_or(mtp_rs::Error::NotFound)?;
        Ok(block_on(st.rename(obj.handle, &new_name))?)
    })
}

/// Delete a file, or a folder with everything in it (phones have no Trash).
pub(crate) fn mtp_delete(phone: &MtpPhone, path: &str) -> Result<(), String> {
    with_device(phone, |d| {
        let (st, parent, name) = locate_parent(d, path)?;
        let obj = child(&st, parent, name)?.ok_or(mtp_rs::Error::NotFound)?;
        Ok(delete_tree(&st, &obj)?)
    })
}

// Children first: not every device deletes a non-empty folder by itself.
fn delete_tree(st: &Storage, obj: &ObjectInfo) -> Result<(), mtp_rs::Error> {
    if obj.is_folder() {
        for c in block_on(st.list_objects(Some(obj.handle)))? {
            delete_tree(st, &c)?;
        }
    }
    block_on(st.delete(obj.handle))
}

/// Copy a local file or folder into the phone folder `dir`. An existing file
/// of the same name is left alone and reported; existing folders are merged.
pub(crate) fn mtp_upload(phone: &MtpPhone, local: &Path, dir: &str) -> Result<(), String> {
    with_device(phone, |d| {
        let (Some(storage), names) = split_path(dir) else {
            return Err(Failure::Other(tr("Open one of the phone’s storages first").into()));
        };
        let st = storage_named(d, storage)?;
        let parent = resolve(&st, &names)?.map(|o| o.handle);
        upload_tree(&st, parent, local)
    })
}

fn upload_tree(st: &Storage, parent: Option<ObjectHandle>, local: &Path) -> Result<(), Failure> {
    let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let existing = child(st, parent, &name)?;
    if local.is_dir() {
        let folder = match existing {
            Some(o) if o.is_folder() => o.handle,
            Some(_) => return Err(Failure::Other(trf!("“{name}” is already on the phone as a file", name = name))),
            None => block_on(st.create_folder(parent, &name))?,
        };
        let mut kids: Vec<PathBuf> = fs::read_dir(local)?.flatten().map(|e| e.path()).collect();
        kids.sort();
        for k in kids {
            upload_tree(st, Some(folder), &k)?;
        }
        return Ok(());
    }
    if existing.is_some() {
        return Err(Failure::Other(trf!("“{name}” is already on the phone", name = name)));
    }
    let size = fs::metadata(local)?.len();
    let file = fs::File::open(local)?;
    let chunks = futures::stream::unfold(file, |mut f| async move {
        let mut buf = vec![0u8; 1 << 20];
        match f.read(&mut buf) {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(bytes::Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    block_on(st.upload(parent, NewObjectInfo::file(name, size), Box::pin(chunks)))?;
    Ok(())
}

/// Copy the phone file or folder `path` to `local` (a folder is copied whole).
pub(crate) fn mtp_download(phone: &MtpPhone, path: &str, local: &Path) -> Result<(), String> {
    with_device(phone, |d| {
        let (st, parent, name) = locate_parent(d, path)?;
        let obj = child(&st, parent, name)?.ok_or(mtp_rs::Error::NotFound)?;
        download_tree(&st, &obj, local)
    })
}

fn download_tree(st: &Storage, obj: &ObjectInfo, local: &Path) -> Result<(), Failure> {
    if obj.is_folder() {
        fs::create_dir_all(local)?;
        for c in block_on(st.list_objects(Some(obj.handle)))? {
            // The device names its files; a name that isn't a plain file name
            // ("..", "a/b") must not write outside the download folder.
            if c.filename.is_empty() || c.filename == "." || c.filename == ".." || c.filename.contains('/') {
                continue;
            }
            download_tree(st, &c, &local.join(&c.filename))?;
        }
        return Ok(());
    }
    // Under a hidden name until it is complete: a phone unplugged half way must
    // not leave a cut file that looks like a good one.
    let temp = local.with_file_name(part_name("part"));
    let got = download_file(st, obj, &temp).and_then(|()| Ok(fs::rename(&temp, local)?));
    if got.is_err() {
        let _ = fs::remove_file(&temp);
    }
    got
}

fn download_file(st: &Storage, obj: &ObjectInfo, to: &Path) -> Result<(), Failure> {
    let mut out = fs::File::create_new(to)?;
    set_quarantine(&out); // while it is still empty
    let mut stream = block_on(st.download(obj.handle, ByteRange::Full))?;
    while let Some(chunk) = block_on(stream.next_chunk()) {
        out.write_all(&chunk?)?;
    }
    Ok(())
}

/// Tests: put an in-process virtual phone backed by `dir` in place of `phone`.
#[cfg(test)]
pub(crate) fn mtp_attach_virtual(phone: &MtpPhone, dir: &Path) {
    use mtp_rs::virtual_device::{VirtualDeviceConfig, VirtualStorageConfig};
    let config = VirtualDeviceConfig {
        serial: phone.serial.clone().unwrap_or_default(),
        storages: vec![VirtualStorageConfig {
            description: "Internal shared storage".into(),
            capacity: 1 << 30,
            backing_dir: dir.to_path_buf(),
            read_only: false,
        }],
        event_poll_interval: Duration::ZERO,
        watch_backing_dirs: false,
        ..Default::default()
    };
    let d = block_on(MtpDevice::builder().open_virtual(config)).expect("virtual phone");
    OPEN.lock().unwrap().push((phone.clone(), Arc::new(d)));
}
