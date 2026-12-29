//! Native SSH/SFTP engine (russh + russh-sftp).
//!
//! One persistent, authenticated connection per server, shared by every
//! listing and transfer, reconnected automatically when it drops. The user's
//! OpenSSH setup still decides *how* to connect: `ssh -G` resolves the
//! effective config (aliases, HostName, User, Port, IdentityFile, IdentityAgent,
//! ProxyJump/ProxyCommand, known_hosts files, StrictHostKeyChecking — Include
//! and Match included), so a host that works in Terminal works here.
//!
//! Everything here is called from background threads through small blocking
//! wrappers that return `None` when the native engine isn't used for a server
//! (turned off, or it couldn't sign in where the `ssh` command might), so the
//! caller falls back to the command-line path.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use russh::client;
use russh::keys::ssh_key::{self, HashAlg, PublicKey};
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::fs::File as SftpFile;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::{lang::tr, part_name, remote_sibling, Entry, JobProgress, Part, SftpServer, UploadPlan, NAME_TAKEN};

type Fut<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// The runtime all SSH work runs on (two workers is plenty: it's I/O bound).
static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("shuffle-ssh")
        .enable_all()
        .build()
        .expect("tokio runtime")
});

/// Whether the native engine is switched on (Settings › Connections).
pub static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Servers the native engine couldn't sign in to this session: they use the
/// `ssh`/`sftp` commands instead.
static FALLBACK: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Host keys the user approved in the trust prompt: (known_hosts name, SHA256 fingerprint).
static APPROVED: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Live connections, one slot per server (the async mutex makes concurrent
/// first uses share one connect instead of racing).
type Slot = Arc<tokio::sync::Mutex<Option<Arc<Conn>>>>;
static POOL: LazyLock<Mutex<HashMap<String, Slot>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn pool_key(server: &SftpServer, use_system: bool) -> String {
    format!("{}|{}|{}|{}", server.display(), server.use_password, use_system, server.key.trim())
}

/// Use the native engine for this server?
pub fn active(server: &SftpServer, use_system: bool) -> bool {
    ENABLED.load(Ordering::Relaxed)
        && !FALLBACK.lock().map(|f| f.contains(&pool_key(server, use_system))).unwrap_or(false)
}

// ----- errors ---------------------------------------------------------------

/// Marker that starts an "unknown host" error string, so the UI can offer
/// the trust prompt: `\u{1}UNKNOWN_HOST\t<name>\t<port>\t<algorithm>\t<fingerprint>\t<display>`.
const UNKNOWN_HOST: &str = "\u{1}UNKNOWN_HOST\t";

/// A host key the user hasn't seen before, for the trust prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct UnknownHost {
    /// The name recorded in known_hosts (HostKeyAlias or HostName).
    pub name: String,
    pub port: u16,
    pub algorithm: String,
    /// "SHA256:…", as `ssh` prints it.
    pub fingerprint: String,
    /// What the user typed (alias or host), for the dialog.
    pub display: String,
}

impl UnknownHost {
    fn to_error(&self) -> String {
        format!(
            "{UNKNOWN_HOST}{}\t{}\t{}\t{}\t{}",
            self.name, self.port, self.algorithm, self.fingerprint, self.display
        )
    }
}

/// Recognize an "unknown host" error from any remote operation.
pub fn parse_unknown_host(err: &str) -> Option<UnknownHost> {
    let rest = err.strip_prefix(UNKNOWN_HOST)?;
    let f: Vec<&str> = rest.split('\t').collect();
    if f.len() < 5 {
        return None;
    }
    Some(UnknownHost {
        name: f[0].to_string(),
        port: f[1].parse().ok()?,
        algorithm: f[2].to_string(),
        fingerprint: f[3].to_string(),
        display: f[4].to_string(),
    })
}

/// The user approved this host key: the next connect records it in
/// known_hosts and proceeds.
pub fn approve_host(h: &UnknownHost) {
    if let Ok(mut a) = APPROVED.lock() {
        a.insert((known_hosts_name(&h.name, h.port), h.fingerprint.clone()));
    }
}

enum ConnErr {
    /// Show this to the user.
    Fatal(String),
    /// The native engine can't sign in here; let the `ssh` command try.
    Fallback,
}

/// A failed SFTP operation: `lost` = the connection is gone (reconnect and
/// retry), otherwise a real answer from the server.
struct OpErr {
    msg: String,
    lost: bool,
}

impl From<russh_sftp::client::error::Error> for OpErr {
    fn from(e: russh_sftp::client::error::Error) -> Self {
        use russh_sftp::client::error::Error as E;
        match e {
            E::Status(s) => OpErr {
                msg: match s.status_code {
                    StatusCode::NoSuchFile => tr("No such file or folder.").into(),
                    StatusCode::PermissionDenied => tr("Permission denied.").into(),
                    StatusCode::Failure if !s.error_message.trim().is_empty() => s.error_message.trim().to_string(),
                    StatusCode::Failure => tr("The server refused the operation.").into(),
                    StatusCode::OpUnsupported => tr("The server doesn't support that operation.").into(),
                    other => format!("{other:?}"),
                },
                lost: false,
            },
            other => OpErr { msg: trf!("The connection was lost ({other}).", other = other), lost: true },
        }
    }
}

impl From<std::io::Error> for OpErr {
    fn from(e: std::io::Error) -> Self {
        // Local file errors (and our own "cancelled") aren't connection loss.
        OpErr { msg: e.to_string(), lost: false }
    }
}

fn op_err(msg: impl Into<String>) -> OpErr {
    OpErr { msg: msg.into(), lost: false }
}

// ----- config ----------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Strict {
    Yes,
    AcceptNew,
    No,
    Ask,
}

/// The effective OpenSSH settings for one host.
#[derive(Clone, Debug)]
struct Resolved {
    hostname: String,
    user: String,
    port: u16,
    identity_files: Vec<PathBuf>,
    identities_only: bool,
    /// None = $SSH_AUTH_SOCK; Some(None) = "none" (no agent).
    identity_agent: Option<Option<PathBuf>>,
    proxy_command: Option<String>,
    proxy_jump: Option<String>,
    known_hosts: Vec<PathBuf>,
    strict: Strict,
    host_key_alias: Option<String>,
    connect_timeout: Duration,
}

fn expand_tilde(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => crate::home_dir().join(rest),
        None => PathBuf::from(p),
    }
}

/// Parse `ssh -G` output.
fn parse_ssh_g(out: &str) -> Resolved {
    let mut r = Resolved {
        hostname: String::new(),
        user: String::new(),
        port: 22,
        identity_files: Vec::new(),
        identities_only: false,
        identity_agent: None,
        proxy_command: None,
        proxy_jump: None,
        known_hosts: Vec::new(),
        strict: Strict::Ask,
        host_key_alias: None,
        connect_timeout: Duration::from_secs(12),
    };
    let mut global_known: Vec<PathBuf> = Vec::new();
    for line in out.lines() {
        let Some((key, val)) = line.split_once(' ') else { continue };
        let val = val.trim();
        match key {
            "hostname" => r.hostname = val.to_string(),
            "user" => r.user = val.to_string(),
            "port" => r.port = val.parse().unwrap_or(22),
            "identityfile" => r.identity_files.push(expand_tilde(val)),
            "identitiesonly" => r.identities_only = val == "yes",
            "identityagent" => {
                r.identity_agent = match val {
                    "none" => Some(None),
                    "SSH_AUTH_SOCK" | "$SSH_AUTH_SOCK" => None,
                    p => Some(Some(expand_tilde(p))),
                }
            }
            "proxycommand" if val != "none" => r.proxy_command = Some(val.to_string()),
            "proxyjump" if val != "none" => r.proxy_jump = Some(val.to_string()),
            "userknownhostsfile" => r.known_hosts.extend(val.split_whitespace().map(expand_tilde)),
            "globalknownhostsfile" => global_known.extend(val.split_whitespace().map(expand_tilde)),
            "stricthostkeychecking" => {
                r.strict = match val {
                    "yes" | "true" => Strict::Yes,
                    "accept-new" => Strict::AcceptNew,
                    "no" | "off" | "false" => Strict::No,
                    _ => Strict::Ask,
                }
            }
            "hostkeyalias" if val != "none" => r.host_key_alias = Some(val.to_string()),
            "connecttimeout" if val != "none" => {
                if let Ok(s) = val.parse::<u64>() {
                    r.connect_timeout = Duration::from_secs(s.clamp(3, 120));
                }
            }
            _ => {}
        }
    }
    r.known_hosts.extend(global_known);
    r
}

