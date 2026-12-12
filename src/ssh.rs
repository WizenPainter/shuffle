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
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{OpenFlags, StatusCode};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::{Entry, JobProgress, SftpServer};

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
                    StatusCode::NoSuchFile => "No such file or folder.".into(),
                    StatusCode::PermissionDenied => "Permission denied.".into(),
                    StatusCode::Failure if !s.error_message.trim().is_empty() => s.error_message.trim().to_string(),
                    StatusCode::Failure => "The server refused the operation.".into(),
                    StatusCode::OpUnsupported => "The server doesn't support that operation.".into(),
                    other => format!("{other:?}"),
                },
                lost: false,
            },
            other => OpErr { msg: format!("The connection was lost ({other})."), lost: true },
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
        .map_err(|e| format!("couldn't run ssh: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().last().unwrap_or("Invalid SSH configuration.").to_string());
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

    /// Run a shell command; Ok((exit status, stderr)).
    async fn exec(&self, command: &str) -> Result<(u32, String), OpErr> {
        use russh::ChannelMsg;
        let mut ch = self
            .handle
            .channel_open_session()
            .await
            .map_err(|e| OpErr { msg: e.to_string(), lost: true })?;
        ch.exec(true, command).await.map_err(|e| op_err(e.to_string()))?;
        let (mut status, mut err) = (None, Vec::new());
        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::ExtendedData { data, .. } => err.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok((status.unwrap_or(255), String::from_utf8_lossy(&err).trim().to_string()))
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
    cmd.spawn().map(Some).map_err(|e| format!("couldn't start the proxy for this host: {e}"))
}

fn friendly_net_error(e: &str) -> String {
    let low = e.to_ascii_lowercase();
    if low.contains("refused") {
        "Connection refused — is SSH running on that port?".into()
    } else if low.contains("timed out") || low.contains("elapsed") {
        "Connection timed out.".into()
    } else if low.contains("nodename") || low.contains("not known") || low.contains("failed to lookup") {
        "Host not found.".into()
    } else if low.contains("unreachable") {
        "The network or host is unreachable.".into()
    } else {
        format!("Couldn't connect: {e}")
    }
}

async fn connect(server: SftpServer, use_system: bool) -> Result<Conn, ConnErr> {
    let r = resolve(&server, use_system).map_err(ConnErr::Fatal)?;
    let mut config = client::Config {
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        inactivity_timeout: None,
        ..Default::default()
    };
    // Prefer host key types we already know for this host.
    let known = known_algorithms(&r);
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
    let mut proxy = spawn_proxy(&r).map_err(ConnErr::Fatal)?;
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
    let mut handle = match connected {
        Err(_) => return Err(ConnErr::Fatal("Connection timed out.".into())),
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            return Err(ConnErr::Fatal(match host_verdict {
                Some(HostVerdict::Unknown(u)) => u.to_error(),
                Some(HostVerdict::Changed) => format!(
                    "The server's identity doesn't match the one saved for it, so the connection was refused \
                     (this can mean someone is intercepting it). If {} was reinstalled or changed keys, \
                     remove the old key with: ssh-keygen -R {}",
                    server.host.trim(),
                    known_hosts_name(&r.host_key_alias.clone().unwrap_or_else(|| r.hostname.clone()), r.port)
                ),
                Some(HostVerdict::Refused) => format!(
                    "{} isn't in your known_hosts and your SSH config requires it (StrictHostKeyChecking yes).",
                    server.host.trim()
                ),
                _ if proxy.is_some() => format!("Couldn't connect through the proxy/jump host: {e}"),
                _ => friendly_net_error(&e.to_string()),
            }))
        }
    };
    authenticate(&mut handle, &r, &server).await?;
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| ConnErr::Fatal(format!("Couldn't open a session: {e}")))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| ConnErr::Fatal(format!("The server has no SFTP service: {e}")))?;
    let cfg = russh_sftp::client::Config {
        max_concurrent_reads: 64,
        max_concurrent_writes: 64,
        request_timeout_secs: 30,
        ..Default::default()
    };
    let sftp = SftpSession::new_with_config(channel.into_stream(), cfg)
        .await
        .map_err(|e| ConnErr::Fatal(format!("Couldn't start SFTP: {e}")))?;
    Ok(Conn { handle, sftp, _proxy: proxy })
}

