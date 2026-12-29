//! Saved SFTP servers and browsing them through the system ssh/sftp tools.

use crate::*;

// ----- SFTP servers (browse remote hosts over SSH) ---------------------------

/// A saved SFTP server. Auth is delegated to the system `ssh`/`sftp`, so a
/// server is mostly a host reference; `key` is only used in "configure in-app"
/// mode (otherwise the user's `~/.ssh` config/keys/agent handle auth).
#[derive(Clone, Default, PartialEq)]
pub(crate) struct SftpServer {
    /// Display label in the sidebar.
    pub(crate) name: String,
    /// Hostname or a `~/.ssh/config` alias.
    pub(crate) host: String,
    /// Login user (empty = from ssh config / current user).
    pub(crate) user: String,
    /// Port (0 = default / from ssh config).
    pub(crate) port: u16,
    /// Explicit private-key path (in-app auth mode only; empty otherwise).
    pub(crate) key: String,
    /// True when this server authenticates with a password (stored in the macOS
    /// Keychain, fetched at connect time via an askpass helper). False = use the
    /// user's ~/.ssh keys/agent (or the explicit `key`).
    pub(crate) use_password: bool,
    /// Reconnect and reopen this server automatically on launch.
    pub(crate) auto_reopen: bool,
}

impl SftpServer {
    /// The `[user@]host` target passed to ssh/sftp.
    pub(crate) fn target(&self) -> String {
        if self.user.trim().is_empty() {
            self.host.trim().to_string()
        } else {
            format!("{}@{}", self.user.trim(), self.host.trim())
        }
    }

    /// A short display of the connection ("user@host:port").
    pub(crate) fn display(&self) -> String {
        let mut s = self.target();
        if self.port != 0 {
            s.push_str(&format!(":{}", self.port));
        }
        s
    }
}

/// Which tab of the Connect-to-Server dialog is showing.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ServerMode {
    /// A single address (smb://, afp://, ftp://, or sftp://[user@]host).
    Quick,
    /// SFTP with an explicit username + password (stored in the Keychain).
    Credentials,
}

/// A focused field in the Credentials tab.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum CredField {
    Name,
    Host,
    User,
    Port,
    Password,
}

/// State of the Connect-to-Server dialog.
#[derive(Clone)]
pub(crate) struct ServerForm {
    pub(crate) mode: ServerMode,
    /// Quick tab: the address being typed.
    pub(crate) addr: String,
    /// Credentials tab fields.
    pub(crate) name: String,
    pub(crate) host: String,
    pub(crate) user: String,
    pub(crate) port: String,
    pub(crate) password: String,
    pub(crate) field: CredField,
    /// "Reconnect on launch" toggle for the server being added.
    pub(crate) auto_reopen: bool,
    /// When editing an existing server, its original `display()` (so submit
    /// replaces it instead of adding a duplicate). `None` = adding a new one.
    pub(crate) editing: Option<String>,
}

impl Default for ServerForm {
    fn default() -> Self {
        ServerForm {
            mode: ServerMode::Quick,
            addr: String::new(),
            name: String::new(),
            host: String::new(),
            user: String::new(),
            port: String::new(),
            password: String::new(),
            field: CredField::Host,
            auto_reopen: false,
            editing: None,
        }
    }
}

impl ServerForm {
    /// Pre-fill the dialog from an existing server, for editing. Password
    /// servers open the Credentials tab; key/agent servers open Quick.
    pub(crate) fn editing_server(s: &SftpServer) -> Self {
        if s.use_password {
            ServerForm {
                mode: ServerMode::Credentials,
                name: s.name.clone(),
                host: s.host.clone(),
                user: s.user.clone(),
                port: if s.port == 0 { String::new() } else { s.port.to_string() },
                auto_reopen: s.auto_reopen,
                editing: Some(s.display()),
                field: CredField::Host,
                ..ServerForm::default()
            }
        } else {
            ServerForm {
                mode: ServerMode::Quick,
                addr: format!("sftp://{}", s.display()),
                auto_reopen: s.auto_reopen,
                editing: Some(s.display()),
                ..ServerForm::default()
            }
        }
    }
}

impl ServerForm {
    /// The credentials field currently focused, as a mutable string.
    pub(crate) fn field_mut(&mut self) -> &mut String {
        match self.field {
            CredField::Name => &mut self.name,
            CredField::Host => &mut self.host,
            CredField::User => &mut self.user,
            CredField::Port => &mut self.port,
            CredField::Password => &mut self.password,
        }
    }

    /// The string being edited: the Quick address, or the focused credentials
    /// field.
    pub(crate) fn active_field(&mut self) -> &mut String {
        match self.mode {
            ServerMode::Quick => &mut self.addr,
            ServerMode::Credentials => self.field_mut(),
        }
    }

    /// Advance focus to the next credentials field (Tab).
    pub(crate) fn next_field(&mut self) {
        self.field = match self.field {
            CredField::Name => CredField::Host,
            CredField::Host => CredField::User,
            CredField::User => CredField::Port,
            CredField::Port => CredField::Password,
            CredField::Password => CredField::Name,
        };
    }
}

/// What a transfer job has written for one item. Files travel under a
/// temporary name in the same folder and take their real one when complete,
/// so an interrupted transfer never leaves a cut file in place of a good one.
#[derive(Clone, Default, Debug)]
pub(crate) struct Part {
    /// The temporary file: its path on the server for uploads, its name next
    /// to the final file for downloads. The final path itself for a file in a
    /// folder this job created.
    pub(crate) temp: String,
    /// The path being replaced or created (symlinks followed).
    pub(crate) target: String,
    /// The source's size and date when this was started: if they change, what
    /// is written so far belongs to another version.
    pub(crate) stamp: (u64, Option<SystemTime>),
    /// The rename to the final name was sent (its answer may have been lost).
    pub(crate) swapping: bool,
    /// Where the previous version waits, on servers that can't replace a file
    /// in one step.
    pub(crate) aside: Option<String>,
    /// Finished, under its final name.
    pub(crate) done: bool,
}

/// An unguessable hidden name for a file in transit.
pub(crate) fn part_name(ext: &str) -> String {
    use std::hash::{BuildHasher, Hasher};
    let n = std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!(".shuffle-{n:016x}.{ext}")
}

/// `name` in the same remote folder as `path`.
pub(crate) fn remote_sibling(path: &str, name: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/{name}"),
        None => name.to_string(),
    }
}

pub(crate) const NAME_TAKEN: &str = tn!("An item with that name already exists.");

/// A download is complete: give it its final name. A name taken meanwhile is
/// only replaced with `replace`; otherwise the download is kept for a retry.
pub(crate) fn finish_download(prog: &JobProgress, local: &Path, replace: bool) -> Result<(), String> {
    let key = local.to_string_lossy();
    let part = prog.part(&key).ok_or(tr("The downloaded file is gone."))?;
    let temp = local.with_file_name(&part.temp);
    // Before it has its name, so it can't be opened unmarked.
    set_quarantine(&fs::File::open(&temp).map_err(|e| e.to_string())?);
    let r = if replace { fs::rename(&temp, local) } else { rename_no_clobber(&temp, local) };
    r.map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => tr(NAME_TAKEN).to_string(),
        _ => e.to_string(),
    })?;
    prog.set_part(&key, None);
    Ok(())
}

/// Remove what an abandoned download had written.
pub(crate) fn discard_download(prog: &JobProgress, local: &Path) {
    let key = local.to_string_lossy();
    if let Some(part) = prog.part(&key) {
        let _ = fs::remove_file(local.with_file_name(&part.temp));
        prog.set_part(&key, None);
    }
}

