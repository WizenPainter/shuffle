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
    /// The copy to hand to a background operation. (SFTP calls read the
    /// connection prefs through `ssh_use_system()`.)
    pub(crate) fn for_connect(&self) -> Remote {
        match self {
            Remote::Sftp(server) => Remote::Sftp(server.clone()),
            Remote::Mtp(phone) => Remote::Mtp(phone.clone()),
        }
    }

    /// Identifies the server or phone: two tabs on the same one match.
    pub(crate) fn display(&self) -> String {
        match self {
            Remote::Sftp(server) => server.display(),
            Remote::Mtp(phone) => format!("mtp:{}:{}", phone.serial.as_deref().unwrap_or_default(), phone.location),
        }
    }

    /// The SFTP server, for what only servers can do (terminal, transfers
    /// with progress, edit in place).
    pub(crate) fn sftp(&self) -> Option<&SftpServer> {
        match self {
            Remote::Sftp(server) => Some(server),
            Remote::Mtp(_) => None,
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
            Remote::Sftp(server) => sftp_home(server, ssh_use_system()),
            // The root lists the phone's storages; there is no home folder.
            Remote::Mtp(_) => Ok("/".into()),
        }
    }

    pub(crate) fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        match self {
            Remote::Sftp(server) => sftp_list(server, path, ssh_use_system()),
            Remote::Mtp(phone) => mtp_list(phone, path),
        }
    }

    pub(crate) fn make_folder(&self, path: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_mkdir(server, path, ssh_use_system()),
            Remote::Mtp(phone) => mtp_mkdir(phone, path),
        }
    }

    /// Create an empty file.
    pub(crate) fn make_file(&self, path: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_touch(server, path, ssh_use_system()),
            Remote::Mtp(phone) => mtp_touch(phone, path),
        }
    }

    pub(crate) fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_rename(server, from, to, ssh_use_system()),
            Remote::Mtp(phone) => mtp_rename(phone, from, to),
        }
    }

    /// Delete a file or a whole folder for good (remotes have no Trash).
    pub(crate) fn delete(&self, path: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_delete(server, path, ssh_use_system()),
            Remote::Mtp(phone) => mtp_delete(phone, path),
        }
    }

    /// Copy a local file or folder into the remote folder `dir`.
    pub(crate) fn upload(&self, local: &Path, dir: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => {
                let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let dest = format!("{}/{name}", dir.trim_end_matches('/'));
                sftp_upload(server, local, &dest, ssh_use_system())
            }
            Remote::Mtp(phone) => mtp_upload(phone, local, dir),
        }
    }

    /// Copy the remote file `path` to the local file `local`.
    pub(crate) fn download(&self, path: &str, local: &Path) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_get(server, path, local, ssh_use_system()),
            Remote::Mtp(phone) => mtp_download(phone, path, local),
        }
    }
}