async fn authenticate(h: &mut client::Handle<Handler>, r: &Resolved, server: &SftpServer) -> Result<(), ConnErr> {
    let user = r.user.clone();
    let fail = |_| ConnErr::Fatal("The connection closed during sign-in.".into());
    if server.use_password {
        let pw = crate::keychain_get_password(server)
            .ok_or_else(|| ConnErr::Fatal("No saved password — edit the server to set it.".into()))?;
        let denied = || ConnErr::Fatal("Authentication failed — check the username and password.".into());
        let kbd = match h.authenticate_password(user.as_str(), pw.as_str()).await.map_err(fail)? {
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
        let mut resp = h.authenticate_keyboard_interactive_start(user.as_str(), None).await.map_err(fail)?;
        for _ in 0..4 {
            match resp {
                K::Success => return Ok(()),
                K::Failure { .. } => break,
                K::InfoRequest { prompts, .. } => {
                    let answers = prompts.iter().map(|p| if p.echo { String::new() } else { pw.clone() }).collect();
                    resp = h.authenticate_keyboard_interactive_respond(answers).await.map_err(fail)?;
                }
            }
        }
        return Err(denied());
    }
    let rsa_hash = h.best_supported_rsa_hash().await.ok().flatten().flatten();
    // 1. Keys in the agent (unless this server is pinned to one key file).
    if !(r.identities_only && !r.identity_files.is_empty()) {
        let agent = match &r.identity_agent {
            Some(None) => None,
            Some(Some(path)) => russh::keys::agent::client::AgentClient::connect_uds(path).await.ok().map(|a| a.dynamic()),
            None => russh::keys::agent::client::AgentClient::connect_env().await.ok().map(|a| a.dynamic()),
        };
        if let Some(mut agent) = agent {
            if let Ok(ids) = agent.request_identities().await {
                for id in ids.iter().take(8) {
                    let pk = id.public_key().into_owned();
                    let hash = if pk.algorithm().is_rsa() { rsa_hash } else { None };
                    if let Ok(res) = h.authenticate_publickey_with(user.as_str(), pk, hash, &mut agent).await {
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
        if h.authenticate_publickey(user.as_str(), auth).await.map_err(fail)?.success() {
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
        let mut pool = POOL.lock().map_err(|_| ConnErr::Fatal("internal error".into()))?;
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
    if let Ok(mut f) = FALLBACK.lock() {
        f.clear();
    }
}

/// Run `op` on the server's connection; if the connection turns out to be
/// dead, reconnect once and run it again. `None` = use the `ssh` commands.
fn run<T, F>(server: &SftpServer, use_system: bool, op: F) -> Option<Result<T, String>>
where
    T: Send,
    F: for<'a> Fn(&'a Conn) -> Fut<'a, Result<T, OpErr>> + Send + Sync,
{
    if !active(server, use_system) {
        return None;
    }
    RT.block_on(async {
        for attempt in 0..2 {
            let conn = match get_conn(server, use_system).await {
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
        Some(Err("The connection was lost.".into()))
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
                return Err(op_err("An item with that name already exists."));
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

/// Delete a file, symlink or folder tree. `rm -rf` over the same connection
/// when the account has a shell; otherwise an SFTP walk. Never follows a
/// symlink into its target.
pub fn delete(server: &SftpServer, path: &str, use_system: bool) -> Option<Result<(), String>> {
    let path = path.trim_end_matches('/').to_string();
    if path.is_empty() || !path.starts_with('/') {
        return Some(Err("Refusing to delete that path.".into()));
    }
    run(server, use_system, move |c| {
        let path = path.clone();
        Box::pin(async move {
            let md = c.sftp.symlink_metadata(path.as_str()).await?;
            if !md.is_dir() {
                return Ok(c.sftp.remove_file(path.as_str()).await?);
            }
            if let Ok((0, _)) = c.exec(&format!("rm -rf -- {}", crate::shell_quote(&path))).await {
                return Ok(());
            }
            delete_tree(c, path).await
        })
    })
}

fn delete_tree(c: &Conn, path: String) -> Fut<'_, Result<(), OpErr>> {
    Box::pin(async move {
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
                c.sftp.remove_file(child.as_str()).await?;
            }
        }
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


/// Download `remote` (a file) to `local`. With `resume`, a shorter `local`
/// is continued from where it stopped.
pub fn download(
    server: &SftpServer,
    remote: &str,
    local: &Path,
    resume: bool,
    prog: &Arc<JobProgress>,
    use_system: bool,
) -> Option<Result<(), String>> {
    let (remote, local) = (remote.to_string(), local.to_path_buf());
    let prog = prog.clone();
    // Set after the first attempt: a reconnect continues the partial file.
    let tried = Arc::new(std::sync::atomic::AtomicBool::new(false));
    run(server, use_system, move |c| {
        let (remote, local, prog, tried) = (remote.clone(), local.clone(), prog.clone(), tried.clone());
        Box::pin(async move {
            let resume = resume || tried.swap(true, Ordering::Relaxed);
            let size = c.sftp.metadata(remote.as_str()).await?.len();
            let have = if resume { std::fs::metadata(&local).map(|m| m.len()).unwrap_or(0) } else { 0 };
            let start = if have <= size { have } else { 0 };
            if let Some(parent) = local.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let mut out = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(start == 0)
                .open(&local)
                .await?;
            out.seek(std::io::SeekFrom::Start(start)).await?;
            let mut src = c.sftp.open(remote.as_str()).await?;
            src.seek(std::io::SeekFrom::Start(start)).await?;
            prog.total.store(size, Ordering::Relaxed);
            prog.done.store(start, Ordering::Relaxed);
            let mut buf = vec![0u8; CHUNK];
            loop {
                checkpoint(&prog).await?;
                let n = src.read(&mut buf).await.map_err(|e| OpErr { msg: e.to_string(), lost: true })?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n]).await?;
                prog.done.fetch_add(n as u64, Ordering::Relaxed);
            }
            out.flush().await?;
            Ok(())
        })
    })
}

/// Upload `local` (file or folder) to the remote path `dest`. With
/// `resume`, files already there in full are skipped and shorter ones
/// continued.
pub fn upload(
    server: &SftpServer,
    local: &Path,
    dest: &str,
    resume: bool,
    prog: &Arc<JobProgress>,
    use_system: bool,
) -> Option<Result<(), String>> {
    // Plan the whole tree first, so the bar knows the total.
    let mut plan: Vec<(PathBuf, String, Option<u64>)> = Vec::new(); // (local, remote, Some(size) = file)
    plan_upload(local, dest.to_string(), &mut plan);
    let total: u64 = plan.iter().filter_map(|p| p.2).sum();
    let prog = prog.clone();
    let plan = Arc::new(plan);
    let base = prog.done.load(Ordering::Relaxed);
    prog.add_total(total);
    // Set after the first attempt: a reconnect continues partial files.
    let tried = Arc::new(std::sync::atomic::AtomicBool::new(false));
    run(server, use_system, move |c| {
        let (plan, prog, tried) = (plan.clone(), prog.clone(), tried.clone());
        Box::pin(async move {
            let resume = resume || tried.swap(true, Ordering::Relaxed);
            prog.done.store(base, Ordering::Relaxed);
            for (local, remote, size) in plan.iter() {
                checkpoint(&prog).await?;
                match size {
                    None => {
                        if !(resume && c.sftp.try_exists(remote.as_str()).await.unwrap_or(false)) {
                            c.sftp.create_dir(remote.as_str()).await?;
                        }
                    }
                    Some(size) => upload_file(c, local, remote, *size, resume, &prog).await?,
                }
            }
            Ok(())
        })
    })
}

fn plan_upload(local: &Path, remote: String, out: &mut Vec<(PathBuf, String, Option<u64>)>) {
    let Ok(md) = std::fs::symlink_metadata(local) else { return };
    if md.is_dir() {
        out.push((local.to_path_buf(), remote.clone(), None));
        let mut kids: Vec<PathBuf> = std::fs::read_dir(local).into_iter().flatten().flatten().map(|e| e.path()).collect();
        kids.sort();
        for k in kids {
            if let Some(name) = k.file_name().map(|n| n.to_string_lossy().into_owned()) {
                plan_upload(&k, join(&remote, &name), out);
            }
        }
    } else if md.is_file() || md.file_type().is_symlink() {
        // A symlink uploads what it points at (like `sftp put`).
        let size = std::fs::metadata(local).map(|m| m.len()).unwrap_or(0);
        out.push((local.to_path_buf(), remote, Some(size)));
    }
}

async fn upload_file(c: &Conn, local: &Path, remote: &str, size: u64, resume: bool, prog: &JobProgress) -> Result<(), OpErr> {
    let have = if resume {
        c.sftp.metadata(remote).await.map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };
    // Writes are pipelined (up to 64 × 32 KiB in flight), so after a drop
    // the remote size can run ahead of the contiguous data: rewrite the last
    // few MiB rather than trust it.
    const REWRITE: u64 = 4 * 1024 * 1024;
    let start = if have <= size { have.saturating_sub(REWRITE) } else { 0 };
    prog.done.fetch_add(start, Ordering::Relaxed);
    let mut src = tokio::fs::File::open(local).await?;
    src.seek(std::io::SeekFrom::Start(start)).await?;
    let flags = if start == 0 {
        OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE
    } else {
        OpenFlags::WRITE
    };
    let mut out = c.sftp.open_with_flags(remote, flags).await?;
    out.seek(std::io::SeekFrom::Start(start)).await.map_err(|e| OpErr { msg: e.to_string(), lost: true })?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        checkpoint(prog).await?;
        let n = src.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).await.map_err(|e| OpErr { msg: e.to_string(), lost: true })?;
        prog.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    out.shutdown().await.map_err(|e| OpErr { msg: e.to_string(), lost: true })?;
    Ok(())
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

    /// Big transfers report progress, pause, cancel, resume after a cancel,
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
        upload(&srv, &src, &remote, false, &prog, false).unwrap().unwrap();
        let (a, b) = watcher.join().unwrap();
        assert_eq!(a, b, "progress moved while paused");
        assert_eq!(prog.done.load(Relaxed), data.len() as u64);
        assert_eq!(prog.total.load(Relaxed), data.len() as u64);

        // Download, cancelled half way: an error, a partial file.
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
        let partial = std::fs::metadata(&dst).unwrap().len();
        assert!(partial > 0 && partial < data.len() as u64, "{partial}");

        // Resume: continues from the partial file and matches exactly.
        let prog = Arc::new(JobProgress::default());
        download(&srv, &remote, &dst, true, &prog, false).unwrap().unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), data, "resumed download differs");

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
            upload(&srv, &src, &remote2, false, &prog, false).unwrap().unwrap();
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
                        tokio::spawn(async move {
                            let mut child = tokio::process::Command::new("/usr/libexec/sftp-server")
                                .stdin(std::process::Stdio::piped())
                                .stdout(std::process::Stdio::piped())
                                .kill_on_drop(true)
                                .spawn()
                                .unwrap();
                            let mut io =
                                tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
                            let mut st = ch.into_stream();
                            let _ = tokio::io::copy_bidirectional(&mut st, &mut io).await;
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