/// Remove the temporary files an abandoned upload left on the server.
pub(crate) fn discard_upload(server: &SftpServer, prog: &Arc<JobProgress>, use_system: bool) {
    if ssh::discard_upload(server, prog, use_system).is_some() {
        return;
    }
    let keys: Vec<String> = prog.parts.lock().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    for key in keys {
        cli_discard(server, prog, &key, use_system);
    }
}

/// An in-app drag of remote rows (see `Shuffle::remote_drag`).
pub(crate) struct RemoteDrag {
    pub(crate) pane: usize,
    pub(crate) remote: Remote,
    /// (remote path, is folder)
    pub(crate) items: Vec<(PathBuf, bool)>,
    /// Pointer position (window coordinates), for the floating label.
    pub(crate) pos: (f32, f32),
}

/// The Keychain account name for a server's password.
fn keychain_account(s: &SftpServer) -> String {
    format!("sftp:{}", s.display())
}

/// Store a server's password in the login Keychain (updating any existing one).
/// The command goes to `security -i` on stdin, never in argv, so the password
/// can't be read from the process list while it's being saved.
pub(crate) fn keychain_set_password(s: &SftpServer, pw: &str) {
    use std::io::Write;
    let q = |v: &str| format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""));
    // One command per line: a line break can't be part of a password here.
    let pw: String = pw.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    let line = format!(
        "add-generic-password -U -s {} -a {} -w {}\n",
        q("shuffle-sftp"),
        q(&keychain_account(s)),
        q(&pw)
    );
    if let Ok(mut child) = Command::new("security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(line.as_bytes());
        }
        let _ = child.wait();
    }
}

/// Remove a server's stored password.
pub(crate) fn keychain_delete_password(s: &SftpServer) {
    let _ = Command::new("security")
        .args(["delete-generic-password", "-s", "shuffle-sftp", "-a"])
        .arg(keychain_account(s))
        .output();
}

/// Read a server's stored password back from the Keychain (empty = none).
pub(crate) fn keychain_get_password(s: &SftpServer) -> Option<String> {
    let out = Command::new("security")
        .args(["find-generic-password", "-w", "-s", "shuffle-sftp", "-a"])
        .arg(keychain_account(s))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let pw = String::from_utf8_lossy(&out.stdout);
    let pw = pw.trim_end_matches(['\n', '\r']);
    (!pw.is_empty()).then(|| pw.to_string())
}

/// The `expect` script that establishes a password SSH connection: it drives
/// `sftp`, types the password at the prompt (password AND keyboard-interactive
/// servers both use this prompt), and leaves a persistent ControlMaster socket
/// that later operations reuse without re-authenticating. Created once.
/// The host key must be known by now (`ssh::check_host` asked), so that the
/// password never goes to a server nobody has vouched for.
/// Args: <control-socket> <user@host> <port> [option…]. The password comes on
/// stdin: in the environment, every process started here would carry it.
fn ensure_connect_expect() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = config_dir()?.join("sftp-connect.exp");
    let body = r#"#!/usr/bin/expect -f
set timeout 25
set sock [lindex $argv 0]
set target [lindex $argv 1]
set port [lindex $argv 2]
set opts [lrange $argv 3 end]
gets stdin pw
spawn sftp {*}$opts -o ControlMaster=yes -o ControlPath=$sock -o ControlPersist=180 \
  -o ConnectTimeout=12 -o StrictHostKeyChecking=yes \
  -o PubkeyAuthentication=no -o NumberOfPasswordPrompts=1 -P $port -- $target
expect {
  -re "(?i)permission denied" { exit 11 }
  -re "(?i)host key verification failed" { exit 15 }
  -re "(?i)could not resolve|name or service not known" { exit 12 }
  -re "(?i)assword:" { send -- "$pw\r"; exp_continue }
  "sftp>" { send -- "quit\r"; exit 0 }
  timeout { exit 13 }
  eof { exit 14 }
}
"#;
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(&path, body).ok()?;
    if let Ok(md) = fs::metadata(&path) {
        let mut perm = md.permissions();
        perm.set_mode(0o755);
        let _ = fs::set_permissions(&path, perm);
    }
    Some(path)
}

/// Is the multiplexed master connection for a password server alive?
fn password_master_alive(s: &SftpServer) -> bool {
    Command::new("ssh")
        .arg("-o")
        .arg(format!("ControlPath={}", ssh_control_path(s).to_string_lossy()))
        .arg("-O")
        .arg("check")
        .arg(s.target())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Ensure a password server has a live authenticated master connection,
/// establishing it via `expect` (typing the Keychain password) if needed.
/// For key/agent servers only the host key is checked.
fn ensure_master(server: &SftpServer, use_system: bool) -> Result<(), String> {
    use std::io::Write;
    ssh::check_host(server, use_system)?;
    if !server.use_password {
        return Ok(());
    }
    if password_master_alive(server) {
        return Ok(());
    }
    let pw = keychain_get_password(server)
        .ok_or_else(|| tr("No saved password — edit the server to set it.").to_string())?;
    let script = ensure_connect_expect().ok_or_else(|| tr("helper unavailable").to_string())?;
    let port = if server.port == 0 { 22 } else { server.port };
    let mut cmd = Command::new("expect");
    cmd.arg(script).arg(ssh_control_path(server)).arg(server.target()).arg(port.to_string());
    if let Some(kh) = std::env::var_os("SHUFFLE_SSH_KNOWN_HOSTS") {
        cmd.arg("-o").arg(format!("UserKnownHostsFile={}", kh.to_string_lossy()));
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| trf!("couldn't launch expect: {error}", error = e))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(format!("{pw}\n").as_bytes());
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    match status.code() {
        Some(0) => Ok(()),
        Some(11) => Err(tr("Authentication failed — check the username and password.").into()),
        Some(12) => Err(tr("Host not found.").into()),
        Some(13) => Err(tr("Connection timed out.").into()),
        Some(15) => Err(tr("This server's identity isn't known yet. Connect to it once with ssh in Terminal to check it.").into()),
        _ => Err(tr("Couldn't connect to the server.").into()),
    }
}

/// Split the `user[:password]` of an address at the colon (a `%3A` counts as
/// one, to be safe).
fn split_user_info(info: &str) -> (&str, Option<&str>) {
    let lower = info.to_ascii_lowercase();
    match (info.find(':'), lower.find("%3a")) {
        (Some(i), e) if e.is_none_or(|e| i < e) => (&info[..i], Some(&info[i + 1..])),
        (_, Some(e)) => (&info[..e], Some(&info[e + 3..])),
        _ => (info, None),
    }
}

/// A server address as it may be saved and shown: without any password in it.
/// `None` when the password can't be told from the rest for sure (one with a
/// bare `/`, `?` or `#`), so the address shouldn't be kept at all.
pub(crate) fn without_password(url: &str) -> Option<String> {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (format!("{s}://"), r),
        None => (String::new(), url),
    };
    let (server, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let Some((info, host)) = server.rsplit_once('@') else {
        // "user:pa/ss@host" looks like a host and port with an odd path.
        let odd = path.contains('@') && server.contains(':') && !server.ends_with(']');
        return (!odd).then(|| url.to_string());
    };
    match split_user_info(info) {
        (_, None) => Some(url.to_string()),
        (_, Some(_)) if path.contains('@') => None,
        ("", _) => Some(format!("{scheme}{host}{path}")),
        (user, _) => Some(format!("{scheme}{user}@{host}{path}")),
    }
}

/// The password in `user:password@host` (the part after `sftp://`), decoded.
pub(crate) fn sftp_url_password(s: &str) -> Option<String> {
    let (info, _) = s.split('/').next()?.trim().rsplit_once('@')?;
    let raw = split_user_info(info).1?.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = raw.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).filter(|h| h.chars().all(|c| c.is_ascii_hexdigit()));
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(b) if raw[i] == b'%' => {
                out.push(b);
                i += 3;
            }
            _ => {
                out.push(raw[i]);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned()).filter(|p| !p.is_empty())
}

