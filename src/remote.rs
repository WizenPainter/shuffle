//! Where a remote tab's files live, and the file operations the app runs on
//! them. Every operation blocks (network I/O), so callers run it on a
//! background thread.

use crate::*;

/// The far side of a remote tab. `current_dir` of such a tab is a path on it.
#[derive(Clone, PartialEq)]
pub(crate) enum Remote {
    /// A server browsed over SFTP.
    Sftp(SftpServer),
}

impl Remote {
    /// The copy to hand to a background operation (applies connection prefs).
    pub(crate) fn for_connect(&self) -> Remote {
        match self {
            Remote::Sftp(server) => Remote::Sftp(server.for_connect()),
        }
    }

    /// The name shown for the remote's root (breadcrumb, tab label).
    pub(crate) fn name(&self) -> String {
        match self {
            Remote::Sftp(server) => server.name.clone(),
        }
    }

    /// The folder a new tab on this remote starts in.
    pub(crate) fn home(&self) -> Result<String, String> {
        match self {
            Remote::Sftp(server) => sftp_home(server),
        }
    }

    pub(crate) fn list(&self, path: &str) -> Result<Vec<Entry>, String> {
        match self {
            Remote::Sftp(server) => sftp_list(server, path),
        }
    }

    pub(crate) fn make_folder(&self, path: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_mkdir(server, path),
        }
    }

    /// Create an empty file.
    pub(crate) fn make_file(&self, path: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_touch(server, path),
        }
    }

    pub(crate) fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_rename(server, from, to),
        }
    }

    /// Delete a file or a whole folder for good (remotes have no Trash).
    pub(crate) fn delete(&self, path: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_delete(server, path),
        }
    }

    /// Copy a local file or folder into the remote folder `dir`.
    pub(crate) fn upload(&self, local: &Path, dir: &str) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_upload(server, local, dir),
        }
    }

    /// Copy the remote file `path` to the local file `local`.
    pub(crate) fn download(&self, path: &str, local: &Path) -> Result<(), String> {
        match self {
            Remote::Sftp(server) => sftp_download(server, path, local),
        }
    }
}