/// Resolve how to reach `server` with `ssh -G` (no connection is made).
fn resolve(server: &SftpServer, use_system: bool) -> Result<Resolved, String> {
    let mut cmd = Command::new("ssh");
    cmd.arg("-G");
    // Test hook: a throwaway ssh_config instead of ~/.ssh/config.
    if let Some(f) = std::env::var_os("SHUFFLE_SSH_CONFIG") {
        cmd.arg("-F").arg(f);
    }
    if server.port != 0 {
        cmd.arg("-p").arg(server.port.to_string());
    }
    if !server.user.trim().is_empty() {
        cmd.arg("-l").arg(server.user.trim());
    }
    cmd.arg("--").arg(server.host.trim());
    let out = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| trf!("couldn't run ssh: {error}", error = e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().last().unwrap_or(tr("Invalid SSH configuration.")).to_string());
    }
    let mut r = parse_ssh_g(&String::from_utf8_lossy(&out.stdout));
    if r.hostname.is_empty() {
        r.hostname = server.host.trim().to_string();
    }
    if !use_system && !server.key.trim().is_empty() {
        // "Configure in app" mode: exactly the key set for this server.
        r.identity_files = vec![expand_tilde(server.key.trim())];
        r.identities_only = true;
    }
    if let Some(kh) = std::env::var_os("SHUFFLE_SSH_KNOWN_HOSTS") {
        r.known_hosts = vec![PathBuf::from(kh)];
    }
    Ok(r)
}

// ----- host keys ---------------------------------------------------------------

/// The name known_hosts uses: `host`, or `[host]:port` off port 22.
fn known_hosts_name(host: &str, port: u16) -> String {
    if port == 22 { host.to_string() } else { format!("[{host}]:{port}") }
}

/// Key lines recorded for `name` in one known_hosts file, via `ssh-keygen -F`
/// (which understands hashed entries and patterns): (marker, algorithm, base64).
fn known_keys(name: &str, file: &Path) -> Vec<(Option<String>, String, String)> {
    if !file.exists() {
        return Vec::new();
    }
    let Ok(out) = Command::new("ssh-keygen").arg("-F").arg(name).arg("-f").arg(file).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let first = f.next()?;
            let (marker, _hosts) = if first.starts_with('@') { (Some(first.to_string()), f.next()?) } else { (None, first) };
            Some((marker, f.next()?.to_string(), f.next()?.to_string()))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
enum HostVerdict {
    Trusted,
    Changed,
    Unknown(UnknownHost),
    /// StrictHostKeyChecking=yes and the host isn't known.
    Refused,
}

fn key_base64(key: &PublicKey) -> String {
    key.to_openssh().ok().and_then(|s| s.split_whitespace().nth(1).map(String::from)).unwrap_or_default()
}

/// Decide whether to trust `key` for the resolved host, recording it in
/// known_hosts when policy (or the user) says so.
fn verify_host_key(r: &Resolved, display: &str, key: &PublicKey) -> HostVerdict {
    let host = r.host_key_alias.clone().unwrap_or_else(|| r.hostname.clone());
    let name = known_hosts_name(&host, r.port);
    let ours = key_base64(key);
    let alg = key.algorithm().to_string();
    let mut same_type_mismatch = false;
    for file in &r.known_hosts {
        for (marker, kalg, b64) in known_keys(&name, file) {
            match marker.as_deref() {
                Some("@revoked") if b64 == ours => return HostVerdict::Changed,
                Some(_) => continue, // @cert-authority: not used for plain keys
                None if b64 == ours => return HostVerdict::Trusted,
                None if kalg == alg => same_type_mismatch = true,
                None => {}
            }
        }
    }
    if same_type_mismatch {
        return HostVerdict::Changed;
    }
    let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
    let approved = APPROVED.lock().map(|a| a.contains(&(name.clone(), fingerprint.clone()))).unwrap_or(false);
    let learn = match r.strict {
        Strict::No | Strict::AcceptNew => true,
        Strict::Ask => approved,
        Strict::Yes => return HostVerdict::Refused,
    };
    if learn {
        if let Some(file) = r.known_hosts.first() {
            let _ = russh::keys::known_hosts::learn_known_hosts_path(&host, r.port, key, file);
        }
        return HostVerdict::Trusted;
    }
    HostVerdict::Unknown(UnknownHost { name: host, port: r.port, algorithm: alg, fingerprint, display: display.to_string() })
}

/// Host key algorithms already recorded for this host, so negotiation picks
/// a key we can check instead of a new type that would look unknown.
fn known_algorithms(r: &Resolved) -> Vec<String> {
    let host = r.host_key_alias.clone().unwrap_or_else(|| r.hostname.clone());
    let name = known_hosts_name(&host, r.port);
    let mut algs: Vec<String> = Vec::new();
    for file in &r.known_hosts {
        for (marker, alg, _) in known_keys(&name, file) {
            if marker.is_none() && !algs.contains(&alg) {
                algs.push(alg);
            }
        }
    }
    algs
}

struct Handler {
    resolved: Resolved,
    display: String,
    verdict: Arc<Mutex<Option<HostVerdict>>>,
}

impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let pk = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(c) => PublicKey::new(c.public_key().clone(), ""),
        };
        let v = verify_host_key(&self.resolved, &self.display, &pk);
        let ok = v == HostVerdict::Trusted;
        if let Ok(mut slot) = self.verdict.lock() {
            *slot = Some(v);
        }
        Ok(ok)
    }
}

// ----- connecting ------------------------------------------------------------

/// One authenticated connection with its SFTP session.
pub struct Conn {
    handle: client::Handle<Handler>,
    sftp: SftpSession,
    /// The ProxyCommand/ProxyJump helper process, if any (killed on drop).
    _proxy: Option<tokio::process::Child>,
}

impl Conn {
    fn alive(&self) -> bool {
        !self.handle.is_closed()
    }
}

/// Spawn the ProxyCommand (or `ssh -W` for ProxyJump) and use its stdio as
/// the connection.
fn spawn_proxy(r: &Resolved) -> Result<Option<tokio::process::Child>, String> {
    let cmd = if let Some(pc) = &r.proxy_command {
        let expanded = pc
            .replace("%%", "\u{0}")
            .replace("%h", &r.hostname)
            .replace("%p", &r.port.to_string())
            .replace("%r", &r.user)
            .replace('\u{0}', "%");
        let mut c = tokio::process::Command::new("/bin/sh");
        c.arg("-c").arg(format!("exec {expanded}"));
        c
    } else if let Some(pj) = &r.proxy_jump {
        // "a,b,c": reach c through a and b; `ssh` handles each hop's auth.
        let hops: Vec<&str> = pj.split(',').map(str::trim).filter(|h| !h.is_empty()).collect();
        let Some((last, rest)) = hops.split_last() else { return Ok(None) };
        let mut c = tokio::process::Command::new("ssh");
        c.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=12"]);
        if let Some(f) = std::env::var_os("SHUFFLE_SSH_CONFIG") {
            c.arg("-F").arg(f);
        }
        if !rest.is_empty() {
            c.arg("-J").arg(rest.join(","));
        }
        let target = if r.hostname.contains(':') { format!("[{}]:{}", r.hostname, r.port) } else { format!("{}:{}", r.hostname, r.port) };
        c.arg("-W").arg(target).arg("--").arg(last);
        c
    } else {
        return Ok(None);
    };
    let mut cmd = cmd;
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    cmd.spawn().map(Some).map_err(|e| trf!("couldn't start the proxy for this host: {error}", error = e))
}

fn friendly_net_error(e: &str) -> String {
    let low = e.to_ascii_lowercase();
    if low.contains("refused") {
        tr("Connection refused — is SSH running on that port?").into()
    } else if low.contains("timed out") || low.contains("elapsed") {
        tr("Connection timed out.").into()
    } else if low.contains("nodename") || low.contains("not known") || low.contains("failed to lookup") {
        tr("Host not found.").into()
    } else if low.contains("unreachable") {
        tr("The network or host is unreachable.").into()
    } else {
        trf!("Couldn't connect: {error}", error = e)
    }
}

/// How long the server (or the SSH agent) may take to answer one sign-in step.
/// Long, because some servers wait there for a tap on a phone.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(90);
/// The same for the steps nobody has to approve.
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);

