//! SSH local port forwarding for database connections behind a bastion.
//!
//! [`Tunnel::open`] authenticates to the SSH server, listens on
//! `127.0.0.1:<random>` and forwards every accepted connection to
//! `target_host:target_port` through a `direct-tcpip` channel. Connectors
//! then connect to the local port. The tunnel closes when dropped.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use databrain_connector_core::SshAuth;
use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum TunnelError {
    #[error("SSH connection to {0} failed: {1}")]
    Connect(String, String),
    #[error(
        "SSH host key mismatch for {host}: expected {expected}, got {actual}. The server key changed; if this is expected, clear the saved fingerprint in the connection's SSH settings."
    )]
    HostKeyMismatch { host: String, expected: String, actual: String },
    /// No key is pinned for this server yet: nothing was sent to it (no
    /// credentials). The user checks the fingerprint and trusts it first.
    #[error(
        "The SSH server {host} is not trusted yet. Its host key fingerprint is {fingerprint}: compare it with the server's (ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub) before trusting it."
    )]
    UnknownHostKey { host: String, fingerprint: String },
    #[error("SSH authentication failed for {0}")]
    AuthFailed(String),
    #[error("{0}")]
    Other(String),
}

/// Secret material for SSH auth.
pub enum SshSecret {
    None,
    Password(String),
    KeyPassphrase(String),
}

pub struct TunnelSpec<'a> {
    pub ssh_host: &'a str,
    pub ssh_port: u16,
    pub user: &'a str,
    pub auth: &'a SshAuth,
    pub secret: SshSecret,
    /// Expected `SHA256:...` fingerprint; `None` stops before authenticating
    /// with [`TunnelError::UnknownHostKey`] (no key is trusted unseen).
    pub expected_fingerprint: Option<&'a str>,
    pub target_host: &'a str,
    pub target_port: u16,
}

struct Verifier {
    expected: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Verifier {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let fp = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256).to_string(),
            PublicKeyOrCertificate::Certificate(c) => c.public_key().fingerprint(HashAlg::Sha256).to_string(),
        };
        *self.seen.lock().expect("poisoned") = Some(fp.clone());
        // Unknown key: refused before any credential is sent.
        Ok(self.expected.as_deref() == Some(fp.as_str()))
    }
}

pub struct Tunnel {
    local_port: u16,
    fingerprint: String,
    cancel: CancellationToken,
    /// Why the SSH server last refused to connect to the target.
    forward_error: Arc<Mutex<Option<String>>>,
    _session: Arc<Handle<Verifier>>,
}

/// Wait after a failed accept (out of file descriptors…) before the next:
/// trying again at once would spin a core until the cause goes away.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

impl Tunnel {
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Server host key fingerprint (to pin on first use).
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Why the SSH server last couldn't connect to the target (`db:5432`
    /// refused, unknown host, forwarding not allowed), if it couldn't. The
    /// local socket is closed then, so a driver only sees the connection
    /// end: its error says nothing of the tunnel without this.
    pub fn forward_error(&self) -> Option<String> {
        self.forward_error.lock().expect("poisoned").clone()
    }