/// A port as typed: empty = the default one (0); `None` = not a port.
pub(crate) fn parse_port(s: &str) -> Option<u16> {
    match s.trim() {
        "" => Some(0),
        p => p.parse().ok().filter(|&p| p != 0),
    }
}

/// Put `server` into the saved list: in the place of the one being edited, or
/// of the one with the same address. Returns the server it replaced.
pub(crate) fn put_server(list: &mut Vec<SftpServer>, server: SftpServer, editing: Option<&str>) -> Option<SftpServer> {
    let address = server.display();
    let at = editing
        .and_then(|old| list.iter().position(|s| s.display() == old))
        .or_else(|| list.iter().position(|s| s.display() == address));
    let old = match at {
        Some(i) => Some(std::mem::replace(&mut list[i], server)),
        None => {
            list.push(server);
            None
        }
    };
    let keep = at.unwrap_or(list.len() - 1);
    let mut i = 0;
    list.retain(|s| {
        i += 1;
        i - 1 == keep || s.display() != address
    });
    old
}

/// Parse `[user@]host[:port]` (the part after `sftp://`) into a server. The
/// display name defaults to the host/alias. A password is dropped: it must
/// not end up in the server's name or in the saved list.
pub(crate) fn parse_sftp_url(s: &str) -> Option<SftpServer> {
    // Drop any trailing path.
    let s = s.split('/').next().unwrap_or(s).trim();
    if s.is_empty() {
        return None;
    }
    let (user, hostport) = match s.rsplit_once('@') {
        Some((u, h)) => (split_user_info(u).0.to_string(), h),
        None => (String::new(), s),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        // (Several colons and no brackets: an IPv6 address, all of it.)
        Some((h, p)) if !p.contains(']') && (!h.contains(':') || h.ends_with(']')) => (h.to_string(), parse_port(p)?),
        _ => (hostport.to_string(), 0u16),
    };
    if host.is_empty() {
        return None;
    }
    Some(SftpServer {
        name: host.clone(),
        host,
        user,
        port,
        key: String::new(),
        use_password: false,
        auto_reopen: false,
    })
}

#[derive(Clone)]
pub(crate) struct SftpServersGlobal(pub(crate) Vec<SftpServer>);
impl gpui::Global for SftpServersGlobal {}

thread_local! {
    static ACTIVE_SERVERS: RefCell<Vec<SftpServer>> = const { RefCell::new(Vec::new()) };
}

/// The saved SFTP servers (read this in render code).
pub(crate) fn sftp_servers() -> Vec<SftpServer> {
    ACTIVE_SERVERS.with(|s| s.borrow().clone())
}

pub(crate) fn set_active_sftp_servers(list: Vec<SftpServer>) {
    ACTIVE_SERVERS.with(|c| *c.borrow_mut() = list);
}

/// Persist + broadcast a new server list to every window.
pub(crate) fn apply_sftp_servers(list: Vec<SftpServer>, cx: &mut App) {
    set_active_sftp_servers(list.clone());
    save_sftp_servers(&list);
    cx.set_global(SftpServersGlobal(list));
    cx.refresh_windows();
}

/// The private directory that holds the SSH multiplexing sockets. Unix socket
/// paths are capped near 104 bytes, so macOS's long per-user temp dir
/// (/var/folders/…/T) won't do; a short `/tmp/shuffle-ssh-<uid>` directory,
/// created 0700 and checked to be ours (not a symlink another user planted),
/// keeps the sockets short and private.
fn ssh_socket_dir() -> PathBuf {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let uid = unsafe { libc::getuid() };
    let private = |dir: &Path| -> bool {
        let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
        match fs::symlink_metadata(dir) {
            Ok(md) if md.is_dir() && md.uid() == uid => {
                if md.mode() & 0o077 != 0 {
                    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
                }
                true
            }
            _ => false,
        }
    };
    let dir = PathBuf::from(format!("/tmp/shuffle-ssh-{uid}"));
    if private(&dir) {
        return dir;
    }
    // Someone else owns that name: fall back to our own config folder.
    let dir = config_dir().unwrap_or_else(std::env::temp_dir).join("ssh");
    private(&dir);
    dir
}

/// A per-server socket path for SSH connection multiplexing (ControlMaster), so
/// repeated listings/transfers reuse one authenticated connection.
pub(crate) fn ssh_control_path(s: &SftpServer) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.display().hash(&mut h);
    ssh_socket_dir().join(format!("{:016x}.sock", h.finish()))
}

/// Common `ssh`/`sftp` options for a server: multiplexing, non-interactive
/// (fail fast instead of hanging on a password prompt), trust-on-first-use host
/// keys, keepalives (so a dropped network fails in ~30 s instead of hanging),
/// and an explicit key when in "configure in-app" mode.
pub(crate) fn ssh_options(s: &SftpServer, use_system: bool) -> Vec<String> {
    let cp = ssh_control_path(s);
    let mut o = vec![
        "-o".into(),
        format!("ControlPath={}", cp.to_string_lossy()),
        "-o".into(),
        "ConnectTimeout=12".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        "ServerAliveInterval=15".into(),
        "-o".into(),
        "ServerAliveCountMax=2".into(),
    ];
    // Test hook: keep host keys of throwaway test servers out of the user's
    // ~/.ssh/known_hosts.
    if let Some(kh) = std::env::var_os("SHUFFLE_SSH_KNOWN_HOSTS") {
        o.push("-o".into());
        o.push(format!("UserKnownHostsFile={}", kh.to_string_lossy()));
    }
    if s.use_password {
        // Password auth: reuse the authenticated master that `ensure_master`
        // established via expect; never prompt (fail fast if it's gone).
        o.push("-o".into());
        o.push("ControlMaster=no".into());
        o.push("-o".into());
        o.push("BatchMode=yes".into());
    } else {
        // Key/agent auth: multiplex directly, fail fast instead of prompting.
        o.push("-o".into());
        o.push("ControlMaster=auto".into());
        o.push("-o".into());
        o.push("ControlPersist=120".into());
        o.push("-o".into());
        o.push("BatchMode=yes".into());
        if !use_system && !s.key.trim().is_empty() {
            o.push("-o".into());
            o.push("IdentitiesOnly=yes".into());
            o.push("-i".into());
            o.push(s.key.trim().to_string());
        }
    }
    o
}

/// Single-quote a path for a remote POSIX shell command.
/// An `osascript` command running the fixed script `lines` with `args` as its
/// `argv`. Data (file paths and the like) must only ever travel in `args`:
/// splicing it into the script text lets a file name such as
/// `x" & (do shell script "…") & ".jpg` run code (GHSA-6963-x8wg-55jc).
pub(crate) fn osascript_argv(lines: &[&str], args: &[&OsStr]) -> Command {
    let mut c = Command::new("osascript");
    c.args(["-e", "on run argv"]);
    for l in lines {
        c.arg("-e").arg(l);
    }
    c.args(["-e", "end run"]);
    c.args(args);
    c
}