/// Give up on `step` after `limit`: without it, a server that stops answering
/// would hold up everything else on that server for good.
async fn limited<T>(limit: Duration, step: impl std::future::Future<Output = T>) -> Result<T, ConnErr> {
    tokio::time::timeout(limit, step).await.map_err(|_| ConnErr::Fatal(tr("Connection timed out.").into()))
}

/// Hosts whose key was checked this session (`check_host`).
static CHECKED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Check the server's host key without signing in, for the `ssh`/`sftp`
/// commands: an unknown host is an error the UI turns into the trust prompt.
/// A host that can't be reached from here is left for the commands to judge.
pub fn check_host(server: &SftpServer, use_system: bool) -> Result<(), String> {
    let key = pool_key(server, use_system);
    if CHECKED.lock().is_ok_and(|c| c.contains(&key)) {
        return Ok(());
    }
    let r = resolve(server, use_system)?;
    match RT.block_on(handshake(server, &r)) {
        Err((ConnErr::Fatal(e), true)) => Err(e),
        Err(_) => Ok(()),
        Ok(_) => {
            if let Ok(mut c) = CHECKED.lock() {
                c.insert(key);
            }
            Ok(())
        }
    }
}

type Handshake = (client::Handle<Handler>, Option<tokio::process::Child>);

/// Reach the server and check its host key. The error says whether it was the
/// host key that was refused.
async fn handshake(server: &SftpServer, r: &Resolved) -> Result<Handshake, (ConnErr, bool)> {
    let mut config = client::Config {
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        inactivity_timeout: None,
        ..Default::default()
    };
    // Prefer host key types we already know for this host.
    let known = known_algorithms(r);
    if !known.is_empty() {
        let mut algs: Vec<ssh_key::Algorithm> =
            known.iter().filter_map(|a| a.parse::<ssh_key::Algorithm>().ok()).collect();
        for a in config.preferred.key.iter() {
            if !algs.contains(a) {
                algs.push(a.clone());
            }
        }
        config.preferred.key = algs.into();
    }
    let config = Arc::new(config);
    let verdict = Arc::new(Mutex::new(None));
    let handler = Handler { resolved: r.clone(), display: server.host.trim().to_string(), verdict: verdict.clone() };
    let mut proxy = spawn_proxy(r).map_err(|e| (ConnErr::Fatal(e), false))?;
    let timeout = r.connect_timeout;
    let connected = tokio::time::timeout(timeout, async {
        match proxy.as_mut() {
            Some(child) => {
                let (Some(out), Some(inp)) = (child.stdout.take(), child.stdin.take()) else {
                    return Err(russh::Error::Disconnect);
                };
                client::connect_stream(config, tokio::io::join(out, inp), handler).await
            }
            None => client::connect(config, (r.hostname.as_str(), r.port), handler).await,
        }
    })
    .await;
    let host_verdict = verdict.lock().ok().and_then(|v| v.clone());
    match connected {
        Err(_) => Err((ConnErr::Fatal(tr("Connection timed out.").into()), false)),
        Ok(Ok(h)) => Ok((h, proxy)),
        Ok(Err(e)) => {
            let refused = host_verdict.as_ref().is_some_and(|v| *v != HostVerdict::Trusted);
            let why = match host_verdict {
                Some(HostVerdict::Unknown(u)) => u.to_error(),
                Some(HostVerdict::Changed) => trf!("The server's identity doesn't match the one saved for it, so the connection was refused \
                     (this can mean someone is intercepting it). If {host} was reinstalled or changed keys, \
                     remove the old key with: ssh-keygen -R {known_name}", host = server.host.trim(), known_name = known_hosts_name(&r.host_key_alias.clone().unwrap_or_else(|| r.hostname.clone()), r.port)),
                Some(HostVerdict::Refused) => trf!("{host} isn't in your known_hosts and your SSH config requires it (StrictHostKeyChecking yes).", host = server.host.trim()),
                _ if proxy.is_some() => trf!("Couldn't connect through the proxy/jump host: {error}", error = e),
                _ => friendly_net_error(&e.to_string()),
            };
            Err((ConnErr::Fatal(why), refused))
        }
    }
}

async fn connect(server: SftpServer, use_system: bool) -> Result<Conn, ConnErr> {
    let r = resolve(&server, use_system).map_err(ConnErr::Fatal)?;
    let (mut handle, proxy) = handshake(&server, &r).await.map_err(|(e, _)| e)?;
    authenticate(&mut handle, &r, &server).await?;
    let channel = limited(SETUP_TIMEOUT, handle.channel_open_session())
        .await?
        .map_err(|e| ConnErr::Fatal(trf!("Couldn't open a session: {error}", error = e)))?;
    limited(SETUP_TIMEOUT, channel.request_subsystem(true, "sftp"))
        .await?
        .map_err(|e| ConnErr::Fatal(trf!("The server has no SFTP service: {error}", error = e)))?;
    let cfg = russh_sftp::client::Config {
        max_concurrent_reads: 64,
        max_concurrent_writes: 64,
        request_timeout_secs: 30,
        ..Default::default()
    };
    let sftp = limited(SETUP_TIMEOUT, SftpSession::new_with_config(channel.into_stream(), cfg))
        .await?
        .map_err(|e| ConnErr::Fatal(trf!("Couldn't start SFTP: {error}", error = e)))?;
    Ok(Conn { handle, sftp, _proxy: proxy })
}

