//! Reading and setting macOS Finder tags (color labels).

use crate::*;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSArray, NSData, NSPropertyListFormat, NSPropertyListMutabilityOptions,
    NSPropertyListSerialization, NSString,
};

/// Finder tag color index → display color (1..=7, Finder's label order).
pub(crate) const TAG_COLORS: [(u8, u32); 7] = [
    (1, 0x8e8e93), // Gray
    (2, 0x34c759), // Green
    (3, 0xbf5af0), // Purple
    (4, 0x0a84ff), // Blue
    (5, 0xffd60a), // Yellow
    (6, 0xff5f57), // Red
    (7, 0xff9f0a), // Orange
];

/// The display color for a Finder tag color index, if it is a colored tag.
pub(crate) fn tag_color(index: u8) -> Option<u32> {
    TAG_COLORS.iter().find(|&&(i, _)| i == index).map(|&(_, color)| color)
}

/// Finder's own tag name for a color index 1..=7, in the user's language
/// ("Roja", not "Red", on a Mac in Spanish: another name is another tag).
fn tag_name(index: u8) -> Option<String> {
    tag_color(index)?;
    let labels = objc2_app_kit::NSWorkspace::sharedWorkspace().fileLabels();
    let index = index as usize;
    (index < labels.count()).then(|| labels.objectAtIndex(index).to_string())
}

/// Add or remove the Finder color tag `label` (color index 1..=7) on `path`,
/// keeping the file's other tags (including uncolored ones) intact.
pub(crate) fn set_tag_color(path: &Path, label: u8, on: bool) {
    let Some(name) = tag_name(label) else { return };
    let mut entries = read_tag_entries(path);
    let has = entries.iter().any(|e| entry_color(e) == Some(label));
    if on == has {
        return;
    }
    if on {
        entries.push(format!("{name}\n{label}"));
    } else {
        entries.retain(|e| entry_color(e) != Some(label));
    }
    write_tag_entries(path, &entries);
}

/// Remove every colored Finder tag from `path`, keeping uncolored tags intact.
pub(crate) fn clear_tag_colors(path: &Path) {
    let mut entries = read_tag_entries(path);
    if !entries.iter().any(|e| entry_color(e).is_some()) {
        return;
    }
    entries.retain(|e| entry_color(e).is_none());
    write_tag_entries(path, &entries);
}

/// The xattr Finder stores its tags in: a plist array of "Name\nColor" strings.
const USER_TAGS_XATTR: &std::ffi::CStr = c"com.apple.metadata:_kMDItemUserTags";
/// The legacy Finder info xattr, which can hold a color label on older files.
const FINDER_INFO_XATTR: &std::ffi::CStr = c"com.apple.FinderInfo";

/// The colored Finder tags of `path`, as color indices 1..=7 in tag order.
/// Uncolored tags and files without tags yield an empty list.
pub(crate) fn read_tag_colors(path: &Path) -> Vec<u8> {
    if let Some(data) = xattr_bytes(path, USER_TAGS_XATTR) {
        let colors = parse_tag_colors(&data);
        if !colors.is_empty() {
            return colors;
        }
    }
    // Files labeled by older tools (including older Shuffle versions) may only
    // carry the legacy FinderInfo label.
    match xattr_bytes(path, FINDER_INFO_XATTR) {
        Some(info) => finder_info_label(&info).into_iter().collect(),
        None => Vec::new(),
    }
}

/// The legacy Finder color label (1..=7, tag color order) stored in the
/// FinderInfo flags, if set.
pub(crate) fn finder_info_label(info: &[u8]) -> Option<u8> {
    let flags = u16::from_be_bytes([*info.get(8)?, *info.get(9)?]);
    let color = (flags >> 1) & 7;
    (color != 0).then_some(color as u8)
}

/// The color index of one raw user-tags entry ("Name\nColor"), if colored.
fn entry_color(entry: &str) -> Option<u8> {
    let (_, color) = entry.rsplit_once('\n')?;
    let color = color.trim().parse::<u8>().ok()?;
    tag_color(color).map(|_| color)
}

/// All raw tag entries of `path` for editing, including uncolored tags and a
/// legacy FinderInfo label (converted to its modern entry).
fn read_tag_entries(path: &Path) -> Vec<String> {
    let mut entries = xattr_bytes(path, USER_TAGS_XATTR)
        .map(|data| parse_tag_entries(&data))
        .unwrap_or_default();
    if !entries.iter().any(|e| entry_color(e).is_some()) {
        if let Some(label) = xattr_bytes(path, FINDER_INFO_XATTR).and_then(|info| finder_info_label(&info)) {
            if let Some(name) = tag_name(label) {
                entries.push(format!("{name}\n{label}"));
            }
        }
    }
    entries
}