    pub async fn open(spec: TunnelSpec<'_>) -> Result<Tunnel, TunnelError> {
        let addr = format!("{}:{}", spec.ssh_host, spec.ssh_port);
        let config = Arc::new(client::Config { inactivity_timeout: None, keepalive_interval: Some(Duration::from_secs(30)), ..Default::default() });
        let seen = Arc::new(Mutex::new(None));
        let handler = Verifier { expected: spec.expected_fingerprint.map(str::to_string), seen: seen.clone() };
        let connect = client::connect(config, (spec.ssh_host, spec.ssh_port), handler);
        let mut session = match tokio::time::timeout(Duration::from_secs(20), connect).await {
            Err(_) => return Err(TunnelError::Connect(addr, "timed out".into())),
            Ok(Err(e)) => {
                let actual = seen.lock().expect("poisoned").clone();
                match (spec.expected_fingerprint, actual) {
                    (Some(expected), Some(actual)) if expected != actual => {
                        return Err(TunnelError::HostKeyMismatch { host: addr, expected: expected.into(), actual });
                    }
                    (None, Some(fingerprint)) => return Err(TunnelError::UnknownHostKey { host: addr, fingerprint }),
                    _ => {}
                }
                return Err(TunnelError::Connect(addr, e.to_string()));
            }
            Ok(Ok(s)) => s,
        };
        let fingerprint = seen.lock().expect("poisoned").clone().unwrap_or_default();

        let ok = match (spec.auth, &spec.secret) {
            (SshAuth::Password, SshSecret::Password(p)) => {
                session.authenticate_password(spec.user, p.clone()).await.map_err(|e| TunnelError::Other(e.to_string()))?.success()
            }
            (SshAuth::Password, _) => {
                return Err(TunnelError::Other("SSH password is not set".into()));
            }
            (SshAuth::Key { path }, secret) => {
                let pass = match secret {
                    SshSecret::KeyPassphrase(p) if !p.is_empty() => Some(p.as_str()),
                    _ => None,
                };
                let path = expand_home(path);
                let key = russh::keys::load_secret_key(&path, pass).map_err(|e| TunnelError::Other(format!("cannot load SSH key {path}: {e}")))?;
                let hash = session.best_supported_rsa_hash().await.map_err(|e| TunnelError::Other(e.to_string()))?.flatten();
                session
                    .authenticate_publickey(spec.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                    .await
                    .map_err(|e| TunnelError::Other(e.to_string()))?
                    .success()
            }
            (SshAuth::Agent, _) => agent_auth(&mut session, spec.user).await?,
        };
        if !ok {
            return Err(TunnelError::AuthFailed(format!("{}@{}", spec.user, addr)));
        }

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| TunnelError::Other(format!("cannot open local tunnel port: {e}")))?;
        let local_port = listener.local_addr().map_err(|e| TunnelError::Other(e.to_string()))?.port();
        let session = Arc::new(session);
        let cancel = CancellationToken::new();
        let forward_error = Arc::new(Mutex::new(None));
        let (target_host, target_port) = (spec.target_host.to_string(), spec.target_port);
        let (s, c, errors) = (session.clone(), cancel.clone(), forward_error.clone());
        let via = addr.clone();
        // Dropped (closed) when the loop ends, at the tunnel's drop.
        let listener = Arc::new(listener);
        tokio::spawn(accept_loop(
            move || {
                let l = listener.clone();
                async move { l.accept().await }
            },
            cancel.clone(),
            move |mut sock: tokio::net::TcpStream, peer: std::net::SocketAddr| {
                let s = s.clone();
                let (h, p) = (target_host.clone(), target_port);
                let (c, errors, via) = (c.clone(), errors.clone(), via.clone());
                tokio::spawn(async move {
                    let ch = match s.channel_open_direct_tcpip(h.clone(), p as u32, peer.ip().to_string(), peer.port() as u32).await {
                        Ok(ch) => ch,
                        Err(e) => {
                            // The socket is closed: the driver's error will
                            // only say the connection ended. Kept for it.
                            *errors.lock().expect("poisoned") = Some(format!("the SSH server {via} couldn't connect to {h}:{p} ({e})"));
                            return;
                        }
                    };
                    let mut stream = ch.into_stream();
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut sock, &mut stream) => {}
                        _ = c.cancelled() => {}
                    }
                });
            },
        ));
        Ok(Tunnel { local_port, fingerprint, cancel, forward_error, _session: session })
    }
}