pub(crate) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Quote a path for one `sftp` batch command. sftp splits its command lines
/// itself: inside double quotes only `\` and `"` need a backslash, and glob
/// characters (`*?[`) are taken literally. A line break can't be expressed at
/// all — and would end the command, letting the rest of the name run as the
/// next one (a `!` line runs a *local* shell command) — so such names are
/// refused.
pub(crate) fn sftp_quote(s: &str) -> Result<String, String> {
    if s.contains(['\n', '\r']) {
        let name = s.rsplit('/').next().unwrap_or(s);
        return Err(trf!("“{name}” has a line break in its name, which SFTP can't handle. Rename it first.", name = name.escape_debug()));
    }
    Ok(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// Turn ssh/sftp stderr into one helpful sentence.
pub(crate) fn friendly_ssh_error(server: &SftpServer, stderr: &str, fallback: &str) -> String {
    let low = stderr.to_ascii_lowercase();
    let host = server.host.trim();
    if low.contains("remote host identification has changed") || low.contains("host key verification failed") {
        return trf!("The server's identity doesn't match the one saved for it, so the connection was refused \
             (this can mean someone is intercepting it). If {host} was reinstalled or changed keys, \
             remove the old key with: ssh-keygen -R {host}", host = host);
    }
    if low.contains("permission denied (") || low.contains("too many authentication failures") {
        return tr("Authentication failed — check the username and your SSH key or password.").into();
    }
    if low.contains("could not resolve hostname") || low.contains("nodename nor servname") {
        return trf!("Host “{host}” not found.", host = host);
    }
    if low.contains("connection refused") {
        return tr("Connection refused — is SSH running on that port?").into();
    }
    if low.contains("timed out") {
        return tr("Connection timed out.").into();
    }
    if low.contains("broken pipe") || low.contains("connection reset") || low.contains("connection closed")
        || low.contains("timeout, server")
    {
        return tr("The connection was lost. Try again.").into();
    }
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("Warning: Permanently added"))
        .unwrap_or(fallback)
        .to_string()
}

/// Run a shell command over ssh on `server` (reusing the multiplexed
/// connection). Used for what sftp lacks (fast listings).
fn ssh_exec(server: &SftpServer, remote_cmd: &str, use_system: bool) -> Result<String, String> {
    ensure_master(server, use_system)?;
    let mut cmd = Command::new("ssh");
    for opt in ssh_options(server, use_system) {
        cmd.arg(opt);
    }
    if server.port != 0 {
        cmd.arg("-p").arg(server.port.to_string());
    }
    // `--` so a target can never be read as an option.
    cmd.arg("--").arg(server.target()).arg(remote_cmd);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| trf!("couldn't launch ssh: {error}", error = e))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(friendly_ssh_error(server, &String::from_utf8_lossy(&out.stderr), tr("command failed")))
    }
}

/// Run a batch of sftp commands against `server`, returning stdout on success.
/// Every path in `script` must come from `sftp_quote`.
/// `use_system` selects auth mode (delegate to ~/.ssh vs. explicit key).
fn sftp_batch(server: &SftpServer, script: &str, use_system: bool) -> Result<String, String> {
    use std::io::Write;
    // Password servers: make sure the authenticated master is up first.
    ensure_master(server, use_system)?;
    let mut cmd = Command::new("sftp");
    cmd.arg("-b").arg("-"); // read commands from stdin
    for opt in ssh_options(server, use_system) {
        cmd.arg(opt);
    }
    if server.port != 0 {
        cmd.arg("-P").arg(server.port.to_string());
    }
    cmd.arg("--").arg(server.target());
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| trf!("couldn't launch sftp: {error}", error = e))?;
    // On its own thread: sftp echoes every command, so a long script would
    // otherwise fill both pipes and stall.
    let writer = child.stdin.take().map(|mut stdin| {
        let script = format!("{script}\nquit\n");
        std::thread::spawn(move || {
            let _ = stdin.write_all(script.as_bytes());
        })
    });
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(friendly_ssh_error(server, &String::from_utf8_lossy(&out.stderr), tr("connection failed")))
    }
}

/// The server's default remote directory (the login home), via `sftp pwd`.
pub(crate) fn sftp_home(server: &SftpServer, use_system: bool) -> Result<String, String> {
    if let Some(r) = ssh::home(server, use_system) {
        return r;
    }
    let out = sftp_batch(server, "pwd", use_system)?;
    Ok(sftp_pwds(&out).into_iter().next().unwrap_or_else(|| "/".to_string()))
}