/// Write the raw tag entries back to the user-tags xattr (or remove it when
/// empty) and keep the legacy FinderInfo color in sync with the last colored
/// tag.
fn write_tag_entries(path: &Path, entries: &[String]) {
    let data = objc2::rc::autoreleasepool(|_| {
        if entries.is_empty() {
            return None;
        }
        let names: Vec<Retained<NSString>> = entries.iter().map(|s| NSString::from_str(s)).collect();
        let tags = NSArray::from_retained_slice(&names);
        let value: Retained<AnyObject> = tags.into();
        let data = unsafe {
            NSPropertyListSerialization::dataWithPropertyList_format_options_error(
                &value,
                NSPropertyListFormat::BinaryFormat_v1_0,
                0,
            )
        }
        .ok()?;
        Some(data.to_vec())
    });
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return };
    match (entries.is_empty(), data) {
        (true, _) => {
            unsafe {
                libc::removexattr(c_path.as_ptr(), USER_TAGS_XATTR.as_ptr(), 0);
            }
        }
        (false, Some(bytes)) => {
            unsafe {
                libc::setxattr(
                    c_path.as_ptr(),
                    USER_TAGS_XATTR.as_ptr(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    0,
                    0,
                );
            }
        }
        (false, None) => return,
    }
    let primary = entries.iter().filter_map(|e| entry_color(e)).last().unwrap_or(0);
    update_finder_info_color(path, &c_path, primary);
}

/// Set (or clear) the legacy color bits in `com.apple.FinderInfo`, preserving
/// the file's other Finder flags.
fn update_finder_info_color(path: &Path, c_path: &std::ffi::CStr, color: u8) {
    let mut info = xattr_bytes(path, FINDER_INFO_XATTR).unwrap_or_else(|| vec![0; 32]);
    if info.len() < 10 {
        info = vec![0; 32];
    }
    let flags = u16::from_be_bytes([info[8], info[9]]);
    let flags = (flags & !0x000E) | (((color as u16) & 7) << 1);
    info[8..10].copy_from_slice(&flags.to_be_bytes());
    if color == 0 && info.iter().all(|&b| b == 0) {
        unsafe {
            libc::removexattr(c_path.as_ptr(), FINDER_INFO_XATTR.as_ptr(), 0);
        }
    } else {
        unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                FINDER_INFO_XATTR.as_ptr(),
                info.as_ptr().cast(),
                info.len(),
                0,
                0,
            );
        }
    }
}

/// Read the raw bytes of xattr `name`, or None when the file has none.
pub(crate) fn xattr_bytes(path: &Path, name: &std::ffi::CStr) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let size = unsafe {
        libc::getxattr(c_path.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0, 0, 0)
    };
    if size <= 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let n = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            0,
            0,
        )
    };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(buf)
}

/// Extract the raw tag strings from the `_kMDItemUserTags` plist data.
pub(crate) fn parse_tag_entries(data: &[u8]) -> Vec<String> {
    objc2::rc::autoreleasepool(|_| {
        let data = NSData::with_bytes(data);
        let Ok(plist) = (unsafe {
            NSPropertyListSerialization::propertyListWithData_options_format_error(
                &data,
                NSPropertyListMutabilityOptions::Immutable,
                std::ptr::null_mut(),
            )
        }) else {
            return Vec::new();
        };
        let Ok(items) = plist.downcast::<NSArray>() else { return Vec::new() };
        let mut tags = Vec::with_capacity(items.count());
        for i in 0..items.count() {
            let item = items.objectAtIndex(i);
            if let Ok(tag) = item.downcast::<NSString>() {
                tags.push(tag.to_string());
            }
        }
        tags
    })
}

/// Extract the color indices from the `_kMDItemUserTags` plist data, keeping
/// tag order and dropping uncolored or duplicate entries.
pub(crate) fn parse_tag_colors(data: &[u8]) -> Vec<u8> {
    let mut colors: Vec<u8> = Vec::new();
    for tag in parse_tag_entries(data) {
        if let Some(color) = entry_color(&tag) {
            if !colors.contains(&color) {
                colors.push(color);
            }
        }
    }
    colors
}