/// Accept connections (`accept`) and hand each to `forward` until `cancel`;
/// after a failed accept, wait [`ACCEPT_BACKOFF`] (or the cancel) first.
async fn accept_loop<S, A, Fut>(mut accept: A, cancel: CancellationToken, mut forward: impl FnMut(S, std::net::SocketAddr))
where
    A: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::io::Result<(S, std::net::SocketAddr)>>,
{
    loop {
        let r = tokio::select! {
            r = accept() => r,
            _ = cancel.cancelled() => return,
        };
        match r {
            Ok((sock, peer)) => forward(sock, peer),
            Err(_) => tokio::select! {
                _ = tokio::time::sleep(ACCEPT_BACKOFF) => {}
                _ = cancel.cancelled() => return,
            },
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

type DynAgent = russh::keys::agent::client::AgentClient<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin + 'static>>;

/// The running SSH agent: `SSH_AUTH_SOCK` on macOS/Linux; on Windows the
/// OpenSSH agent's pipe (or `SSH_AUTH_SOCK` when set to a pipe), then Pageant.
async fn connect_agent() -> Result<DynAgent, TunnelError> {
    let unavailable = |e: &dyn std::fmt::Display| TunnelError::Other(format!("SSH agent not available: {e}"));
    #[cfg(unix)]
    {
        let a = russh::keys::agent::client::AgentClient::connect_env().await.map_err(|e| unavailable(&e))?;
        Ok(a.dynamic())
    }
    #[cfg(windows)]
    {
        use russh::keys::agent::client::AgentClient;
        let pipe = std::env::var("SSH_AUTH_SOCK").ok().filter(|p| p.starts_with(r"\\")).unwrap_or_else(|| r"\\.\pipe\openssh-ssh-agent".to_string());
        match AgentClient::connect_named_pipe(&pipe).await {
            Ok(a) => Ok(a.dynamic()),
            Err(pipe_err) => match AgentClient::connect_pageant().await {
                Ok(a) => Ok(a.dynamic()),
                Err(_) => Err(unavailable(&format!("{pipe_err} (and Pageant is not running)"))),
            },
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(unavailable(&"not supported on this system"))
    }
}

async fn agent_auth(session: &mut Handle<Verifier>, user: &str) -> Result<bool, TunnelError> {
    let mut agent = connect_agent().await?;
    let ids = agent.request_identities().await.map_err(|e| TunnelError::Other(e.to_string()))?;
    let hash = session.best_supported_rsa_hash().await.map_err(|e| TunnelError::Other(e.to_string()))?.flatten();
    for id in ids {
        let key = id.public_key().into_owned();
        if let Ok(r) = session.authenticate_publickey_with(user, key, hash, &mut agent).await
            && r.success()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn expand_home(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return format!("{}/{rest}", home.to_string_lossy());
    }
    p.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_home() {
        // Windows has no HOME: the profile folder is used.
        let h = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
        assert_eq!(expand_home("~/.ssh/id_ed25519"), format!("{h}/.ssh/id_ed25519"));
        assert_eq!(expand_home("/abs"), "/abs");
    }

    /// In-process SSH server: password auth (alice / pw), public-key auth
    /// (the key in `key`) and direct-tcpip forwarding, refused (as sshd
    /// does) when it can't connect to the target.
    mod server {
        use russh::Channel;
        use russh::keys::PublicKey;
        use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session, VerifiedPublicKey};

        #[derive(Clone, Default)]
        pub struct Srv {
            pub key: Option<PublicKey>,
        }

        impl server::Server for Srv {
            type Handler = Srv;
            fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Srv {
                self.clone()
            }
        }

        impl server::Handler for Srv {
            type Error = russh::Error;

            async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
                Ok(if user == "alice" && password == "pw" { Auth::Accept } else { Auth::reject() })
            }

            async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
                let ok = user == "alice" && self.key.as_ref().is_some_and(|k| k.key_data() == key.public_key.key_data());
                Ok(if ok { Auth::Accept } else { Auth::reject() })
            }

            #[allow(clippy::too_many_arguments)]
            async fn channel_open_direct_tcpip(
                &mut self,
                channel: Channel<Msg>,
                host: &str,
                port: u32,
                _oa: &str,
                _op: u32,
                reply: ChannelOpenHandle,
                _s: &mut Session,
            ) -> Result<(), Self::Error> {
                let addr = format!("{host}:{port}");
                tokio::spawn(async move {
                    match tokio::net::TcpStream::connect(addr).await {
                        Ok(mut tcp) => {
                            reply.accept().await;
                            let mut ch = channel.into_stream();
                            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut ch).await;
                        }
                        Err(_) => reply.reject(russh::ChannelOpenFailure::ConnectFailed).await,
                    }
                });
                Ok(())
            }
        }
    }

    /// An SSH server (`srv`) on a random port, and its host key's fingerprint.
    async fn ssh_server(srv: server::Srv) -> (u16, String) {
        let key = russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
        let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let cfg = Arc::new(russh::server::Config { keys: vec![key], ..Default::default() });
        let ssh = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = ssh.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((sock, _)) = ssh.accept().await {
                let (cfg, srv) = (cfg.clone(), srv.clone());
                tokio::spawn(async move {
                    if let Ok(s) = russh::server::run_stream(cfg, sock, srv).await {
                        let _ = s.await;
                    }
                });
            }
        });
        (port, fp)
    }

    /// A TCP echo server (the "database").
    async fn echo_server() -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = echo.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    while let Ok(n) = s.read(&mut buf).await {
                        if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        port
    }

    fn spec<'a>(ssh_port: u16, fp: &'a str, auth: &'a SshAuth, secret: SshSecret, target_port: u16) -> TunnelSpec<'a> {
        TunnelSpec { ssh_host: "127.0.0.1", ssh_port, user: "alice", auth, secret, expected_fingerprint: Some(fp), target_host: "127.0.0.1", target_port }
    }

    async fn echoes(port: u16) -> bool {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let Ok(mut c) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else { return false };
        let mut buf = [0u8; 4];
        c.write_all(b"ping").await.is_ok() && c.read_exact(&mut buf).await.is_ok() && &buf == b"ping"
    }

    /// Key sign-in: a key file without a passphrase, one with (the right
    /// passphrase opens it), a wrong passphrase or none for an encrypted
    /// key (refused, naming the file and never the passphrase), and a key
    /// the server doesn't know (authentication failed).
    #[tokio::test]
    async fn key_sign_in_with_and_without_a_passphrase() {
        use russh::keys::ssh_key::LineEnding;
        let key = russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
        let (port, fp) = ssh_server(server::Srv { key: Some(key.public_key().clone()) }).await;
        let target = echo_server().await;
        let dir = std::env::temp_dir().join(format!("databrain-ssh-{}-{port}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("plain");
        std::fs::write(&plain, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        let locked = dir.join("locked");
        let enc = key.encrypt(&mut rand::rng(), "Pass-SECRET-1").unwrap();
        std::fs::write(&locked, enc.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        let other = dir.join("other");
        let stranger = russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
        std::fs::write(&other, stranger.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        let auth = |p: &std::path::Path| SshAuth::Key { path: p.to_string_lossy().into_owned() };

        let a = auth(&plain);
        let t = Tunnel::open(spec(port, &fp, &a, SshSecret::None, target)).await.unwrap();
        assert!(echoes(t.local_port()).await);
        // An empty passphrase is none.
        assert!(Tunnel::open(spec(port, &fp, &a, SshSecret::KeyPassphrase(String::new()), target)).await.is_ok());

        let a = auth(&locked);
        let t = Tunnel::open(spec(port, &fp, &a, SshSecret::KeyPassphrase("Pass-SECRET-1".into()), target)).await.unwrap();
        assert!(echoes(t.local_port()).await);
        for wrong in [SshSecret::KeyPassphrase("Wrong-SECRET-2".into()), SshSecret::None] {
            let e = Tunnel::open(spec(port, &fp, &a, wrong, target)).await.err().expect("refused").to_string();
            assert!(e.contains("cannot load SSH key") && e.contains("locked"), "{e}");
            assert!(!e.contains("SECRET"), "{e}");
        }
        let a = auth(&other);
        assert!(matches!(Tunnel::open(spec(port, &fp, &a, SshSecret::None, target)).await, Err(TunnelError::AuthFailed(_))));
        let a = auth(&dir.join("missing"));
        let e = Tunnel::open(spec(port, &fp, &a, SshSecret::None, target)).await.err().expect("refused").to_string();
        assert!(e.contains("cannot load SSH key") && e.contains("missing"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Password sign-in needs a password: a key passphrase (or nothing) in
    /// its place is "not set", before anything is sent; a wrong password's
    /// error doesn't carry it.
    #[tokio::test]
    async fn a_password_sign_in_needs_the_password() {
        let (port, fp) = ssh_server(server::Srv::default()).await;
        for secret in [SshSecret::KeyPassphrase("pw".into()), SshSecret::None] {
            let e = Tunnel::open(spec(port, &fp, &SshAuth::Password, secret, 1)).await.err().expect("refused").to_string();
            assert_eq!(e, "SSH password is not set");
        }
        let e = Tunnel::open(spec(port, &fp, &SshAuth::Password, SshSecret::Password("Wrong-SECRET-3".into()), 1)).await.err().expect("refused");
        assert!(matches!(e, TunnelError::AuthFailed(_)) && !e.to_string().contains("SECRET"), "{e}");
    }

    /// Dropping the tunnel closes its port and ends the connections it
    /// forwards (the database sees them end too).
    #[tokio::test]
    async fn drop_closes_the_port_and_the_forwarded_connections() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (port, fp) = ssh_server(server::Srv::default()).await;
        let target = echo_server().await;
        let t = Tunnel::open(spec(port, &fp, &SshAuth::Password, SshSecret::Password("pw".into()), target)).await.unwrap();
        let local = t.local_port();
        let mut open = tokio::net::TcpStream::connect(("127.0.0.1", local)).await.unwrap();
        open.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        open.read_exact(&mut buf).await.unwrap();
        drop(t);
        let n = tokio::time::timeout(Duration::from_secs(5), open.read(&mut buf)).await.expect("the forwarded connection ended");
        assert!(matches!(n, Ok(0) | Err(_)), "{n:?}");
        let mut refused = false;
        for _ in 0..50 {
            if tokio::net::TcpStream::connect(("127.0.0.1", local)).await.is_err() {
                refused = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(refused, "the local port still accepts");
    }

    /// A target the SSH server can't reach: the local connection is closed
    /// (the driver sees it end) and the tunnel says why, for the error the
    /// user gets; a reachable one leaves nothing to say.
    #[tokio::test]
    async fn a_target_the_server_cant_reach_is_reported() {
        use tokio::io::AsyncReadExt;
        let (port, fp) = ssh_server(server::Srv::default()).await;
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let t = Tunnel::open(spec(port, &fp, &SshAuth::Password, SshSecret::Password("pw".into()), closed)).await.unwrap();
        assert_eq!(t.forward_error(), None);
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", t.local_port())).await.unwrap();
        let mut buf = [0u8; 1];
        let n = tokio::time::timeout(Duration::from_secs(5), c.read(&mut buf)).await.expect("closed");
        assert!(matches!(n, Ok(0) | Err(_)));
        let e = t.forward_error().expect("the reason is kept");
        assert!(e.contains(&format!("127.0.0.1:{port}")) && e.contains(&format!("127.0.0.1:{closed}")) && e.contains("ConnectFailed"), "{e}");

        let target = echo_server().await;
        let t = Tunnel::open(spec(port, &fp, &SshAuth::Password, SshSecret::Password("pw".into()), target)).await.unwrap();
        assert!(echoes(t.local_port()).await);
        assert_eq!(t.forward_error(), None);
    }

    /// A host certificate is pinned by its host key (the CA's key is not
    /// what is trusted); a plain key by its own.
    #[tokio::test]
    async fn certificate_host_keys_are_pinned_by_the_host_key() {
        use client::Handler;
        use russh::keys::ssh_key::certificate::{Builder, CertType};
        let host = russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
        let ca = russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
        let mut b = Builder::new(vec![7u8; 16], host.public_key().key_data().clone(), 0, u64::MAX).unwrap();
        b.cert_type(CertType::Host).unwrap().key_id("db-bastion").unwrap().valid_principal("bastion").unwrap();
        let cert = b.sign(&ca).unwrap();
        let host_fp = host.public_key().fingerprint(HashAlg::Sha256).to_string();
        let ca_fp = ca.public_key().fingerprint(HashAlg::Sha256).to_string();
        let check = |expected: Option<&str>, key: PublicKeyOrCertificate| {
            let seen = Arc::new(Mutex::new(None));
            let mut v = Verifier { expected: expected.map(str::to_string), seen: seen.clone() };
            async move {
                let ok = v.check_server_key(&key).await.unwrap();
                let seen = seen.lock().unwrap().clone();
                (ok, seen)
            }
        };
        assert_eq!(check(Some(&host_fp), PublicKeyOrCertificate::Certificate(cert.clone())).await, (true, Some(host_fp.clone())));
        assert_eq!(check(Some(&ca_fp), PublicKeyOrCertificate::Certificate(cert.clone())).await, (false, Some(host_fp.clone())));
        assert_eq!(check(None, PublicKeyOrCertificate::Certificate(cert)).await, (false, Some(host_fp.clone())), "unseen: refused, fingerprint shown");
        let plain = PublicKeyOrCertificate::PublicKey { key: host.public_key().clone(), hash_alg: None };
        assert_eq!(check(Some(&host_fp), plain).await, (true, Some(host_fp)));
    }

    /// A failed accept (out of file descriptors) is tried again after a
    /// pause, not at once in a loop that spins a core; connections after it
    /// are forwarded, and the cancel ends the loop.
    #[tokio::test]
    async fn accept_errors_back_off_and_recover() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let tries = Arc::new(AtomicUsize::new(0));
        let forwarded = Arc::new(AtomicUsize::new(0));
        let cancel = CancellationToken::new();
        let t = tries.clone();
        let f = forwarded.clone();
        let peer: std::net::SocketAddr = "127.0.0.1:9".parse().unwrap();
        let task = tokio::spawn(accept_loop(
            move || {
                let n = t.fetch_add(1, Ordering::SeqCst);
                async move {
                    match n {
                        0..4 => Err(std::io::Error::other("Too many open files")),
                        4 => Ok(((), peer)),
                        _ => std::future::pending().await,
                    }
                }
            },
            cancel.clone(),
            move |(), _| {
                f.fetch_add(1, Ordering::SeqCst);
            },
        ));
        tokio::time::sleep(ACCEPT_BACKOFF * 4 + Duration::from_millis(150)).await;
        assert_eq!(tries.load(Ordering::SeqCst), 6, "4 failures, 1 connection, then waiting");
        assert_eq!(forwarded.load(Ordering::SeqCst), 1);
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), task).await.expect("the cancel ends it").unwrap();

        // Failing without end: a few tries a second, not millions.
        let tries = Arc::new(AtomicUsize::new(0));
        let cancel = CancellationToken::new();
        let t = tries.clone();
        let task = tokio::spawn(accept_loop(
            move || {
                t.fetch_add(1, Ordering::SeqCst);
                async { Err::<((), std::net::SocketAddr), _>(std::io::Error::other("Too many open files")) }
            },
            cancel.clone(),
            |(), _| {},
        ));
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
        task.await.unwrap();
        let n = tries.load(Ordering::SeqCst);
        assert!((2..=10).contains(&n), "{n} accepts in 300 ms");
    }

    #[tokio::test]
    async fn tunnel_end_to_end_with_host_key_pinning() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let echo_port = echo_server().await;
        let (ssh_port, expected_fp) = ssh_server(server::Srv::default()).await;

        let open = |fp: Option<String>, pw: &str| {
            let pw = pw.to_string();
            async move {
                Tunnel::open(TunnelSpec {
                    ssh_host: "127.0.0.1",
                    ssh_port,
                    user: "alice",
                    auth: &SshAuth::Password,
                    secret: SshSecret::Password(pw),
                    expected_fingerprint: fp.as_deref(),
                    target_host: "127.0.0.1",
                    target_port: echo_port,
                })
                .await
            }
        };

        // Unknown server: refused before authenticating, with its fingerprint to check.
        match open(None, "pw").await {
            Err(TunnelError::UnknownHostKey { fingerprint, host }) => {
                assert_eq!(fingerprint, expected_fp);
                assert_eq!(host, format!("127.0.0.1:{ssh_port}"));
            }
            other => panic!("{:?}", other.map(|t| t.fingerprint().to_string())),
        }
        let t = open(Some(expected_fp.clone()), "pw").await.unwrap();
        assert_eq!(t.fingerprint(), expected_fp);
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", t.local_port())).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        c.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");

        assert!(open(Some(expected_fp.clone()), "pw").await.is_ok());
        assert!(matches!(open(Some("SHA256:wrong".into()), "pw").await, Err(TunnelError::HostKeyMismatch { .. })));
        assert!(matches!(open(Some(expected_fp.clone()), "bad").await, Err(TunnelError::AuthFailed(_))));
    }

    #[tokio::test]
    async fn unreachable_host_fails_fast() {
        let spec = TunnelSpec {
            ssh_host: "127.0.0.1",
            ssh_port: 1,
            user: "u",
            auth: &SshAuth::Password,
            secret: SshSecret::Password("x".into()),
            expected_fingerprint: None,
            target_host: "db",
            target_port: 5432,
        };
        assert!(matches!(Tunnel::open(spec).await, Err(TunnelError::Connect(..))));
    }

    /// Live test: DATABRAIN_SSH_HOST, _USER, _PASSWORD; forwards to the SSH port itself.
    #[ignore = "live: needs DATABRAIN_SSH_HOST (cargo test -- --ignored)"]
    #[tokio::test]
    async fn live_tunnel() {
        let (Ok(host), Ok(user), Ok(pw)) = (std::env::var("DATABRAIN_SSH_HOST"), std::env::var("DATABRAIN_SSH_USER"), std::env::var("DATABRAIN_SSH_PASSWORD"))
        else {
            panic!("live test: DATABRAIN_SSH_* not set (run with --ignored)");
        };
        let spec = |fp: Option<String>| {
            let (host, user, pw) = (host.clone(), user.clone(), pw.clone());
            async move {
                Tunnel::open(TunnelSpec {
                    ssh_host: &host,
                    ssh_port: 22,
                    user: &user,
                    auth: &SshAuth::Password,
                    secret: SshSecret::Password(pw),
                    expected_fingerprint: fp.as_deref(),
                    target_host: "127.0.0.1",
                    target_port: 22,
                })
                .await
            }
        };
        let Err(TunnelError::UnknownHostKey { fingerprint, .. }) = spec(None).await else { panic!("an unknown key is refused first") };
        let t = spec(Some(fingerprint)).await.unwrap();
        use tokio::io::AsyncReadExt;
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", t.local_port())).await.unwrap();
        let mut buf = [0u8; 4];
        s.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"SSH-");
    }
}