/// The directories printed by each `pwd` in an sftp batch, in order.
fn sftp_pwds(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.split_once("Remote working directory:"))
        .map(|(_, p)| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Per server: does it run GNU `find` (so listings can come from one exact,
/// NUL-separated `find -printf` over ssh)? Unknown until first probed.
static GNU_FIND: std::sync::LazyLock<Mutex<HashMap<String, bool>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn gnu_find_known(server: &SftpServer) -> Option<bool> {
    GNU_FIND.lock().ok()?.get(&server.display()).copied()
}

fn set_gnu_find(server: &SftpServer, yes: bool) {
    if let Ok(mut m) = GNU_FIND.lock() {
        m.insert(server.display(), yes);
    }
}

/// The `find` command that lists one remote folder exactly: type, the type a
/// symlink points at, size, mtime and name, `/`-separated (no field can
/// contain a `/`) and NUL-terminated (so any name round-trips). `-H` follows
/// the folder itself when it is a symlink.
fn find_listing_cmd(path: &str) -> String {
    format!(
        "find -H {} -mindepth 1 -maxdepth 1 -printf '%y/%Y/%s/%T@/%f\\0'",
        shell_quote(path)
    )
}

/// List a remote directory. Uses GNU `find` over ssh where the server has it
/// (exact names, modified dates, symlinked folders); otherwise sftp's `ls`.
pub(crate) fn sftp_list(server: &SftpServer, path: &str, use_system: bool) -> Result<Vec<Entry>, String> {
    if let Some(r) = ssh::list(server, path, use_system) {
        return r;
    }
    let known = gnu_find_known(server);
    if known != Some(false) {
        let probe = known.is_none();
        let cmd = if probe {
            // One round trip that both checks for GNU find and lists.
            format!("find / -maxdepth 0 -printf 'GNU\\0' && {}", find_listing_cmd(path))
        } else {
            find_listing_cmd(path)
        };
        match ssh_exec(server, &cmd, use_system) {
            Ok(out) => {
                let body = if probe {
                    match out.strip_prefix("GNU\0") {
                        Some(rest) => rest,
                        None => {
                            set_gnu_find(server, false);
                            return sftp_list_fallback(server, path, use_system);
                        }
                    }
                } else {
                    &out
                };
                set_gnu_find(server, true);
                return Ok(parse_find_listing(body));
            }
            // No GNU find, no shell (sftp-only account), or the folder can't be
            // read: sftp gives the authoritative answer and error message.
            Err(_) => {
                let r = sftp_list_fallback(server, path, use_system);
                if probe && r.is_ok() {
                    set_gnu_find(server, false);
                }
                return r;
            }
        }
    }
    sftp_list_fallback(server, path, use_system)
}

/// Parse `find_listing_cmd` output.
pub(crate) fn parse_find_listing(out: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    for rec in out.split('\0') {
        let mut f = rec.splitn(5, '/');
        let (Some(ty), Some(target_ty), Some(size), Some(mtime), Some(name)) =
            (f.next(), f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        let modified = mtime
            .parse::<f64>()
            .ok()
            .filter(|t| t.is_finite() && *t >= 0.0)
            .map(|t| std::time::UNIX_EPOCH + Duration::from_secs_f64(t));
        entries.push(Entry {
            name: name.to_string(),
            is_dir: ty == "d" || (ty == "l" && target_ty == "d"),
            size: size.parse().unwrap_or(0),
            modified,
            created: None,
            loaded: true,
            package: false,
            tag_colors: Vec::new(),
        });
    }
    sort_default(&mut entries);
    entries
}

/// One folder's raw sftp listing: entries (symlinks as files) plus the names
/// of the symlinks.
fn sftp_ls_raw(server: &SftpServer, path: &str, use_system: bool) -> Result<(Vec<Entry>, Vec<String>), String> {
    // `cd` first so `ls` prints bare names (given a path, it prints full ones).
    let out = sftp_batch(server, &format!("cd {}\nls -la", sftp_quote(path)?), use_system)?;
    Ok(parse_sftp_ls(&out, Local::now()))
}

/// The sftp-only listing: `ls -la`, then one extra batch that `cd`s into each
/// symlink to learn which ones point at folders.
fn sftp_list_fallback(server: &SftpServer, path: &str, use_system: bool) -> Result<Vec<Entry>, String> {
    let (mut entries, links) = sftp_ls_raw(server, path, use_system)?;
    if !links.is_empty() {
        let base = sftp_quote(path)?;
        let mut script = format!("cd {base}\npwd\n");
        for name in &links {
            if let Ok(q) = sftp_quote(name) {
                script.push_str(&format!("-cd {q}\npwd\ncd {base}\n"));
            }
        }
        if let Ok(out) = sftp_batch(server, &script, use_system) {
            let pwds = sftp_pwds(&out);
            if let Some((home, rest)) = pwds.split_first() {
                let dirs: HashSet<&str> = links
                    .iter()
                    .zip(rest)
                    .filter(|(_, pwd)| pwd != &home)
                    .map(|(name, _)| name.as_str())
                    .collect();
                for e in &mut entries {
                    if dirs.contains(e.name.as_str()) {
                        e.is_dir = true;
                    }
                }
            }
        }
    }
    sort_default(&mut entries);
    Ok(entries)
}

/// Create a remote directory.
pub(crate) fn sftp_mkdir(server: &SftpServer, path: &str, use_system: bool) -> Result<(), String> {
    if let Some(r) = ssh::mkdir(server, path, use_system) {
        return r;
    }
    sftp_batch(server, &format!("mkdir {}", sftp_quote(path)?), use_system).map(|_| ())
}

/// Rename/move a remote path (same server).
pub(crate) fn sftp_rename(server: &SftpServer, from: &str, to: &str, use_system: bool) -> Result<(), String> {
    if let Some(r) = ssh::rename(server, from, to, use_system) {
        return r;
    }
    let script = format!("rename -l {} {}", sftp_quote(from)?, sftp_quote(to)?);
    let taken = || cli_stat(server, to, use_system).map(|s| s.is_some());
    if taken()? {
        return Err(tr(NAME_TAKEN).into());
    }
    // `-l`: the plain rename. By default sftp asks for the POSIX one, which
    // replaces what is there (say, a file created since the check above).
    sftp_batch(server, &script, use_system)
        .map(|_| ())
        .map_err(|e| if taken() == Ok(true) { tr(NAME_TAKEN).into() } else { e })
}

/// Upload a local file/folder to the remote path `dest` (recursive for
/// folders), replacing a file that is there.
pub(crate) fn sftp_upload(server: &SftpServer, local: &Path, dest: &str, use_system: bool) -> Result<(), String> {
    let prog = Arc::new(JobProgress::default());
    sftp_upload_job(server, local, dest, true, &prog, use_system)?;
    skipped_notice(&prog).map_or(Ok(()), Err)
}

/// An upload item by item: (local path, remote path, `Some(size)` = a file).
/// A folder comes before what is in it.
pub(crate) type UploadPlan = Vec<(PathBuf, String, Option<u64>)>;

/// Plan the upload of `local` to `dest`. What can't be sent from inside a
/// folder is left out and noted in `skipped`: anything unreadable, broken
/// links, links to folders (following those could go round in circles, or
/// send the same tree many times over) and things that aren't files. Links to
/// files send the file.
pub(crate) fn plan_upload(local: &Path, dest: &str, skipped: &mut Vec<String>) -> Result<UploadPlan, String> {
    fn walk(root: &Path, dir: &Path, remote: &str, out: &mut UploadPlan, skipped: &mut Vec<String>) -> std::io::Result<()> {
        let listed = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
        out.push((dir.to_path_buf(), remote.to_string(), None));
        let mut kids: Vec<PathBuf> = listed.into_iter().map(|e| e.path()).collect();
        kids.sort();
        for k in kids {
            let to = format!("{}/{}", remote.trim_end_matches('/'), path_label(&k));
            let mut skip = |why: String| {
                skipped.push(trf!("“{name}” ({reason})", name = k.strip_prefix(root).unwrap_or(&k).display(), reason = why));
            };
            let link = fs::symlink_metadata(&k).is_ok_and(|m| m.is_symlink());
            match fs::metadata(&k) {
                Err(_) if link => skip(tr("a broken link").into()),
                Err(e) => skip(e.to_string()),
                Ok(m) if m.is_dir() && link => skip(tr("a link to a folder").into()),
                Ok(m) if m.is_dir() => {
                    if let Err(e) = walk(root, &k, &to, out, skipped) {
                        skipped.push(trf!("“{name}” ({reason})", name = k.strip_prefix(root).unwrap_or(&k).display(), reason = e));
                    }
                }
                Ok(m) if m.is_file() => match fs::File::open(&k) {
                    Ok(_) => out.push((k, to, Some(m.len()))),
                    Err(e) => skip(e.to_string()),
                },
                Ok(_) => skip(tr("not a file").into()),
            }
        }
        Ok(())
    }
    let failed = |e: std::io::Error| trf!("Couldn't read “{name}”: {error}", name = path_label(local), error = e);
    let md = fs::metadata(local).map_err(failed)?;
    let mut out = Vec::new();
    if md.is_dir() {
        walk(local, local, dest, &mut out, skipped).map_err(failed)?;
    } else {
        out.push((local.to_path_buf(), dest.to_string(), Some(md.len())));
    }
    Ok(out)
}

/// What an upload left out, in one sentence.
pub(crate) fn skipped_notice(prog: &JobProgress) -> Option<String> {
    let skipped = prog.skipped.lock().ok()?;
    let more = match skipped.len() {
        0 => return None,
        n if n > 5 => trf!(" and {count} more", count = n - 5),
        _ => String::new(),
    };
    let shown = &skipped[..skipped.len().min(5)];
    Some(trf!("{items} not uploaded: {names}{more}", items = items_label(skipped.len()), names = shown.join(", "), more = more))
}

/// `sftp_upload` as part of a job: `prog` carries what it has written across
/// retries. Without `replace`, a name that is taken is an error.
pub(crate) fn sftp_upload_job(
    server: &SftpServer,
    local: &Path,
    dest: &str,
    replace: bool,
    prog: &Arc<JobProgress>,
    use_system: bool,
) -> Result<(), String> {
    // Plan the whole tree first, so the bar knows the total.
    let mut skipped = Vec::new();
    let plan = Arc::new(plan_upload(local, dest, &mut skipped)?);
    let total: u64 = plan.iter().filter_map(|p| p.2).sum();
    prog.add_total(total);
    if let Ok(mut s) = prog.skipped.lock() {
        s.append(&mut skipped);
    }
    if let Some(r) = ssh::upload(server, &plan, replace, prog, use_system) {
        return r;
    }
    if plan[0].2.is_some() {
        cli_upload_file(server, local, dest, replace, prog, use_system)?;
    } else {
        cli_upload_folder(server, &plan, prog, use_system)?;
    }
    prog.done.fetch_add(total, Ordering::Relaxed);
    Ok(())
}

/// Upload a planned folder with the `sftp` command. Its own name must be
/// free; everything below is then this job's, so a retry writes it again.
fn cli_upload_folder(server: &SftpServer, plan: &UploadPlan, prog: &JobProgress, use_system: bool) -> Result<(), String> {
    let dest = plan[0].1.as_str();
    if !prog.part(dest).is_some_and(|p| p.done) {
        if cli_stat(server, dest, use_system)?.is_some() {
            return Err(tr(NAME_TAKEN).into());
        }
        sftp_batch(server, &format!("mkdir {}", sftp_quote(dest)?), use_system)?;
        prog.set_part(dest, Some(Part { temp: dest.into(), target: dest.into(), done: true, ..Default::default() }));
    }
    let mut script = String::new();
    for (local, remote, size) in &plan[1..] {
        match (sftp_quote(&local.to_string_lossy()), sftp_quote(remote), size) {
            (Ok(_), Ok(r), None) => script.push_str(&format!("-mkdir {r}\n")),
            (Ok(l), Ok(r), Some(_)) => script.push_str(&format!("put {l} {r}\n")),
            (Err(e), ..) | (_, Err(e), _) => {
                if let Ok(mut s) = prog.skipped.lock() {
                    s.push(e);
                }
            }
        }
    }
    sftp_batch(server, &script, use_system).map(|_| ())
}

/// One remote item as sftp's `ls -ln` shows it: a symlink as its target.
struct CliStat {
    kind: char,
    /// Permission bits, as `chmod` takes them.
    mode: u32,
    uid: String,
    gid: String,
}

/// Parse the first item line of sftp's `ls -lan` output for a file.
fn parse_cli_stat(out: &str) -> Option<CliStat> {
    let line = out.lines().find(|l| !l.starts_with("sftp>") && !l.trim().is_empty())?;
    let mut f = line.split_whitespace();
    let perms = f.next()?;
    if perms.len() < 10 || !perms.is_ascii() {
        return None;
    }
    let mut mode = 0;
    for (i, c) in perms[1..10].chars().enumerate() {
        if c != '-' && c != 'S' && c != 'T' {
            mode |= 0o400 >> i;
        }
        if matches!(c, 's' | 'S') {
            mode |= if i == 2 { 0o4000 } else { 0o2000 };
        } else if matches!(c, 't' | 'T') {
            mode |= 0o1000;
        }
    }
    let _links = f.next()?;
    Some(CliStat { kind: perms.chars().next()?, mode, uid: f.next()?.into(), gid: f.next()?.into() })
}

/// What is at `path` (following symlinks); `None` = nothing. A folder comes
/// back as `Some(None)`.
fn cli_stat(server: &SftpServer, path: &str, use_system: bool) -> Result<Option<Option<CliStat>>, String> {
    let q = sftp_quote(path)?;
    match sftp_batch(server, &format!("ls -lan {q}"), use_system) {
        // A folder lists its contents, starting with "." itself.
        Ok(out) => Ok(Some(parse_cli_stat(&out).filter(|s| s.kind != 'd'))),
        Err(e) if e.contains("not found") || e.contains("No such file") => Ok(None),
        Err(e) => Err(e),
    }
}

/// The version of the file at `path` (see `ssh::version`).
pub(crate) fn sftp_version(server: &SftpServer, path: &str, use_system: bool) -> Result<Option<String>, String> {
    if let Some(r) = ssh::version(server, path, use_system) {
        return r;
    }
    match sftp_batch(server, &format!("ls -lan {}", sftp_quote(path)?), use_system) {
        Ok(out) => Ok(parse_cli_version(&out)),
        Err(e) if e.contains("not found") || e.contains("No such file") => Ok(None),
        Err(e) => Err(e),
    }
}

/// Size and date of the first item in sftp's `ls -lan` output.
pub(crate) fn parse_cli_version(out: &str) -> Option<String> {
    let line = out.lines().find(|l| !l.starts_with("sftp>") && !l.trim().is_empty())?;
    let f: Vec<&str> = line.split_whitespace().skip(4).take(4).collect();
    (f.len() == 4).then(|| f.join(" "))
}

/// Upload one file with the `sftp` command: under a temporary name, then
/// swapped in. Written in place where swapping would change the file: a
/// symlink (its target is written), another owner, a read-only folder.
fn cli_upload_file(
    server: &SftpServer,
    local: &Path,
    dest: &str,
    replace: bool,
    prog: &JobProgress,
    use_system: bool,
) -> Result<(), String> {
    let batch = |script: String| sftp_batch(server, &script, use_system).map(|_| ());
    let (l, d) = (sftp_quote(&local.to_string_lossy())?, sftp_quote(dest)?);
    if prog.part(dest).is_some_and(|p| p.done) {
        return Ok(());
    }
    // An earlier try of this job may have stopped anywhere, even mid-swap.
    cli_discard(server, prog, dest, use_system);
    if prog.part(dest).is_some() {
        return Err(tr("The connection was lost. Try again.").into());
    }
    let in_place = || {
        prog.touched.store(true, Ordering::Relaxed);
        batch(format!("put {l} {d}"))
    };
    let finish = || {
        prog.set_part(dest, Some(Part { temp: dest.into(), target: dest.into(), done: true, ..Default::default() }));
        Ok(())
    };
    let old = match cli_stat(server, dest, use_system)? {
        Some(_) if !replace => return Err(tr(NAME_TAKEN).into()),
        Some(None) => return Err(tr("There's a folder with that name.").into()),
        Some(Some(s)) if s.kind != '-' || s.mode & 0o200 == 0 => return in_place().and_then(|_| finish()),
        old => old.flatten(),
    };
    if old.is_some() {
        // Only a listing of the folder tells a symlink from its target.
        let (dir, name) = dest.rsplit_once('/').unwrap_or((".", dest));
        let (_, links) = sftp_ls_raw(server, if dir.is_empty() { "/" } else { dir }, use_system)?;
        if links.iter().any(|l| l == name) {
            return in_place().and_then(|_| finish());
        }
    }
    let temp = remote_sibling(dest, &part_name("part"));
    let t = sftp_quote(&temp)?;
    let stamp = fs::metadata(local).map(|m| (m.len(), m.modified().ok())).unwrap_or_default();
    let mut part = Part { temp: temp.clone(), target: dest.into(), stamp, ..Default::default() };
    prog.set_part(dest, Some(part.clone()));
    // `put` gives a new file the permissions of the local one: start with an
    // empty private one, so that nobody can read along what replaces a private
    // file. (An existing file keeps its permissions.)
    let sent = match &old {
        Some(_) => private_empty_file().and_then(|empty| {
            let sent = batch(format!("put {} {t}\nput {l} {t}", sftp_quote(&empty.to_string_lossy())?));
            let _ = fs::remove_file(&empty);
            sent
        }),
        None => batch(format!("put {l} {t}")),
    };
    let Some(old) = old else {
        // `-l`: the plain rename, which refuses a name that is taken.
        return match sent.and_then(|_| batch(format!("rename -l {t} {d}"))) {
            Ok(()) => finish(),
            Err(e) => {
                cli_discard(server, prog, dest, use_system);
                Err(if matches!(cli_stat(server, dest, use_system), Ok(Some(_))) { tr(NAME_TAKEN).into() } else { e })
            }
        };
    };
    // Same owner, group and permissions as the file it replaces.
    if let Err(e) = sent {
        cli_discard(server, prog, dest, use_system);
        return if e.contains("Permission denied") { in_place().and_then(|_| finish()) } else { Err(e) };
    }
    let keep = || {
        let new = cli_stat(server, &temp, use_system)?.flatten().ok_or(tr("The uploaded file is gone."))?;
        if (&new.uid, &new.gid) != (&old.uid, &old.gid) {
            batch(format!("chown {} {t}\nchgrp {} {t}", old.uid, old.gid))?;
        }
        batch(format!("chmod {:o} {t}", old.mode))
    };
    if let Err(e) = keep() {
        cli_discard(server, prog, dest, use_system);
        // (Still on record: the server can't be reached.)
        return if prog.part(dest).is_none() { in_place().and_then(|_| finish()) } else { Err(e) };
    }
    // sftp replaces in one step where the server can; else the old file moves
    // aside first, and back if the new one can't take its place.
    part.swapping = true;
    prog.set_part(dest, Some(part.clone()));
    if batch(format!("rename {t} {d}")).is_ok() {
        return finish();
    }
    let aside = remote_sibling(dest, &part_name("old"));
    let a = sftp_quote(&aside)?;
    part.aside = Some(aside);
    prog.set_part(dest, Some(part));
    match batch(format!("rename {d} {a}\nrename {t} {d}")) {
        Ok(()) => {
            let _ = batch(format!("rm {a}"));
            finish()
        }
        Err(e) => {
            cli_discard(server, prog, dest, use_system);
            Err(e)
        }
    }
}

/// A new empty local file only its owner can read.
fn private_empty_file() -> Result<PathBuf, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = std::env::temp_dir().join(part_name("empty"));
    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Undo an unfinished upload of `key`: the previous version back under its
/// name if it had been moved aside, and the temporary file removed. The part
/// stays on record if the server can't be reached.
fn cli_discard(server: &SftpServer, prog: &JobProgress, key: &str, use_system: bool) {
    let Some(p) = prog.part(key).filter(|p| !p.done) else { return };
    let (Ok(t), Ok(d)) = (sftp_quote(&p.temp), sftp_quote(&p.target)) else { return };
    let mut script = String::new();
    if let Some(Ok(a)) = p.aside.as_deref().map(sftp_quote) {
        // `-l` never replaces: if the new version made it, this fails and the
        // old one goes.
        script.push_str(&format!("-rename -l {a} {d}\n"));
        if matches!(cli_stat(server, &p.target, use_system), Ok(Some(_))) {
            script = format!("-rm {a}\n");
        }
    }
    if sftp_batch(server, &format!("{script}-rm {t}"), use_system).is_ok() {
        prog.set_part(key, None);
    }
}

/// Download a remote file to the local path `local`.
pub(crate) fn sftp_get(server: &SftpServer, remote: &str, local: &Path, use_system: bool) -> Result<(), String> {
    let prog = Arc::new(JobProgress::default());
    sftp_get_job(server, remote, local, true, &prog, use_system).inspect_err(|_| discard_download(&prog, local))
}

/// `sftp_get` as part of a job: `prog` carries what it has written across
/// retries. Without `replace`, a name that is taken is an error.
pub(crate) fn sftp_get_job(
    server: &SftpServer,
    remote: &str,
    local: &Path,
    replace: bool,
    prog: &Arc<JobProgress>,
    use_system: bool,
) -> Result<(), String> {
    if let Some(r) = ssh::download(server, remote, local, replace, prog, use_system) {
        return r;
    }
    discard_download(prog, local); // sftp starts over
    let temp = part_name("part");
    let l = sftp_quote(&local.with_file_name(&temp).to_string_lossy())?;
    let r = sftp_quote(remote)?;
    prog.set_part(&local.to_string_lossy(), Some(Part { temp, ..Default::default() }));
    // The ssh-command path has no byte progress: report it whole.
    let got = sftp_batch(server, &format!("get {r} {l}"), use_system).and_then(|_| finish_download(prog, local, replace));
    if got.is_err() {
        discard_download(prog, local);
        return got;
    }
    let n = fs::metadata(local).map(|m| m.len()).unwrap_or(0);
    prog.add_total(n);
    prog.done.fetch_add(n, Ordering::Relaxed);
    Ok(())
}

/// Permanently delete a remote path (files or folders, recursively), all over
/// SFTP: the account's shell can see other folders under the same path. Never
/// follows a symlink into the folder it points at.
pub(crate) fn sftp_delete(server: &SftpServer, path: &str, use_system: bool) -> Result<(), String> {
    if let Some(r) = ssh::delete(server, path, use_system) {
        return r;
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || !path.starts_with('/') {
        return Err(tr("Refusing to delete that path.").into());
    }
    sftp_delete_tree(server, trimmed, use_system, 0)
}

/// sftp-only recursive delete. A plain `rm` removes files and symlinks (even
/// ones that point at folders); only when it refuses is `path` a real folder,
/// whose raw listing (symlinks as files) is emptied before `rmdir`.
pub(crate) fn sftp_delete_tree(server: &SftpServer, path: &str, use_system: bool, depth: usize) -> Result<(), String> {
    if sftp_batch(server, &format!("rm {}", sftp_quote(path)?), use_system).is_ok() {
        return Ok(());
    }
    if depth > 64 {
        return Err(tr("Folder is nested too deeply to delete over SFTP.").into());
    }
    let (entries, _) = sftp_ls_raw(server, path, use_system)?;
    let mut files = String::new();
    for e in &entries {
        let child = format!("{path}/{}", e.name);
        if e.is_dir {
            sftp_delete_tree(server, &child, use_system, depth + 1)?;
        } else {
            files.push_str(&format!("rm {}\n", sftp_quote(&child)?));
        }
    }
    if !files.is_empty() {
        sftp_batch(server, &files, use_system)?;
    }
    sftp_batch(server, &format!("rmdir {}", sftp_quote(path)?), use_system).map(|_| ())
}

/// Create an empty remote file by uploading an empty one (works without a
/// remote shell).
pub(crate) fn sftp_touch(server: &SftpServer, path: &str, use_system: bool) -> Result<(), String> {
    if let Some(r) = ssh::touch(server, path, use_system) {
        return r;
    }
    let empty = std::env::temp_dir().join(format!("shuffle-empty-{}", std::process::id()));
    fs::write(&empty, b"").map_err(|e| e.to_string())?;
    let r = sftp_upload_job(server, &empty, path, false, &Arc::new(JobProgress::default()), use_system);
    let _ = fs::remove_file(&empty);
    r
}

/// Parse sftp `ls -l` output into entries plus the names of the symlinks
/// (listed as files; `sftp_list_fallback` resolves them). sftp formats every
/// line itself as `perms links owner group size <12-char date> name`, e.g.
/// `drwxr-xr-x  2 alex  staff  4096 Jul 30 10:00 my  folder`, so the name is
/// whatever follows the date — taken verbatim, runs of spaces included.
pub(crate) fn parse_sftp_ls(out: &str, now: DateTime<Local>) -> (Vec<Entry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut links = Vec::new();
    for line in out.lines() {
        // Skip the echoed commands ("sftp> ls …") and blank lines.
        if line.trim().is_empty() || line.starts_with("sftp>") {
            continue;
        }
        let perms = line.split_whitespace().next().unwrap_or("");
        let first = perms.chars().next().unwrap_or(' ');
        if !matches!(first, 'd' | '-' | 'l' | 'c' | 'b' | 'p' | 's') || perms.len() < 10 {
            continue;
        }
        // Walk past the five fields before the date.
        let mut rest = line;
        let mut size = 0u64;
        let mut ok = true;
        for i in 0..5 {
            rest = rest.trim_start();
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if end == 0 {
                ok = false;
                break;
            }
            if i == 4 {
                size = rest[..end].parse().unwrap_or(0);
            }
            rest = &rest[end..];
        }
        let rest = rest.trim_start();
        // "Jul 30 10:00" or "Jan  1  2025", one space, then the name.
        if !ok || rest.len() < 14 || !rest.is_char_boundary(13) || rest.as_bytes()[12] != b' ' {
            continue;
        }
        let (date, name) = (&rest[..12], &rest[13..]);
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        // Some servers write symlinks as "name -> target".
        let name = match name.split_once(" -> ") {
            Some((n, _)) if first == 'l' && !n.is_empty() => n,
            _ => name,
        };
        if first == 'l' {
            links.push(name.to_string());
        }
        entries.push(Entry {
            name: name.to_string(),
            is_dir: first == 'd',
            size,
            modified: parse_ls_date(date, now),
            created: None,
            loaded: true,
            package: false,
            tag_colors: Vec::new(),
        });
    }
    sort_default(&mut entries);
    (entries, links)
}

/// Parse an `ls` date ("Jul 30 10:00" = within the last six months, or
/// "Jan  1  2025") as local time.
fn parse_ls_date(date: &str, now: DateTime<Local>) -> Option<SystemTime> {
    use chrono::{Datelike, NaiveDate, TimeZone};
    let month = match date.get(..3)? {
        "Jan" => 1, "Feb" => 2, "Mar" => 3, "Apr" => 4, "May" => 5, "Jun" => 6,
        "Jul" => 7, "Aug" => 8, "Sep" => 9, "Oct" => 10, "Nov" => 11, "Dec" => 12,
        _ => return None,
    };
    let day: u32 = date.get(4..6)?.trim().parse().ok()?;
    let tail = date.get(7..12)?.trim();
    let at = |year: i32, h: u32, m: u32| {
        let naive = NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(h, m, 0)?;
        Local.from_local_datetime(&naive).earliest()
    };
    let dt = if let Some((h, m)) = tail.split_once(':') {
        let (h, m) = (h.parse().ok()?, m.parse().ok()?);
        // No year: this year, unless that lands in the future.
        let this = at(now.year(), h, m)?;
        if this > now + chrono::Duration::days(1) { at(now.year() - 1, h, m)? } else { this }
    } else {
        at(tail.parse().ok()?, 0, 0)?
    };
    Some(dt.into())
}

/// First line of a list written by a version that keeps passwords out of it.
/// (Older versions skip it: it has no tab.)
const SERVERS_HEADER: &str = "# Shuffle servers 2\n";

/// Persist saved servers, one per line (tab-separated fields).
fn save_sftp_servers(list: &[SftpServer]) {
    if let Some(file) = config_file("sftp_servers.txt") {
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let lines: String = list
            .iter()
            .map(|s| {
                format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                    s.name.replace('\t', " "),
                    s.host.replace('\t', " "),
                    s.user.replace('\t', " "),
                    s.port,
                    s.key.replace('\t', " "),
                    s.use_password,
                    s.auto_reopen
                )
            })
            .collect();
        let _ = fs::write(&file, format!("{SERVERS_HEADER}{lines}"));
    }
}

/// Earlier versions took the password of `sftp://user:password@host` for part
/// of the user name (and, from an `@` in it on, of the host). Remove it; true
/// if there was one.
pub(crate) fn drop_saved_password(s: &mut SftpServer) -> bool {
    let (user, password) = split_user_info(&s.user);
    if password.is_none() {
        return false;
    }
    let host = s.host.rsplit('@').next().unwrap_or_default().to_string();
    if s.name == s.host {
        s.name = host.clone();
    }
    (s.user, s.host) = (user.to_string(), host);
    true
}

/// Load saved servers.
pub(crate) fn load_sftp_servers() -> Vec<SftpServer> {
    let Some(text) = config_file("sftp_servers.txt").and_then(|f| fs::read_to_string(f).ok()) else { return Vec::new() };
    let (list, old) = parse_sftp_servers(&text);
    if old {
        save_sftp_servers(&list);
    }
    list
}

/// The servers in a saved list, and whether an earlier version wrote it (then
/// passwords are taken out; in a newer one a `:` is part of the user name).
pub(crate) fn parse_sftp_servers(text: &str) -> (Vec<SftpServer>, bool) {
    let old = !text.starts_with(SERVERS_HEADER);
    let mut out = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 2 || f[0].trim().is_empty() {
            continue;
        }
        let mut s = SftpServer {
            name: f[0].to_string(),
            host: f[1].to_string(),
            user: f.get(2).unwrap_or(&"").to_string(),
            port: f.get(3).and_then(|p| p.parse().ok()).unwrap_or(0),
            key: f.get(4).unwrap_or(&"").to_string(),
            use_password: f.get(5).is_some_and(|v| v.trim() == "true"),
            auto_reopen: f.get(6).is_some_and(|v| v.trim() == "true"),
        };
        if old {
            drop_saved_password(&mut s);
        }
        out.push(s);
    }
    (out, old)
}

/// The concrete host aliases in ~/.ssh/config and the files it `Include`s,
/// in file order. Patterns (`*`, `?`, `!negated`) aren't hosts you can
/// connect to, so they're skipped. Re-read at most every few seconds.
pub(crate) fn ssh_config_hosts() -> Vec<String> {
    thread_local! {
        static CACHE: RefCell<Option<(Instant, Vec<String>)>> = const { RefCell::new(None) };
    }
    CACHE.with(|c| {
        if let Some((at, hosts)) = &*c.borrow() {
            if at.elapsed() < Duration::from_secs(5) {
                return hosts.clone();
            }
        }
        let ssh_dir = home_dir().join(".ssh");
        let mut hosts = Vec::new();
        collect_ssh_hosts(&ssh_dir.join("config"), &ssh_dir, &mut hosts, 0);
        *c.borrow_mut() = Some((Instant::now(), hosts.clone()));
        hosts
    })
}

fn collect_ssh_hosts(file: &Path, ssh_dir: &Path, out: &mut Vec<String>, depth: usize) {
    let Ok(text) = fs::read_to_string(file) else { return };
    for item in parse_ssh_config_hosts(&text) {
        let pattern = match item {
            SshConfigItem::Host(h) => {
                if !out.contains(&h) {
                    out.push(h);
                }
                continue;
            }
            SshConfigItem::Include(p) => p,
        };
        if depth >= 8 {
            continue;
        }
        // `~/x`, an absolute path, or one relative to ~/.ssh; `*`/`?` allowed
        // in the file name.
        let path = match pattern.strip_prefix("~/") {
            Some(rest) => home_dir().join(rest),
            None if pattern.starts_with('/') => PathBuf::from(&pattern),
            None => ssh_dir.join(&pattern),
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name.contains(['*', '?']) {
            let dir = path.parent().unwrap_or(ssh_dir);
            let mut files: Vec<PathBuf> = fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| wildcard_match(&name, &n.to_string_lossy())))
                .collect();
            files.sort();
            for f in files {
                collect_ssh_hosts(&f, ssh_dir, out, depth + 1);
            }
        } else {
            collect_ssh_hosts(&path, ssh_dir, out, depth + 1);
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum SshConfigItem {
    /// A concrete host alias.
    Host(String),
    /// An `Include` argument (a path or file pattern).
    Include(String),
}

/// The `Host` aliases and `Include`s of one ssh_config text, in order.
/// Patterns (`*`, `?`, `!negated`) aren't hosts you can connect to.
pub(crate) fn parse_ssh_config_hosts(text: &str) -> Vec<SshConfigItem> {
    let mut items = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // "Keyword value", "Keyword=value" or "Keyword = value".
        let (key, rest) = match line.find(|c: char| c.is_whitespace() || c == '=') {
            Some(i) => (&line[..i], line[i..].trim_start_matches(|c: char| c.is_whitespace() || c == '=')),
            None => continue,
        };
        let args = rest.split_whitespace().map(|a| a.trim_matches('"')).filter(|a| !a.is_empty());
        if key.eq_ignore_ascii_case("host") {
            items.extend(args.filter(|a| !a.contains(['*', '?', '!'])).map(|a| SshConfigItem::Host(a.into())));
        } else if key.eq_ignore_ascii_case("include") {
            items.extend(args.map(|a| SshConfigItem::Include(a.into())));
        }
    }
    items
}

/// Shell-style match of `*` (any run) and `?` (one char).
pub(crate) fn wildcard_match(pattern: &str, s: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), s.chars().collect());
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < t.len() {
        if i < p.len() && (p[i] == '?' || p[i] == t[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(si) = star {
            i = si + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}