async fn authenticate(h: &mut client::Handle<Handler>, r: &Resolved, server: &SftpServer) -> Result<(), ConnErr> {
    let user = r.user.clone();
    let fail = |_| ConnErr::Fatal(tr("The connection closed during sign-in.").into());
    if server.use_password {
        let pw = crate::keychain_get_password(server)
            .ok_or_else(|| ConnErr::Fatal(tr("No saved password — edit the server to set it.").into()))?;
        let denied = || ConnErr::Fatal(tr("Authentication failed — check the username and password.").into());
        let kbd = match limited(SIGN_IN_TIMEOUT, h.authenticate_password(user.as_str(), pw.as_str())).await?.map_err(fail)? {
            russh::client::AuthResult::Success => return Ok(()),
            russh::client::AuthResult::Failure { remaining_methods, .. } => {
                remaining_methods.contains(&russh::MethodKind::KeyboardInteractive)
            }
        };
        // Many servers only offer keyboard-interactive: answer each hidden
        // prompt with the password.
        if !kbd {
            return Err(denied());
        }
        use russh::client::KeyboardInteractiveAuthResponse as K;
        let mut resp = limited(SIGN_IN_TIMEOUT, h.authenticate_keyboard_interactive_start(user.as_str(), None)).await?.map_err(fail)?;
        for _ in 0..4 {
            match resp {
                K::Success => return Ok(()),
                K::Failure { .. } => break,
                K::InfoRequest { prompts, .. } => {
                    let answers = prompts.iter().map(|p| if p.echo { String::new() } else { pw.clone() }).collect();
                    resp = limited(SIGN_IN_TIMEOUT, h.authenticate_keyboard_interactive_respond(answers)).await?.map_err(fail)?;
                }
            }
        }
        return Err(denied());
    }
    let rsa_hash = limited(SETUP_TIMEOUT, h.best_supported_rsa_hash()).await?.ok().flatten().flatten();
    // 1. Keys in the agent (unless this server is pinned to one key file).
    if !(r.identities_only && !r.identity_files.is_empty()) {
        let agent = match &r.identity_agent {
            Some(None) => None,
            Some(Some(path)) => russh::keys::agent::client::AgentClient::connect_uds(path).await.ok().map(|a| a.dynamic()),
            None => russh::keys::agent::client::AgentClient::connect_env().await.ok().map(|a| a.dynamic()),
        };
        if let Some(mut agent) = agent {
            // (An agent that doesn't answer is skipped; the key files may do.)
            if let Ok(Ok(ids)) = tokio::time::timeout(SETUP_TIMEOUT, agent.request_identities()).await {
                for id in ids.iter().take(8) {
                    let pk = id.public_key().into_owned();
                    let hash = if pk.algorithm().is_rsa() { rsa_hash } else { None };
                    if let Ok(res) = limited(SIGN_IN_TIMEOUT, h.authenticate_publickey_with(user.as_str(), pk, hash, &mut agent)).await? {
                        if res.success() {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
    // 2. Unencrypted key files (encrypted ones need the agent: `ssh-add`).
    for file in &r.identity_files {
        let Ok(key) = russh::keys::load_secret_key(file, None) else { continue };
        let auth = PrivateKeyWithHashAlg::new(Arc::new(key), rsa_hash);
        if limited(SIGN_IN_TIMEOUT, h.authenticate_publickey(user.as_str(), auth)).await?.map_err(fail)?.success() {
            return Ok(());
        }
    }
    // Couldn't sign in natively; `ssh` may still (passphrases, FIDO, …).
    Err(ConnErr::Fallback)
}

/// The live connection for `server`, connecting if needed.
async fn get_conn(server: &SftpServer, use_system: bool) -> Result<Arc<Conn>, ConnErr> {
    let key = pool_key(server, use_system);
    let slot = {
        let mut pool = POOL.lock().map_err(|_| ConnErr::Fatal(tr("internal error").into()))?;
        pool.entry(key).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))).clone()
    };
    let mut guard = slot.lock().await;
    if let Some(c) = guard.as_ref() {
        if c.alive() {
            return Ok(c.clone());
        }
    }
    *guard = None;
    let c = Arc::new(connect(server.clone(), use_system).await?);
    *guard = Some(c.clone());
    Ok(c)
}

fn drop_conn(server: &SftpServer, use_system: bool) {
    if let Ok(mut pool) = POOL.lock() {
        pool.remove(&pool_key(server, use_system));
    }
}

/// Forget every connection (e.g. after the engine setting changes).
pub fn reset() {
    if let Ok(mut pool) = POOL.lock() {
        pool.clear();
    }
    for set in [&FALLBACK, &CHECKED] {
        if let Ok(mut s) = set.lock() {
            s.clear();
        }
    }
}

/// Run `op` on the server's connection; if the connection turns out to be
/// dead, reconnect once and run it again. `None` = use the `ssh` commands.
fn run<T, F>(server: &SftpServer, use_system: bool, op: F) -> Option<Result<T, String>>
where
    T: Send,
    F: for<'a> Fn(&'a Conn) -> Fut<'a, Result<T, OpErr>> + Send + Sync,
{
    run_job(server, use_system, None, op)
}

/// `run` for a job that can be cancelled, also while it is still connecting.
fn run_job<T, F>(server: &SftpServer, use_system: bool, job: Option<&JobProgress>, op: F) -> Option<Result<T, String>>
where
    T: Send,
    F: for<'a> Fn(&'a Conn) -> Fut<'a, Result<T, OpErr>> + Send + Sync,
{
    let cancelled = async || loop {
        if job.is_some_and(|j| j.cancel.load(Ordering::Relaxed)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    };
    if !active(server, use_system) {
        return None;
    }
    RT.block_on(async {
        for attempt in 0..2 {
            let conn = tokio::select! {
                c = get_conn(server, use_system) => c,
                () = cancelled() => return Some(Err("cancelled".into())),
            };
            let conn = match conn {
                Ok(c) => c,
                Err(ConnErr::Fallback) => {
                    if let Ok(mut f) = FALLBACK.lock() {
                        f.insert(pool_key(server, use_system));
                    }
                    return None;
                }
                Err(ConnErr::Fatal(msg)) => return Some(Err(msg)),
            };
            match op(&conn).await {
                Ok(v) => return Some(Ok(v)),
                Err(e) if (e.lost || !conn.alive()) && attempt == 0 => {
                    drop_conn(server, use_system);
                    continue;
                }
                Err(e) => return Some(Err(e.msg)),
            }
        }
        Some(Err(tr("The connection was lost.").into()))
    })
}

// ----- operations --------------------------------------------------------------

fn join(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

pub fn home(server: &SftpServer, use_system: bool) -> Option<Result<String, String>> {
    run(server, use_system, |c| {
        Box::pin(async move { Ok(c.sftp.canonicalize(".").await?.to_string()) })
    })
}

pub fn list(server: &SftpServer, path: &str, use_system: bool) -> Option<Result<Vec<Entry>, String>> {
    let path = path.to_string();
    run(server, use_system, move |c| {
        let path = path.clone();
        Box::pin(async move {
            let mut entries = Vec::new();
            let mut links = Vec::new();
            for e in c.sftp.read_dir(path.as_str()).await? {
                let name = e.file_name().to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let md = e.metadata();
                if md.is_symlink() {
                    links.push(entries.len());
                }
                entries.push(Entry {
                    name,
                    is_dir: md.is_dir(),
                    size: md.len(),
                    modified: md.modified().ok(),
                    created: None,
                    loaded: true,
                    package: false,
                    tag_colors: Vec::new(),
                });
            }
            // Symlinks: list them as what they point at (folder or file).
            for i in links {
                let p = join(&path, &entries[i].name);
                if let Ok(md) = c.sftp.metadata(p.as_str()).await {
                    entries[i].is_dir = md.is_dir();
                    if !md.is_dir() {
                        entries[i].size = md.len();
                    }
                }
            }
            crate::sort_default(&mut entries);
            Ok(entries)
        })
    })
}

pub fn mkdir(server: &SftpServer, path: &str, use_system: bool) -> Option<Result<(), String>> {
    let path = path.to_string();
    run(server, use_system, move |c| {
        let path = path.clone();
        Box::pin(async move { Ok(c.sftp.create_dir(path.as_str()).await?) })
    })
}

pub fn rename(server: &SftpServer, from: &str, to: &str, use_system: bool) -> Option<Result<(), String>> {
    let (from, to) = (from.to_string(), to.to_string());
    run(server, use_system, move |c| {
        let (from, to) = (from.clone(), to.clone());
        Box::pin(async move {
            // SFTP rename never replaces an existing file; say so plainly.
            if c.sftp.try_exists(to.as_str()).await.unwrap_or(false) {
                return Err(op_err(tr("An item with that name already exists.")));
            }
            Ok(c.sftp.rename(from.as_str(), to.as_str()).await?)
        })
    })
}

pub fn touch(server: &SftpServer, path: &str, use_system: bool) -> Option<Result<(), String>> {
    let path = path.to_string();
    run(server, use_system, move |c| {
        let path = path.clone();
        Box::pin(async move {
            let mut f = c
                .sftp
                .open_with_flags(path.as_str(), OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE)
                .await?;
            f.shutdown().await?;
            Ok(())
        })
    })
}

/// Delete a file, symlink or folder tree, all over SFTP: the account's shell
/// can see other folders under the same path (a chroot, a NAS). Never follows
/// a symlink into its target.
pub fn delete(server: &SftpServer, path: &str, use_system: bool) -> Option<Result<(), String>> {
    let path = path.trim_end_matches('/').to_string();
    if path.is_empty() || !path.starts_with('/') {
        return Some(Err(tr("Refusing to delete that path.").into()));
    }
    run(server, use_system, move |c| {
        let path = path.clone();
        Box::pin(async move {
            let md = c.sftp.symlink_metadata(path.as_str()).await?;
            if !md.is_dir() {
                return Ok(c.sftp.remove_file(path.as_str()).await?);
            }
            delete_tree(c, path).await
        })
    })
}

fn delete_tree(c: &Conn, path: String) -> Fut<'_, Result<(), OpErr>> {
    use futures::{StreamExt, TryStreamExt};
    Box::pin(async move {
        let mut files = Vec::new();
        for e in c.sftp.read_dir(path.as_str()).await? {
            let name = e.file_name().to_string();
            if name == "." || name == ".." {
                continue;
            }
            let child = join(&path, &name);
            let md = e.metadata();
            if md.is_dir() && !md.is_symlink() {
                delete_tree(c, child).await?;
            } else {
                files.push(child);
            }
        }
        // Many at a time: each one waits for the server's answer.
        futures::stream::iter(files)
            .map(|f| async move { c.sftp.remove_file(f).await })
            .buffer_unordered(32)
            .try_collect::<Vec<()>>()
            .await?;
        Ok(c.sftp.remove_dir(path.as_str()).await?)
    })
}

// ----- transfers ---------------------------------------------------------------

const CHUNK: usize = 256 * 1024;

/// Wait while paused; Err when cancelled.
async fn checkpoint(prog: &JobProgress) -> Result<(), OpErr> {
    loop {
        if prog.cancel.load(Ordering::Relaxed) {
            return Err(op_err("cancelled"));
        }
        if !prog.paused.load(Ordering::Relaxed) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}


fn answer(e: &SftpError) -> Option<StatusCode> {
    match e {
        SftpError::Status(s) => Some(s.status_code),
        _ => None,
    }
}

/// A read or write of file data failed. russh-sftp reports a refusal (disk
/// full, quota) and a lost connection alike, so ask whether the server is
/// still there.
async fn data_err(c: &Conn, e: std::io::Error) -> OpErr {
    let gone = || matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::BrokenPipe);
    let lost = !c.alive() || gone() || matches!(&c.sftp.canonicalize(".").await, Err(e) if answer(e).is_none());
    let why = e.to_string();
    let msg = match why.trim() {
        "" | "Failure" => tr("The server couldn't transfer the file (is its disk full?).").to_string(),
        why => why.to_string(),
    };
    OpErr { msg, lost }
}

/// What is at `path` itself (a symlink isn't followed); `None` = nothing.
async fn lstat(c: &Conn, path: &str) -> Result<Option<FileAttributes>, OpErr> {
    match c.sftp.symlink_metadata(path).await {
        Ok(md) => Ok(Some(md)),
        Err(e) if answer(&e) == Some(StatusCode::NoSuchFile) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The version of the file at `path`, to notice later that it changed: its
/// size and date. `None` = nothing there.
pub fn version(server: &SftpServer, path: &str, use_system: bool) -> Option<Result<Option<String>, String>> {
    let path = path.to_string();
    run(server, use_system, move |c| {
        let path = path.clone();
        Box::pin(async move {
            match c.sftp.metadata(path.as_str()).await {
                Ok(m) => Ok(Some(format!("{} {}", m.len(), m.mtime.unwrap_or(0)))),
                Err(e) if answer(&e) == Some(StatusCode::NoSuchFile) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
    })
}

/// Follow `path` through symlinks to the file it stands for, and what is
/// there (`None` = nothing yet).
async fn follow_links(c: &Conn, path: &str) -> Result<(String, Option<FileAttributes>), OpErr> {
    let mut path = path.to_string();
    for _ in 0..32 {
        let md = lstat(c, &path).await?;
        if !md.as_ref().is_some_and(|m| m.is_symlink()) {
            return Ok((path, md));
        }
        let to = c.sftp.read_link(path.as_str()).await?.to_string();
        path = if to.starts_with('/') { to } else { remote_sibling(&path, &to) };
    }
    Err(op_err(tr("Too many levels of symbolic links.")))
}

/// Download `remote` (a file) to `local`, under a temporary name until it is
/// complete. A reconnect or retry continues what this job (`prog`) wrote,
/// unless the server's file changed. Without `replace`, a taken name is an error.
pub fn download(
    server: &SftpServer,
    remote: &str,
    local: &Path,
    replace: bool,
    prog: &Arc<JobProgress>,
    use_system: bool,
) -> Option<Result<(), String>> {
    let (remote, dest) = (remote.to_string(), local.to_path_buf());
    let p = prog.clone();
    let got = run_job(server, use_system, Some(prog), move |c| {
        let (remote, local, prog) = (remote.clone(), dest.clone(), p.clone());
        Box::pin(async move {
            let r = download_part(c, &remote, &local, &prog).await;
            if r.as_ref().is_err_and(|e| !e.lost && c.alive()) {
                crate::discard_download(&prog, &local);
            }
            r
        })
    })?;
    Some(got.and_then(|()| crate::finish_download(prog, local, replace)))
}

async fn download_part(c: &Conn, remote: &str, local: &Path, prog: &JobProgress) -> Result<(), OpErr> {
    let key = local.to_string_lossy();
    let md = c.sftp.metadata(remote).await?;
    let size = md.len();
    let stamp = (size, md.modified().ok());
    if let Some(parent) = local.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut open = tokio::fs::OpenOptions::new();
    open.write(true);
    let (temp, start) = match prog.part(&key) {
        Some(p) => {
            let have = std::fs::metadata(local.with_file_name(&p.temp)).map(|m| m.len()).unwrap_or(0);
            let start = if p.stamp == stamp && have <= size { have } else { 0 };
            open.create(true).truncate(start == 0);
            (p.temp, start)
        }
        None => {
            open.create_new(true);
            (part_name("part"), 0)
        }
    };
    let mut out = open.open(local.with_file_name(&temp)).await?;
    prog.set_part(&key, Some(Part { temp, stamp, ..Default::default() }));
    out.seek(std::io::SeekFrom::Start(start)).await?;
    let mut src = c.sftp.open(remote).await?;
    src.seek(std::io::SeekFrom::Start(start)).await?;
    prog.total.store(size, Ordering::Relaxed);
    prog.done.store(start, Ordering::Relaxed);
    let mut buf = vec![0u8; CHUNK];
    loop {
        checkpoint(prog).await?;
        let n = match src.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                out.flush().await?;
                return Err(data_err(c, e).await);
            }
        };
        out.write_all(&buf[..n]).await?;
        prog.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    out.flush().await?;
    Ok(())
}

/// Upload the file or folder of `plan`. A reconnect or retry skips what this
/// job (`prog`) finished and continues what it started; anything else at the
/// destination is left alone, or replaced with `replace`.
pub fn upload(
    server: &SftpServer,
    plan: &Arc<UploadPlan>,
    replace: bool,
    prog: &Arc<JobProgress>,
    use_system: bool,
) -> Option<Result<(), String>> {
    let (plan, prog) = (plan.clone(), prog.clone());
    let base = prog.done.load(Ordering::Relaxed);
    let job = prog.clone();
    run_job(server, use_system, Some(&job), move |c| {
        let (plan, prog) = (plan.clone(), prog.clone());
        Box::pin(async move {
            prog.done.store(base, Ordering::Relaxed);
            for (local, remote, size) in plan.iter() {
                checkpoint(&prog).await?;
                let at = prog.done.load(Ordering::Relaxed);
                let Some(size) = size else {
                    make_dir(c, remote, &prog).await?;
                    continue;
                };
                // In a folder this job made, every name is its own.
                let own = plan[0].2.is_none();
                if let Err(e) = upload_file(c, local, remote, own, replace, at, &prog).await {
                    if !e.lost && c.alive() {
                        let _ = discard_part(c, &prog, remote).await;
                    }
                    return Err(e);
                }
                prog.done.store(at + size, Ordering::Relaxed);
            }
            Ok(())
        })
    })
}

/// Create a folder of the upload, unless this job already did.
async fn make_dir(c: &Conn, remote: &str, prog: &JobProgress) -> Result<(), OpErr> {
    let sent = prog.part(remote);
    if sent.as_ref().is_some_and(|p| p.done) {
        return Ok(());
    }
    let mut part = Part { temp: remote.into(), target: remote.into(), ..Default::default() };
    prog.set_part(remote, Some(part.clone()));
    if let Err(e) = c.sftp.create_dir(remote).await {
        let e = OpErr::from(e);
        if e.lost {
            return Err(e);
        }
        let there = lstat(c, remote).await?;
        // Made by the try whose answer was lost?
        if sent.is_none() || !there.as_ref().is_some_and(|m| m.is_dir()) {
            prog.set_part(remote, None);
            return Err(if there.is_some() { op_err(NAME_TAKEN) } else { e });
        }
    }
    part.done = true;
    prog.set_part(remote, Some(part));
    Ok(())
}

/// Send `local` from `start` on into `out`, and close it.
async fn send(c: &Conn, local: &Path, mut out: SftpFile, start: u64, at: u64, prog: &JobProgress) -> Result<(), OpErr> {
    prog.done.store(at + start, Ordering::Relaxed);
    let mut src = tokio::fs::File::open(local).await?;
    src.seek(std::io::SeekFrom::Start(start)).await?;
    if let Err(e) = out.seek(std::io::SeekFrom::Start(start)).await {
        return Err(data_err(c, e).await);
    }
    let mut buf = vec![0u8; CHUNK];
    loop {
        checkpoint(prog).await?;
        let n = src.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        if let Err(e) = out.write_all(&buf[..n]).await {
            return Err(data_err(c, e).await);
        }
        prog.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    match out.shutdown().await {
        Ok(()) => Ok(()),
        Err(e) => Err(data_err(c, e).await),
    }
}

/// Upload one file. It goes to a temporary name in the same folder and is
/// swapped in once complete, with the permissions and owner of the file it
/// replaces. Where that can't be done (the folder isn't writable, the owner
/// can't be kept) the file is written in place, as `own` files always are.
/// `at` is the job's byte count when this file starts.
async fn upload_file(
    c: &Conn,
    local: &Path,
    remote: &str,
    own: bool,
    replace: bool,
    at: u64,
    prog: &JobProgress,
) -> Result<(), OpErr> {
    let md = std::fs::metadata(local)?;
    let stamp = (md.len(), md.modified().ok());
    let mut before = prog.part(remote);
    if before.as_ref().is_some_and(|p| p.done) {
        return Ok(());
    }
    if own || before.as_ref().is_some_and(|p| p.temp == remote) {
        return write_own(c, local, remote, stamp, at, prog).await;
    }
    if let Some(p) = before.as_mut().filter(|p| p.swapping) {
        if !settle_swap(c, p).await? {
            (p.swapping, p.aside) = (false, None);
        } else if p.stamp == stamp {
            p.done = true;
            prog.set_part(remote, before);
            return Ok(());
        } else {
            // What made it there is an earlier version of the file.
            before = None;
        }
        prog.set_part(remote, before.clone());
    }
    let (target, old) = if replace { follow_links(c, remote).await? } else { (remote.to_string(), lstat(c, remote).await?) };
    if let Some(old) = &old {
        if !replace {
            return Err(op_err(NAME_TAKEN));
        }
        if old.is_dir() {
            return Err(op_err(tr("There's a folder with that name.")));
        }
        if old.is_character() || old.is_block() || old.is_fifo() {
            return write_in_place(c, local, &target, at, prog).await;
        }
        // A read-only file is refused, even where its folder would let us
        // replace it.
        c.sftp.open_with_flags(target.as_str(), OpenFlags::WRITE).await?.close().await?;
    }
    if before.as_ref().is_some_and(|p| p.target != target) {
        discard_part(c, prog, remote).await?;
        before = None;
    }
    // Continue what this job wrote, if it is of this same version.
    let mut start = 0;
    if let Some(p) = before.as_ref().filter(|p| p.stamp == stamp) {
        start = resume_from(lstat(c, &p.temp).await?, stamp.0);
    }
    let flags = match (&before, start) {
        (None, _) => OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
        (_, 0) => OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
        _ => OpenFlags::WRITE,
    };
    let mut attrs = FileAttributes::empty();
    // Never more readable, while it is written, than the file it replaces.
    attrs.permissions = old.as_ref().and_then(|o| o.permissions).map(|m| (m & 0o700) | 0o600);
    let temp = before.map_or_else(|| remote_sibling(&target, &part_name("part")), |p| p.temp);
    let mut part = Part { temp: temp.clone(), target: target.clone(), stamp, ..Default::default() };
    prog.set_part(remote, Some(part.clone()));
    let out = match c.sftp.open_with_flags_and_attributes(temp.as_str(), flags, attrs).await {
        Ok(f) => f,
        Err(e) if old.is_some() && answer(&e) == Some(StatusCode::PermissionDenied) => {
            prog.set_part(remote, None);
            return write_in_place(c, local, &target, at, prog).await;
        }
        Err(e) => return Err(e.into()),
    };
    if let Some(old) = &old {
        let new = out.metadata().await?;
        if (new.uid, new.gid) != (old.uid, old.gid) {
            let mut owner = FileAttributes::empty();
            (owner.uid, owner.gid) = (old.uid, old.gid);
            match out.set_metadata(owner).await {
                Err(e) if answer(&e).is_some() => {
                    let _ = out.close().await;
                    discard_part(c, prog, remote).await?;
                    return write_in_place(c, local, &target, at, prog).await;
                }
                r => r?,
            }
        }
    }
    send(c, local, out, start, at, prog).await?;
    if let Some(mode) = old.as_ref().and_then(|o| o.permissions) {
        let mut perms = FileAttributes::empty();
        perms.permissions = Some(mode & 0o7777);
        match c.sftp.set_metadata(temp.as_str(), perms).await {
            Err(e) if answer(&e).is_some() => {
                discard_part(c, prog, remote).await?;
                return write_in_place(c, local, &target, at, prog).await;
            }
            r => r?,
        }
    }
    part.swapping = true;
    prog.set_part(remote, Some(part.clone()));
    if old.is_some() {
        match c.sftp.posix_rename(temp.as_str(), target.as_str()).await {
            Ok(true) => {}
            Ok(false) => swap_in_two_steps(c, remote, &mut part, prog).await?,
            Err(e) if answer(&e) == Some(StatusCode::OpUnsupported) => swap_in_two_steps(c, remote, &mut part, prog).await?,
            Err(e) => return Err(e.into()),
        }
    } else if let Err(e) = c.sftp.rename(temp.as_str(), target.as_str()).await {
        // A plain rename refuses a name that was taken meanwhile.
        match answer(&e) {
            Some(_) if lstat(c, &target).await?.is_some() => return Err(op_err(NAME_TAKEN)),
            // A drop box that lets files in but not renamed.
            Some(StatusCode::PermissionDenied | StatusCode::OpUnsupported) if target == remote => {
                discard_part(c, prog, remote).await?;
                return write_own(c, local, remote, stamp, at, prog).await;
            }
            _ => return Err(e.into()),
        }
    }
    (part.done, part.aside) = (true, None);
    prog.set_part(remote, Some(part));
    Ok(())
}

/// Writes are pipelined (up to 64 × 32 KiB in flight), so after a drop the
/// remote size can run ahead of the contiguous data: rewrite the last few MiB
/// rather than trust it.
fn resume_from(there: Option<FileAttributes>, size: u64) -> u64 {
    const REWRITE: u64 = 4 * 1024 * 1024;
    let have = there.map_or(0, |m| m.len());
    if have <= size { have.saturating_sub(REWRITE) } else { 0 }
}

/// Write a new file under its final name, continuing it only if this job
/// started it.
async fn write_own(
    c: &Conn,
    local: &Path,
    remote: &str,
    stamp: (u64, Option<std::time::SystemTime>),
    at: u64,
    prog: &JobProgress,
) -> Result<(), OpErr> {
    let start = match prog.part(remote) {
        Some(p) if p.stamp == stamp => resume_from(lstat(c, remote).await?, stamp.0),
        _ => 0,
    };
    let flags = if start == 0 { OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE } else { OpenFlags::WRITE };
    prog.touched.store(true, Ordering::Relaxed);
    let out = c.sftp.open_with_flags(remote, flags).await?;
    let mut part = Part { temp: remote.into(), target: remote.into(), stamp, ..Default::default() };
    prog.set_part(remote, Some(part.clone()));
    send(c, local, out, start, at, prog).await?;
    part.done = true;
    prog.set_part(remote, Some(part));
    Ok(())
}

/// Overwrite an existing file where it is, always from the start.
async fn write_in_place(c: &Conn, local: &Path, target: &str, at: u64, prog: &JobProgress) -> Result<(), OpErr> {
    prog.touched.store(true, Ordering::Relaxed);
    let out = c.sftp.open_with_flags(target, OpenFlags::TRUNCATE | OpenFlags::WRITE).await?;
    send(c, local, out, 0, at, prog).await
}

/// Replace `part.target` on a server without an atomic replace: the old file
/// moves aside, the new one in, and the old one back if that fails.
async fn swap_in_two_steps(c: &Conn, key: &str, part: &mut Part, prog: &JobProgress) -> Result<(), OpErr> {
    let aside = remote_sibling(&part.target, &part_name("old"));
    part.aside = Some(aside.clone());
    prog.set_part(key, Some(part.clone()));
    c.sftp.rename(part.target.as_str(), aside.as_str()).await?;
    if let Err(e) = c.sftp.rename(part.temp.as_str(), part.target.as_str()).await {
        let mut e = OpErr::from(e);
        // (Lost: the next try finds both and puts things right.)
        if !e.lost && c.sftp.rename(aside.as_str(), part.target.as_str()).await.is_err() {
            e.msg.push_str(&trf!(" The previous version is on the server as “{aside}”.", aside = aside));
        }
        return Err(e);
    }
    remove_aside(c, &aside).await
}

/// Remove the replaced version. A lost connection is an error, so that the
/// next try comes back for it.
async fn remove_aside(c: &Conn, aside: &str) -> Result<(), OpErr> {
    match c.sftp.remove_file(aside).await {
        Err(e) if answer(&e).is_none() => Err(e.into()),
        _ => Ok(()),
    }
}

/// After a swap whose answer never came: true if the new file is in place.
/// Otherwise the old one is, put back from aside if need be.
async fn settle_swap(c: &Conn, p: &Part) -> Result<bool, OpErr> {
    let temp = lstat(c, &p.temp).await?;
    let now = lstat(c, &p.target).await?;
    let Some(aside) = &p.aside else {
        return Ok(temp.is_none() && now.is_some_and(|m| m.len() == p.stamp.0));
    };
    let old = lstat(c, aside).await?;
    if now.is_none() && old.is_some() {
        c.sftp.rename(aside.as_str(), p.target.as_str()).await?;
        return Ok(false);
    }
    let swapped = temp.is_none() && now.is_some();
    if swapped && old.is_some() {
        remove_aside(c, aside).await?;
    }
    Ok(swapped)
}

/// Drop an unfinished part: the previous version back in place, the
/// temporary file removed.
async fn discard_part(c: &Conn, prog: &JobProgress, key: &str) -> Result<(), OpErr> {
    let Some(p) = prog.part(key).filter(|p| !p.done) else { return Ok(()) };
    if !(p.swapping && settle_swap(c, &p).await?) && lstat(c, &p.temp).await?.is_some_and(|m| !m.is_dir()) {
        c.sftp.remove_file(p.temp.as_str()).await?;
    }
    prog.set_part(key, None);
    Ok(())
}

/// Remove the temporary files an abandoned upload left behind.
pub fn discard_upload(server: &SftpServer, prog: &Arc<JobProgress>, use_system: bool) -> Option<Result<(), String>> {
    let keys: Vec<String> = prog.parts.lock().ok()?.iter().filter(|(_, p)| !p.done).map(|(k, _)| k.clone()).collect();
    if keys.is_empty() {
        return Some(Ok(()));
    }
    let prog = prog.clone();
    run(server, use_system, move |c| {
        let (keys, prog) = (keys.clone(), prog.clone());
        Box::pin(async move {
            for key in &keys {
                discard_part(c, &prog, key).await?;
            }
            Ok(())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_g() {
        let out = "user alex\nhostname 10.0.0.5\nport 2200\nidentityfile ~/.ssh/id_ed25519\nidentityfile /keys/b\n\
                   identitiesonly yes\nidentityagent none\nproxyjump bastion\nproxycommand none\n\
                   userknownhostsfile ~/.ssh/known_hosts ~/.ssh/known_hosts2\nglobalknownhostsfile /etc/ssh/ssh_known_hosts\n\
                   stricthostkeychecking accept-new\nconnecttimeout 5\n";
        let r = parse_ssh_g(out);
        assert_eq!(r.user, "alex");
        assert_eq!(r.hostname, "10.0.0.5");
        assert_eq!(r.port, 2200);
        assert_eq!(r.identity_files.len(), 2);
        assert!(r.identity_files[0].ends_with(".ssh/id_ed25519"));
        assert!(r.identities_only);
        assert_eq!(r.identity_agent, Some(None));
        assert_eq!(r.proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(r.proxy_command, None);
        assert_eq!(r.known_hosts.len(), 3);
        assert_eq!(r.strict, Strict::AcceptNew);
        assert_eq!(r.connect_timeout, Duration::from_secs(5));
    }

    #[test]
    fn unknown_host_round_trips_through_the_error_string() {
        let u = UnknownHost {
            name: "10.0.0.5".into(),
            port: 2200,
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:abc".into(),
            display: "web".into(),
        };
        assert_eq!(parse_unknown_host(&u.to_error()), Some(u));
        assert_eq!(parse_unknown_host("Permission denied."), None);
        assert_eq!(known_hosts_name("h", 22), "h");
        assert_eq!(known_hosts_name("h", 2200), "[h]:2200");
    }

    /// A host not in known_hosts is refused with a trust prompt, then
    /// accepted (and recorded) once approved. Needs the test server:
    /// SHUFFLE_TEST_SFTP=host:port SHUFFLE_SFTP_KEY=key cargo test unknown_host_live -- --ignored
    #[test]
    #[ignore]
    fn unknown_host_live() {
        let target = std::env::var("SHUFFLE_TEST_SFTP").unwrap();
        let mut srv = crate::parse_sftp_url(&target).unwrap();
        srv.key = std::env::var("SHUFFLE_SFTP_KEY").unwrap();
        let kh = std::env::temp_dir().join(format!("shuffle-kh-{}", std::process::id()));
        let _ = std::fs::remove_file(&kh);
        let saved = std::env::var_os("SHUFFLE_SSH_KNOWN_HOSTS");
        reset(); // a fresh handshake, not a pooled connection
        // SAFETY: tests in this module don't read the env concurrently.
        unsafe { std::env::set_var("SHUFFLE_SSH_KNOWN_HOSTS", &kh) };
        let err = home(&srv, false).unwrap().unwrap_err();
        let u = parse_unknown_host(&err).expect("expected an unknown-host prompt");
        assert!(u.fingerprint.starts_with("SHA256:"), "{u:?}");
        approve_host(&u);
        let h = home(&srv, false).unwrap().expect("connects once approved");
        assert!(h.starts_with('/'));
        assert!(std::fs::read_to_string(&kh).unwrap().contains(&known_hosts_name(&u.name, u.port)));
        // A different key for the same host is refused outright.
        reset();
        let other = "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
        std::fs::write(&kh, format!("{} ssh-ed25519 {other}\n", known_hosts_name(&u.name, u.port))).unwrap();
        let err = home(&srv, false).unwrap().unwrap_err();
        assert!(err.contains("ssh-keygen -R"), "{err}");
        let _ = std::fs::remove_file(&kh);
        reset();
        match saved {
            // SAFETY: as above.
            Some(v) => unsafe { std::env::set_var("SHUFFLE_SSH_KNOWN_HOSTS", v) },
            None => unsafe { std::env::remove_var("SHUFFLE_SSH_KNOWN_HOSTS") },
        }
    }

    /// Big transfers report progress, pause, cancel,
    /// and survive the connection being killed mid-way. Needs the test server
    /// (see unknown_host_live) plus SHUFFLE_SSH_KNOWN_HOSTS, SHUFFLE_TEST_SFTP_DIR
    /// and SHUFFLE_TEST_SSHD_PID (to kill its session processes).
    #[test]
    #[ignore]
    fn transfers_live() {
        use std::sync::atomic::Ordering::Relaxed;
        let mut srv = crate::parse_sftp_url(&std::env::var("SHUFFLE_TEST_SFTP").unwrap()).unwrap();
        srv.key = std::env::var("SHUFFLE_SFTP_KEY").unwrap();
        let dir = std::env::var("SHUFFLE_TEST_SFTP_DIR").unwrap();
        let tmp = std::env::temp_dir().join(format!("shuffle-xfer-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        // 48 MiB of non-repeating bytes.
        let mut data = vec![0u8; 48 << 20];
        let mut x: u64 = 0x9E3779B97F4A7C15;
        for b in data.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        let src = tmp.join("big.bin");
        std::fs::write(&src, &data).unwrap();
        let remote = format!("{dir}/big.bin");

        // Upload, pausing part way: progress must stop while paused.
        let prog = Arc::new(JobProgress::default());
        let p2 = prog.clone();
        let watcher = std::thread::spawn(move || {
            while p2.done.load(Relaxed) < 8 << 20 {
                std::thread::sleep(Duration::from_millis(5));
            }
            p2.paused.store(true, Relaxed);
            std::thread::sleep(Duration::from_millis(400));
            let a = p2.done.load(Relaxed);
            std::thread::sleep(Duration::from_millis(600));
            let b = p2.done.load(Relaxed);
            p2.paused.store(false, Relaxed);
            (a, b)
        });
        crate::sftp_upload_job(&srv, &src, &remote, false, &prog, false).unwrap();
        let (a, b) = watcher.join().unwrap();
        assert_eq!(a, b, "progress moved while paused");
        assert_eq!(prog.done.load(Relaxed), data.len() as u64);
        assert_eq!(prog.total.load(Relaxed), data.len() as u64);

        // Download, cancelled half way: an error, and nothing left behind.
        let dst = tmp.join("back.bin");
        let prog = Arc::new(JobProgress::default());
        let p2 = prog.clone();
        let canceller = std::thread::spawn(move || {
            while p2.done.load(Relaxed) < 20 << 20 {
                std::thread::sleep(Duration::from_millis(2));
            }
            p2.cancel.store(true, Relaxed);
        });
        let err = download(&srv, &remote, &dst, false, &prog, false).unwrap().unwrap_err();
        canceller.join().unwrap();
        assert_eq!(err, "cancelled");
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 1, "only the source is left");
        download(&srv, &remote, &dst, false, &Arc::new(JobProgress::default()), false).unwrap().unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), data, "download differs");

        // Kill the server side of the connection mid-upload: the transfer
        // reconnects by itself and still lands intact.
        if let Ok(pid) = std::env::var("SHUFFLE_TEST_SSHD_PID") {
            let prog = Arc::new(JobProgress::default());
            let p2 = prog.clone();
            let killer = std::thread::spawn(move || {
                while p2.done.load(Relaxed) < 12 << 20 {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let _ = Command::new("pkill").arg("-P").arg(&pid).status();
            });
            let remote2 = format!("{dir}/big2.bin");
            crate::sftp_upload_job(&srv, &src, &remote2, false, &prog, false).unwrap();
            killer.join().unwrap();
            let back2 = tmp.join("back2.bin");
            download(&srv, &remote2, &back2, false, &Arc::new(JobProgress::default()), false).unwrap().unwrap();
            assert_eq!(std::fs::read(&back2).unwrap(), data, "upload after a dropped connection differs");
            delete(&srv, &remote2, false).unwrap().unwrap();
        }
        delete(&srv, &remote, false).unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A throwaway in-process SSH server that only takes a password (or only
    /// keyboard-interactive), handing the sftp subsystem to macOS's own
    /// sftp-server.
    mod pw_server {
        use russh::server::{Auth, ChannelOpenHandle, Handler, Msg, Response, Session};
        use russh::{Channel, ChannelId, MethodKind, MethodSet};
        use std::collections::HashMap;
        use std::sync::Arc;
        use tokio::io::AsyncWriteExt;

        pub const PASSWORD: &str = "c0rrect horse \"battery\"";

        pub struct H {
            pub kbd: bool,
            pub chans: HashMap<ChannelId, Channel<Msg>>,
        }

        impl Handler for H {
            type Error = russh::Error;
            async fn auth_password(&mut self, _: &str, pw: &str) -> Result<Auth, Self::Error> {
                Ok(if !self.kbd && pw == PASSWORD { Auth::Accept } else { Auth::reject() })
            }
            async fn auth_keyboard_interactive<'a>(
                &'a mut self,
                _: &str,
                _: &str,
                response: Option<Response<'a>>,
            ) -> Result<Auth, Self::Error> {
                if !self.kbd {
                    return Ok(Auth::reject());
                }
                Ok(match response {
                    None => Auth::Partial {
                        name: "".into(),
                        instructions: "".into(),
                        prompts: vec![("Password: ".into(), false)].into(),
                    },
                    Some(mut r) => match r.next() {
                        Some(b) if &b[..] == PASSWORD.as_bytes() => Auth::Accept,
                        _ => Auth::reject(),
                    },
                })
            }
            async fn channel_open_session(
                &mut self,
                channel: Channel<Msg>,
                reply: ChannelOpenHandle,
                _: &mut Session,
            ) -> Result<(), Self::Error> {
                self.chans.insert(channel.id(), channel);
                reply.accept().await;
                Ok(())
            }
            async fn subsystem_request(
                &mut self,
                id: ChannelId,
                name: &str,
                session: &mut Session,
            ) -> Result<(), Self::Error> {
                match self.chans.remove(&id) {
                    Some(ch) if name == "sftp" => {
                        session.channel_success(id)?;
                        let handle = session.handle();
                        tokio::spawn(async move {
                            let mut child = tokio::process::Command::new("/usr/libexec/sftp-server")
                                .stdin(std::process::Stdio::piped())
                                .stdout(std::process::Stdio::piped())
                                .kill_on_drop(true)
                                .spawn()
                                .unwrap();
                            let (mut out, mut inp) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
                            let (mut from, mut to) = tokio::io::split(ch.into_stream());
                            // (Dropping its stdin is what ends sftp-server.)
                            let up = async move { tokio::io::copy(&mut from, &mut inp).await };
                            let down = async {
                                let _ = tokio::io::copy(&mut out, &mut to).await;
                                let _ = to.shutdown().await;
                            };
                            let _ = tokio::join!(up, down);
                            let _ = handle.close(id).await;
                        });
                    }
                    _ => session.channel_failure(id)?,
                }
                Ok(())
            }
        }

        /// Serve on 127.0.0.1 (random port) until the process exits.
        pub fn start(kbd: bool, key: russh::keys::PrivateKey) -> u16 {
            let mut methods = MethodSet::empty();
            methods.push(if kbd { MethodKind::KeyboardInteractive } else { MethodKind::Password });
            let config = Arc::new(russh::server::Config {
                methods,
                keys: vec![key],
                auth_rejection_time: std::time::Duration::from_millis(10),
                ..Default::default()
            });
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            super::RT.spawn(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                while let Ok((sock, _)) = listener.accept().await {
                    let h = H { kbd, chans: HashMap::new() };
                    if let Ok(s) = russh::server::run_stream(config.clone(), sock, h).await {
                        tokio::spawn(s);
                    }
                }
            });
            port
        }
    }

    /// Password and keyboard-interactive sign-in with the Keychain password,
    /// and a clear message when the password is wrong. Writes (then removes)
    /// two test entries in the login Keychain.
    ///   cargo test password_auth_live -- --ignored
    #[test]
    #[ignore]
    fn password_auth_live() {
        let tmp = std::env::temp_dir().join(format!("shuffle-pw-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let keyfile = tmp.join("hostkey");
        assert!(Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&keyfile)
            .status()
            .unwrap()
            .success());
        let key = russh::keys::load_secret_key(&keyfile, None).unwrap();
        let kh = tmp.join("known_hosts");
        let saved = std::env::var_os("SHUFFLE_SSH_KNOWN_HOSTS");
        // SAFETY: tests in this module don't read the env concurrently.
        unsafe { std::env::set_var("SHUFFLE_SSH_KNOWN_HOSTS", &kh) };
        reset();
        let user = std::env::var("USER").unwrap();
        for kbd in [false, true] {
            let port = pw_server::start(kbd, key.clone());
            let mut srv = crate::parse_sftp_url(&format!("{user}@127.0.0.1:{port}")).unwrap();
            srv.use_password = true;
            // Unknown host first, then trust it.
            crate::keychain_set_password(&srv, pw_server::PASSWORD);
            let err = home(&srv, false).unwrap().unwrap_err();
            approve_host(&parse_unknown_host(&err).expect("trust prompt"));
            let h = home(&srv, false).unwrap().expect("signs in with the password");
            let listed = list(&srv, &h, false).unwrap().expect("lists home");
            assert!(!listed.is_empty(), "kbd={kbd}");
            // Wrong password: refused with a readable message, no fallback.
            reset();
            crate::keychain_set_password(&srv, "nope");
            let err = home(&srv, false).unwrap().unwrap_err();
            assert!(err.contains("Authentication failed"), "kbd={kbd}: {err}");
            // No password saved at all.
            crate::keychain_delete_password(&srv);
            reset();
            let err = home(&srv, false).unwrap().unwrap_err();
            assert!(err.contains("No saved password"), "kbd={kbd}: {err}");
            // The same with the `ssh`/`sftp` commands, on a host not seen yet.
            crate::keychain_set_password(&srv, pw_server::PASSWORD);
            std::fs::remove_file(&kh).unwrap();
            APPROVED.lock().unwrap().clear();
            reset();
            ENABLED.store(false, Ordering::Relaxed);
            let err = crate::sftp_home(&srv, false).unwrap_err();
            approve_host(&parse_unknown_host(&err).expect("trust prompt before the password is sent"));
            let home = crate::sftp_home(&srv, false);
            let _ = Command::new("ssh").arg("-o").arg(format!("ControlPath={}", crate::ssh_control_path(&srv).display())).args(["-O", "exit", "x"]).output();
            ENABLED.store(true, Ordering::Relaxed);
            crate::keychain_delete_password(&srv);
            assert!(home.as_ref().is_ok_and(|h| h.starts_with('/')), "kbd={kbd}: {home:?}");
        }
        reset();
        match saved {
            // SAFETY: as above.
            Some(v) => unsafe { std::env::set_var("SHUFFLE_SSH_KNOWN_HOSTS", v) },
            None => unsafe { std::env::remove_var("SHUFFLE_SSH_KNOWN_HOSTS") },
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
