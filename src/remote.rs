//! Where a remote tab's files live, and the file operations the app runs on
//! them. Every operation blocks (network or USB I/O), so callers run it on a
//! background thread.

use crate::*;

/// The far side of a remote tab. `current_dir` of such a tab is a path on it.
#[derive(Clone, PartialEq)]
pub(crate) enum Remote {
    /// A server browsed over SFTP.
    Sftp(SftpServer),
    /// An Android phone (or other MTP device) on USB.
    Mtp(MtpPhone),
}

impl Remote {
    /// The copy to hand to a background operation (applies connection prefs).
    pub(crate) fn for_connect(&self) -> Remote {
        match self {
            Remote::Sftp(server) => Remote::Sftp(server.for_connect()),
            Remote::Mtp(phone) => Remote::Mtp(phone.clone()),
        }
    }

    /// The name shown for the remote's root (breadcrumb, tab label).
    pub(crate) fn name(&self) -> String {
        match self {
            Remote::Sftp(server) => server.name.clone(),
            Remote::Mtp(phone) => phone.name.clone(),
        }
    }

    /// The folder a new tab on this remote starts in.
    pub(crate) fn home(&self) -> Result<String, String> {
        match self {
            Remote::Sftp(server) => sftp_home(server),
            // The root lists the phone's storages; there is no home folder.
            Remote::Mtp(_) => Ok("/".into()),
        }
    }

    pub(crate) fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        match self {
            Remote::Sftp(server) => sftp_list(server, path),
            Remote::Mtp(phone) => mtp_list(phone, path),
        }
    }

    pub(crate) fn make_folder(&self, path: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_mkdir(server, path),
            Remote::Mtp(phone) => mtp_mkdir(phone, path),
        }
    }

    /// Create an empty file.
    pub(crate) fn make_file(&self, path: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_touch(server, path),
            Remote::Mtp(phone) => mtp_touch(phone, path),
        }
    }

    pub(crate) fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_rename(server, from, to),
            Remote::Mtp(phone) => mtp_rename(phone, from, to),
        }
    }

    /// Delete a file or a whole folder for good (remotes have no Trash).
    pub(crate) fn delete(&self, path: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_delete(server, path),
            Remote::Mtp(phone) => mtp_delete(phone, path),
        }
    }

    /// Copy a local file or folder into the remote folder `dir`.
    pub(crate) fn upload(&self, local: &Path, dir: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_upload(server, local, dir),
            Remote::Mtp(phone) => mtp_upload(phone, local, dir),
        }
    }

    /// Copy the remote file `path` to the local file `local`.
    pub(crate) fn download(&self, path: &str, local: &Path) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_download(server, path, local),
            Remote::Mtp(phone) => mtp_download(phone, path, local),
        }
    }
}
