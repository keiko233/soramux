//! Remote SSH peer bootstrap, mobile QR pairing, and VAPID Web Push subscriptions (ADR 0021).

#[path = "web_push_crypto.rs"]
mod web_push_crypto;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aws_lc_rs::rand::fill as csprng_fill;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::{EnumValue, MessageField};
use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use soramux_core::ids::ClusterId;
use soramux_core::proto::{
    BootstrapSshPeerRequest, ClusterRef, CreateMobilePairingInviteRequest, Empty,
    ListPairedDevicesResponse, MobilePairingInvite, PairedDevice, PeerNode, RegisterPeerRequest,
    RegisterPushSubscriptionRequest, RevokePairedDeviceRequest, SshPeerMode,
    UnregisterPushSubscriptionRequest, VapidPublicKeyResponse,
};
use soramux_core::storage::ClusterStore as _;
use soramux_transport::PeerPublicKey;
use tokio::process::Command;
use tokio::task::JoinHandle;

use crate::actors::peer::PeerRegistryMsg;
use crate::context::{call, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::cluster::ClusterRpc;
use crate::rpc::{Caller, rpc};

use self::web_push_crypto::{VapidIdentity, extract_push_origin, validate_subscriber_keys};

/// Default one-time mobile QR pairing link TTL (5 minutes).
const DEFAULT_PAIRING_INVITE_TTL_SECS: u32 = 300;
/// Maximum allowed one-time mobile QR pairing link TTL (15 minutes, ADR 0021).
const MAX_PAIRING_INVITE_TTL_SECS: u32 = 900;
/// Maximum device label length in Unicode scalar values.
const MAX_DEVICE_LABEL_CHARS: usize = 128;
/// Deadline for probing a remote SSH host (`soramuxd --version` + `soramux --json cluster info`).
const SSH_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// Deadline for an `ssh -N -L` local UDS forwarder to bind its local socket.
const SSH_TUNNEL_READY_TIMEOUT: Duration = Duration::from_secs(5);
/// Deadline for outbound direct-mTLS `PeerRegistryMsg::Pair` ceremony.
const DIRECT_PAIR_TIMEOUT: Duration = Duration::from_secs(60);

/// Managed background `ssh -N -L` tunnel supervision tasks keyed by `<daemon_ns>:<cluster_id>`.
static ACTIVE_SSH_TUNNELS: LazyLock<Mutex<HashMap<String, JoinHandle<()>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, PartialEq, Eq)]
struct ValidatedSshTarget {
    destination: String,
    host: String,
    port: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct RemoteProbePayload {
    version: String,
    socket_path: String,
    #[serde(default)]
    cluster_id: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    os: String,
    #[serde(default)]
    arch: String,
    #[serde(default)]
    ed25519_pubkey: String,
    #[serde(default)]
    peer_endpoint_url: String,
}

/// Normalizes and clamps `CreateMobilePairingInviteRequest.ttl_seconds` (`0 => 300`, max `900`).
fn clamp_invite_ttl_secs(raw_ttl_seconds: u32) -> u32 {
    if raw_ttl_seconds == 0 {
        DEFAULT_PAIRING_INVITE_TTL_SECS
    } else {
        raw_ttl_seconds.min(MAX_PAIRING_INVITE_TTL_SECS)
    }
}

/// Validates an SSH destination (`[user@]host`) and optional port, strictly rejecting leading `-`
/// flags, whitespace, control characters, and shell metacharacters so user input can never inject
/// OpenSSH command-line options (`-oProxyCommand=...`).
fn validate_ssh_target(raw_destination: &str, raw_port: u32) -> DaemonResult<ValidatedSshTarget> {
    let destination = raw_destination.trim();
    if destination.is_empty() {
        return Err(DaemonError::invalid("ssh_destination must not be empty"));
    }
    if destination.len() > 255 {
        return Err(DaemonError::invalid(
            "ssh_destination exceeds 255 characters",
        ));
    }
    if destination.starts_with('-') {
        return Err(DaemonError::invalid(
            "ssh_destination must not start with `-` (SSH option injection rejected)",
        ));
    }
    if destination
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(DaemonError::invalid(
            "ssh_destination must not contain whitespace or control characters",
        ));
    }

    let host_part = if let Some((user, host)) = destination.split_once('@') {
        if user.is_empty() || user.starts_with('-') {
            return Err(DaemonError::invalid(
                "SSH username in ssh_destination is empty or starts with `-`",
            ));
        }
        if !user
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        {
            return Err(DaemonError::invalid(
                "SSH username contains unsupported characters",
            ));
        }
        host
    } else {
        destination
    };

    if host_part.is_empty() || host_part.starts_with('-') {
        return Err(DaemonError::invalid(
            "SSH host in ssh_destination is empty or starts with `-`",
        ));
    }

    if let Some(ipv6_inner) = host_part
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
    {
        if ipv6_inner.is_empty()
            || !ipv6_inner
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() || matches!(ch, ':' | '.' | '%'))
        {
            return Err(DaemonError::invalid(
                "bracketed IPv6 literal in ssh_destination is malformed",
            ));
        }
    } else if !host_part
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(DaemonError::invalid(
            "SSH host contains unsupported characters",
        ));
    }

    let port = if raw_port == 0 {
        None
    } else {
        let p = u16::try_from(raw_port).map_err(|_| {
            DaemonError::invalid("ssh_port must be in 1..=65535 (or 0 for default)")
        })?;
        Some(p)
    };

    Ok(ValidatedSshTarget {
        destination: destination.to_owned(),
        host: host_part.to_owned(),
        port,
    })
}

/// Resolves the effective [`SshPeerMode`] per ADR 0021 (`UNSPECIFIED` chooses `DIRECT_MTLS` when
/// `remote_peer_listen_addr` is non-empty, otherwise zero-port `SSH_TUNNEL`).
fn resolve_ssh_peer_mode(
    mode: EnumValue<SshPeerMode>,
    remote_peer_listen_addr: &str,
) -> DaemonResult<SshPeerMode> {
    match mode {
        EnumValue::Known(SshPeerMode::SSH_PEER_MODE_UNSPECIFIED) => {
            if remote_peer_listen_addr.trim().is_empty() {
                Ok(SshPeerMode::SSH_PEER_MODE_SSH_TUNNEL)
            } else {
                Ok(SshPeerMode::SSH_PEER_MODE_DIRECT_MTLS)
            }
        }
        EnumValue::Known(explicit) => Ok(explicit),
        EnumValue::Unknown(raw) => Err(DaemonError::invalid(format!(
            "unknown SshPeerMode value {raw}"
        ))),
    }
}

/// POSIX `sh` snippet executed on the remote host over SSH to probe `soramuxd --version`,
/// optionally bootstrap via `install.sh` when `install_if_missing` is requested, and emit remote
/// cluster metadata + runtime socket path as a single JSON line.
fn remote_probe_script(install_if_missing: bool) -> &'static str {
    if install_if_missing {
        concat!(
            "set -eu; ",
            "export PATH=\"$HOME/.local/bin:$HOME/.local/share/soramux/bin:$PATH\"; ",
            "if ! command -v soramuxd >/dev/null 2>&1; then ",
            "curl -fsSL https://raw.githubusercontent.com/keiko233/soramux/main/scripts/install.sh | sh >/dev/null; ",
            "fi; ",
            "VER=$(soramuxd --version | head -n 1); ",
            "SOCK=\"${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/soramux.sock\"; ",
            "if command -v soramux >/dev/null 2>&1 && INFO=$(soramux --json cluster info 2>/dev/null); then ",
            "printf '{\"probe_version\":\"%s\",\"probe_socket\":\"%s\",\"info\":%s}\\n' \"$VER\" \"$SOCK\" \"$INFO\"; ",
            "else ",
            "OS=$(uname -s | tr '[:upper:]' '[:lower:]'); ARCH=$(uname -m); ",
            "printf '{\"probe_version\":\"%s\",\"probe_socket\":\"%s\",\"os\":\"%s\",\"arch\":\"%s\"}\\n' \"$VER\" \"$SOCK\" \"$OS\" \"$ARCH\"; ",
            "fi"
        )
    } else {
        concat!(
            "set -eu; ",
            "export PATH=\"$HOME/.local/bin:$HOME/.local/share/soramux/bin:$PATH\"; ",
            "VER=$(soramuxd --version | head -n 1); ",
            "SOCK=\"${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/soramux.sock\"; ",
            "if command -v soramux >/dev/null 2>&1 && INFO=$(soramux --json cluster info 2>/dev/null); then ",
            "printf '{\"probe_version\":\"%s\",\"probe_socket\":\"%s\",\"info\":%s}\\n' \"$VER\" \"$SOCK\" \"$INFO\"; ",
            "else ",
            "OS=$(uname -s | tr '[:upper:]' '[:lower:]'); ARCH=$(uname -m); ",
            "printf '{\"probe_version\":\"%s\",\"probe_socket\":\"%s\",\"os\":\"%s\",\"arch\":\"%s\"}\\n' \"$VER\" \"$SOCK\" \"$OS\" \"$ARCH\"; ",
            "fi"
        )
    }
}

/// Builds deterministic OpenSSH CLI arguments for the non-interactive remote probe.
fn build_ssh_probe_args(target: &ValidatedSshTarget, install_if_missing: bool) -> Vec<String> {
    let mut args = vec![
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ConnectTimeout=15".to_owned(),
    ];
    if let Some(port) = target.port {
        args.push("-p".to_owned());
        args.push(port.to_string());
    }
    args.push("--".to_owned());
    args.push(target.destination.clone());
    args.push(remote_probe_script(install_if_missing).to_owned());
    args
}

/// Builds deterministic OpenSSH CLI arguments for zero-port local-UDS-to-remote-UDS forwarding
/// (`ssh -N -L <local_sock>:<remote_sock> -- <destination>`).
fn build_ssh_tunnel_args(
    target: &ValidatedSshTarget,
    local_socket: &Path,
    remote_socket: &str,
) -> DaemonResult<Vec<String>> {
    let remote_trimmed = remote_socket.trim();
    if remote_trimmed.is_empty()
        || !remote_trimmed.starts_with('/')
        || remote_trimmed.contains(':')
        || remote_trimmed.chars().any(char::is_control)
    {
        return Err(DaemonError::invalid(
            "remote Unix domain socket path is invalid for SSH socket forwarding",
        ));
    }
    let local_str = local_socket
        .to_str()
        .ok_or_else(|| DaemonError::Internal("local tunnel socket path is not UTF-8".into()))?;
    if local_str.contains(':') {
        return Err(DaemonError::Internal(
            "local tunnel socket path must not contain `:`".into(),
        ));
    }

    let mut args = vec![
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ExitOnForwardFailure=yes".to_owned(),
        "-o".to_owned(),
        "StreamLocalBindUnlink=yes".to_owned(),
        "-o".to_owned(),
        "ServerAliveInterval=15".to_owned(),
        "-o".to_owned(),
        "ServerAliveCountMax=3".to_owned(),
    ];
    if let Some(port) = target.port {
        args.push("-p".to_owned());
        args.push(port.to_string());
    }
    args.push("-N".to_owned());
    args.push("-L".to_owned());
    args.push(format!("{local_str}:{remote_trimmed}"));
    args.push("--".to_owned());
    args.push(target.destination.clone());
    Ok(args)
}

fn parse_probe_stdout(stdout: &str) -> DaemonResult<RemoteProbePayload> {
    let line = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with('{'))
        .ok_or_else(|| {
            DaemonError::unavailable("remote SSH probe returned no structured soramuxd metadata")
        })?;
    let raw: serde_json::Value = serde_json::from_str(line).map_err(|e| {
        DaemonError::unavailable(format!("failed to parse remote SSH probe JSON: {e}"))
    })?;

    let version = raw["probe_version"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if version.is_empty() {
        return Err(DaemonError::precondition(
            "remote `soramuxd --version` reported an empty version string",
        ));
    }
    let socket_path = raw["probe_socket"]
        .as_str()
        .unwrap_or("/tmp/soramux.sock")
        .trim()
        .to_owned();

    let info = &raw["info"];
    let self_obj = &info["self"];
    let cluster_id = self_obj["clusterId"]
        .as_str()
        .or_else(|| self_obj["cluster_id"].as_str())
        .unwrap_or_default()
        .to_owned();
    let display_name = self_obj["displayName"]
        .as_str()
        .or_else(|| self_obj["display_name"].as_str())
        .unwrap_or_default()
        .to_owned();
    let os = self_obj["os"]
        .as_str()
        .or_else(|| raw["os"].as_str())
        .unwrap_or_default()
        .to_owned();
    let arch = self_obj["arch"]
        .as_str()
        .or_else(|| raw["arch"].as_str())
        .unwrap_or_default()
        .to_owned();
    let ed25519_pubkey = info["ed25519Pubkey"]
        .as_str()
        .or_else(|| info["ed25519_pubkey"].as_str())
        .unwrap_or_default()
        .to_owned();
    let peer_endpoint_url = info["peerEndpointUrl"]
        .as_str()
        .or_else(|| info["peer_endpoint_url"].as_str())
        .unwrap_or_default()
        .to_owned();

    Ok(RemoteProbePayload {
        version,
        socket_path,
        cluster_id,
        display_name,
        os,
        arch,
        ed25519_pubkey,
        peer_endpoint_url,
    })
}

fn sanitize_host_cluster_slug(host: &str) -> String {
    let mut slug = String::from("ssh-");
    for ch in host.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            slug.push(ch);
        } else if ch == ':' {
            slug.push('-');
        }
    }
    if slug == "ssh-" {
        slug.push_str("peer");
    }
    slug
}

fn hex_encode_prefix(bytes: &[u8], byte_count: usize) -> String {
    let take = bytes.len().min(byte_count);
    let mut out = String::with_capacity(take * 2);
    for &b in &bytes[..take] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

impl ClusterRpc {
    fn require_operator_for_remote(ctx: &RequestContext) -> Result<(), ConnectError> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => Ok(()),
            Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
                "procedure is restricted to operators",
            )),
        }
    }

    async fn load_or_create_vapid(&self) -> DaemonResult<VapidIdentity> {
        if let Some(stored) = self.ctx.sqlite.get_vapid_keypair().await? {
            return VapidIdentity::from_pkcs8(&stored.pkcs8_der);
        }
        let candidate = VapidIdentity::generate()?;
        let stored = self
            .ctx
            .sqlite
            .get_or_insert_vapid_keypair(
                candidate.pkcs8_der(),
                candidate.public_key_base64url(),
                now_ms(),
            )
            .await?;
        VapidIdentity::from_pkcs8(&stored.pkcs8_der)
    }

    fn pairing_base_origin(&self) -> String {
        if let Some(url) = &self.ctx.federation.advertise_url {
            let trimmed = url.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        "http://127.0.0.1".to_owned()
    }

    #[allow(
        clippy::too_many_lines,
        reason = "orchestrates SSH probe, UDS tunnel, and mTLS pairing"
    )]
    async fn bootstrap_ssh_peer_inner(
        &self,
        request: BootstrapSshPeerRequest,
    ) -> DaemonResult<PeerNode> {
        let target = validate_ssh_target(&request.ssh_destination, request.ssh_port)?;
        let alias = request.alias.trim().to_owned();
        if !alias.is_empty() {
            ClusterId::parse(&alias)?;
        }
        let mode = resolve_ssh_peer_mode(request.mode, &request.remote_peer_listen_addr)?;

        let probe_args = build_ssh_probe_args(&target, request.install_if_missing);
        let probe_started = Instant::now();
        let output = tokio::time::timeout(
            SSH_PROBE_TIMEOUT,
            Command::new("ssh")
                .args(&probe_args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| {
            DaemonError::unavailable(format!(
                "SSH probe to `{}` timed out after {}s",
                target.destination,
                SSH_PROBE_TIMEOUT.as_secs()
            ))
        })?
        .map_err(|e| DaemonError::unavailable(format!("failed to invoke `ssh`: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            return Err(DaemonError::unavailable(format!(
                "SSH probe to `{}` failed ({}): {}",
                target.destination,
                output.status,
                if detail.is_empty() {
                    "soramuxd not reachable or SSH authentication required"
                } else {
                    detail
                }
            )));
        }

        let probe_rtt_ms = u32::try_from(probe_started.elapsed().as_millis()).unwrap_or(u32::MAX);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let probed = parse_probe_stdout(&stdout)?;
        tracing::info!(
            destination = %target.destination,
            remote_version = %probed.version,
            ?mode,
            "probed remote soramuxd over SSH"
        );

        match mode {
            SshPeerMode::SSH_PEER_MODE_DIRECT_MTLS => {
                let endpoint_url = if !request.remote_peer_listen_addr.trim().is_empty() {
                    let raw = request.remote_peer_listen_addr.trim();
                    if raw.starts_with("https://") {
                        raw.to_owned()
                    } else {
                        format!("https://{raw}")
                    }
                } else if !probed.peer_endpoint_url.is_empty() {
                    probed.peer_endpoint_url.clone()
                } else {
                    return Err(DaemonError::precondition(
                        "remote soramuxd has no `--peer-listen` endpoint; pass `remote_peer_listen_addr` or use SSH_PEER_MODE_SSH_TUNNEL",
                    ));
                };

                let peers = self.ctx.peers()?;
                call(
                    &peers,
                    |reply| PeerRegistryMsg::Pair {
                        request: RegisterPeerRequest {
                            alias,
                            endpoint_url,
                            ed25519_pubkey: probed.ed25519_pubkey,
                            auth_token: String::new(),
                            ..Default::default()
                        },
                        reply,
                    },
                    Some(DIRECT_PAIR_TIMEOUT),
                )
                .await
            }
            SshPeerMode::SSH_PEER_MODE_SSH_TUNNEL | SshPeerMode::SSH_PEER_MODE_UNSPECIFIED => {
                let resolved_cluster_id = if !probed.cluster_id.is_empty()
                    && probed.cluster_id != "local"
                    && !self.ctx.is_local_cluster(&probed.cluster_id)
                {
                    ClusterId::parse(&probed.cluster_id)?.as_str().to_owned()
                } else if !alias.is_empty() && !self.ctx.is_local_cluster(&alias) {
                    alias.clone()
                } else {
                    sanitize_host_cluster_slug(&target.host)
                };

                if !probed.ed25519_pubkey.is_empty() {
                    PeerPublicKey::decode(&probed.ed25519_pubkey)
                        .map_err(|e| DaemonError::invalid(format!("remote peer key: {e}")))?;
                }

                let tunnels_dir: PathBuf = self.ctx.data_dir.join("ssh-tunnels");
                tokio::fs::create_dir_all(&tunnels_dir)
                    .await
                    .map_err(|e| DaemonError::Internal(format!("creating ssh-tunnels dir: {e}")))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = tokio::fs::set_permissions(
                        &tunnels_dir,
                        std::fs::Permissions::from_mode(0o700),
                    )
                    .await;
                }

                let socket_digest = Sha256::digest(resolved_cluster_id.as_bytes());
                let local_socket = tunnels_dir.join(format!(
                    "peer-{}.sock",
                    hex_encode_prefix(&socket_digest, 8)
                ));
                let _ = tokio::fs::remove_file(&local_socket).await;

                let tunnel_args =
                    build_ssh_tunnel_args(&target, &local_socket, &probed.socket_path)?;
                let mut child = Command::new("ssh")
                    .args(&tunnel_args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(|e| {
                        DaemonError::unavailable(format!("failed to spawn SSH tunnel: {e}"))
                    })?;

                let deadline = Instant::now() + SSH_TUNNEL_READY_TIMEOUT;
                loop {
                    if tokio::fs::try_exists(&local_socket).await.unwrap_or(false) {
                        break;
                    }
                    if let Some(status) = child.try_wait().map_err(|e| {
                        DaemonError::unavailable(format!("polling SSH tunnel child: {e}"))
                    })? {
                        return Err(DaemonError::unavailable(format!(
                            "SSH tunnel to `{}` exited prematurely ({status})",
                            target.destination
                        )));
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill().await;
                        return Err(DaemonError::unavailable(format!(
                            "SSH tunnel to `{}` did not bind local socket within {}s",
                            target.destination,
                            SSH_TUNNEL_READY_TIMEOUT.as_secs()
                        )));
                    }
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }

                let shutdown = self.ctx.shutdown.clone();
                let cleanup_sock = local_socket.clone();
                let dest_label = target.destination.clone();
                let watcher = tokio::spawn(async move {
                    tokio::select! {
                        () = shutdown.cancelled() => {
                            let _ = child.kill().await;
                        }
                        status = child.wait() => {
                            tracing::info!(destination = %dest_label, ?status, "SSH tunnel process exited");
                        }
                    }
                    let _ = tokio::fs::remove_file(&cleanup_sock).await;
                });

                {
                    let key = format!("{}:{resolved_cluster_id}", self.ctx.ns);
                    let mut map = ACTIVE_SSH_TUNNELS
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(previous) = map.insert(key, watcher) {
                        previous.abort();
                    }
                }

                let display_name = if !alias.is_empty() {
                    alias
                } else if !probed.display_name.is_empty() {
                    probed.display_name
                } else {
                    target.host
                };
                let now = now_ms();
                let node = PeerNode {
                    r#ref: MessageField::some(ClusterRef {
                        cluster_id: resolved_cluster_id,
                        display_name,
                        os: probed.os,
                        arch: probed.arch,
                        ..Default::default()
                    }),
                    endpoint_url: format!("unix://{}", local_socket.display()),
                    ed25519_pubkey: probed.ed25519_pubkey,
                    online: true,
                    last_seen_unix_ms: now,
                    rtt_ms: probe_rtt_ms,
                    ..Default::default()
                };
                self.ctx.sqlite.upsert_peer(&node, None, now).await?;
                Ok(node)
            }
        }
    }

    pub(crate) async fn handle_bootstrap_ssh_peer(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, BootstrapSshPeerRequest>,
    ) -> ServiceResult<PeerNode> {
        Self::require_operator_for_remote(ctx)?;
        rpc(self
            .bootstrap_ssh_peer_inner(request.to_owned_message())
            .await)
    }

    pub(crate) async fn handle_create_mobile_pairing_invite(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, CreateMobilePairingInviteRequest>,
    ) -> ServiceResult<MobilePairingInvite> {
        Self::require_operator_for_remote(ctx)?;
        let req = request.to_owned_message();
        let result: DaemonResult<MobilePairingInvite> = async {
            let trimmed_label = req.device_label.trim();
            if trimmed_label.chars().count() > MAX_DEVICE_LABEL_CHARS {
                return Err(DaemonError::invalid(format!(
                    "device_label exceeds {MAX_DEVICE_LABEL_CHARS} characters"
                )));
            }
            let device_label = if trimmed_label.is_empty() {
                "Mobile PWA"
            } else {
                trimmed_label
            };
            let ttl_secs = clamp_invite_ttl_secs(req.ttl_seconds);
            let now = now_ms();
            let expires_unix_ms = now.saturating_add(i64::from(ttl_secs) * 1_000);

            let mut secret_raw = [0_u8; 32];
            csprng_fill(&mut secret_raw).map_err(|_| {
                DaemonError::Internal("CSPRNG failed generating pairing invite secret".into())
            })?;
            let secret_b64 = URL_SAFE_NO_PAD.encode(secret_raw);
            let secret_sha256 = Sha256::digest(secret_raw);

            let invite_id = format!("inv_{}", uuid::Uuid::now_v7().simple());
            self.ctx
                .sqlite
                .create_mobile_pairing_invite(
                    &invite_id,
                    device_label,
                    &secret_sha256,
                    now,
                    expires_unix_ms,
                )
                .await?;

            let origin = self.pairing_base_origin();
            let pairing_url = format!("{origin}/#pair_invite={invite_id}&pair_secret={secret_b64}");

            Ok(MobilePairingInvite {
                invite_id,
                pairing_url,
                expires_unix_ms,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    pub(crate) async fn handle_list_paired_devices(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListPairedDevicesResponse> {
        Self::require_operator_for_remote(ctx)?;
        let result: DaemonResult<ListPairedDevicesResponse> = async {
            let records = self.ctx.sqlite.list_paired_devices().await?;
            let devices = records
                .into_iter()
                .map(|d| PairedDevice {
                    device_id: d.device_id,
                    device_label: d.device_label,
                    paired_unix_ms: d.paired_unix_ms,
                    last_seen_unix_ms: d.last_seen_unix_ms,
                    push_enabled: d.push_enabled,
                    ..Default::default()
                })
                .collect();
            Ok(ListPairedDevicesResponse {
                devices,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    pub(crate) async fn handle_revoke_paired_device(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, RevokePairedDeviceRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator_for_remote(ctx)?;
        let req = request.to_owned_message();
        let result: DaemonResult<Empty> = async {
            let device_id = req.device_id.trim();
            if device_id.is_empty() {
                return Err(DaemonError::invalid("device_id must not be empty"));
            }
            let removed = self.ctx.sqlite.revoke_paired_device(device_id).await?;
            if !removed {
                return Err(DaemonError::not_found(format!(
                    "paired device `{device_id}` not found"
                )));
            }
            Ok(Empty::default())
        }
        .await;
        rpc(result)
    }

    pub(crate) async fn handle_get_vapid_public_key(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<VapidPublicKeyResponse> {
        Self::require_operator_for_remote(ctx)?;
        let result: DaemonResult<VapidPublicKeyResponse> = async {
            let vapid = self.load_or_create_vapid().await?;
            Ok(VapidPublicKeyResponse {
                public_key_base64url: vapid.public_key_base64url().to_owned(),
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    pub(crate) async fn handle_register_push_subscription(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, RegisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator_for_remote(ctx)?;
        let req = request.to_owned_message();
        let result: DaemonResult<Empty> = async {
            let endpoint = req.endpoint.trim();
            let _origin = extract_push_origin(endpoint)?;
            let _validated = validate_subscriber_keys(&req.p256dh_base64url, &req.auth_base64url)?;
            // Ensure VAPID identity is initialized whenever push subscriptions are registered.
            let _vapid = self.load_or_create_vapid().await?;

            let device_id = if req.device_id.trim().is_empty() {
                let endpoint_digest = Sha256::digest(endpoint.as_bytes());
                format!("webpush-{}", hex_encode_prefix(&endpoint_digest, 8))
            } else {
                req.device_id.trim().to_owned()
            };
            let fallback_token = Sha256::digest(format!("webpush-device:{device_id}").as_bytes());

            self.ctx
                .sqlite
                .upsert_web_push_subscription(
                    &device_id,
                    "Mobile PWA",
                    &fallback_token,
                    endpoint,
                    req.p256dh_base64url.trim(),
                    req.auth_base64url.trim(),
                    now_ms(),
                )
                .await?;
            Ok(Empty::default())
        }
        .await;
        rpc(result)
    }

    pub(crate) async fn handle_unregister_push_subscription(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, UnregisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator_for_remote(ctx)?;
        let req = request.to_owned_message();
        let result: DaemonResult<Empty> = async {
            let endpoint = req.endpoint.trim();
            if endpoint.is_empty() {
                return Err(DaemonError::invalid("endpoint must not be empty"));
            }
            let _ = self
                .ctx
                .sqlite
                .delete_web_push_subscription(endpoint)
                .await?;
            Ok(Empty::default())
        }
        .await;
        rpc(result)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "unit tests verify SSH validation, argument construction, and TTL invariants"
)]
mod tests {
    use super::*;

    #[test]
    fn ssh_target_validation_rejects_option_injection_and_malformed_hosts() {
        for malicious in [
            "-oProxyCommand=sh",
            " -oProxyCommand=id",
            "-Jattacker@evil",
            "--help",
            "keiko@-oProxyCommand=id",
            "-baduser@devbox",
            "keiko@devbox -oProxyCommand=id",
            "keiko@devbox\nid",
            "keiko@devbox;id",
            "keiko@",
            "@devbox",
            "",
        ] {
            assert!(
                validate_ssh_target(malicious, 0).is_err(),
                "expected `{malicious}` to be rejected"
            );
        }

        assert!(validate_ssh_target("keiko@devbox", 70_000).is_err());

        let tailnet = validate_ssh_target("keiko@gpu-box.tailnet", 2222).unwrap();
        assert_eq!(tailnet.destination, "keiko@gpu-box.tailnet");
        assert_eq!(tailnet.host, "gpu-box.tailnet");
        assert_eq!(tailnet.port, Some(2222));

        let ipv6 = validate_ssh_target("ops@[fd7a:115c:a1e0::42]", 0).unwrap();
        assert_eq!(ipv6.host, "[fd7a:115c:a1e0::42]");
        assert_eq!(ipv6.port, None);
    }

    #[test]
    fn ssh_argument_builders_pin_batch_mode_and_double_dash_separator() {
        let target = validate_ssh_target("keiko@devbox.tailnet", 2200).unwrap();
        let probe_args = build_ssh_probe_args(&target, false);
        assert_eq!(
            &probe_args[..7],
            &[
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=15",
                "-p",
                "2200",
                "--",
            ]
        );
        assert_eq!(probe_args[7], "keiko@devbox.tailnet");
        assert!(probe_args[8].contains("soramuxd --version"));

        let tunnel_args = build_ssh_tunnel_args(
            &target,
            Path::new("/tmp/soramux-data/ssh-tunnels/peer-01.sock"),
            "/run/user/1000/soramux.sock",
        )
        .unwrap();
        assert!(tunnel_args.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert!(tunnel_args.windows(2).any(|w| w == ["-p", "2200"]));
        assert!(tunnel_args.windows(3).any(|w| {
            w == [
                "-N",
                "-L",
                "/tmp/soramux-data/ssh-tunnels/peer-01.sock:/run/user/1000/soramux.sock",
            ]
        }));
        let len = tunnel_args.len();
        assert_eq!(&tunnel_args[len - 2..], &["--", "keiko@devbox.tailnet"]);

        // Relative or colon-bearing remote socket paths are rejected.
        assert!(
            build_ssh_tunnel_args(&target, Path::new("/tmp/a.sock"), "relative/soramux.sock")
                .is_err()
        );
        assert!(
            build_ssh_tunnel_args(&target, Path::new("/tmp/a.sock"), "127.0.0.1:7443").is_err()
        );
    }

    #[test]
    fn mode_resolution_and_invite_ttl_clamping_match_spec() {
        assert_eq!(
            resolve_ssh_peer_mode(EnumValue::Known(SshPeerMode::SSH_PEER_MODE_UNSPECIFIED), "")
                .unwrap(),
            SshPeerMode::SSH_PEER_MODE_SSH_TUNNEL
        );
        assert_eq!(
            resolve_ssh_peer_mode(
                EnumValue::Known(SshPeerMode::SSH_PEER_MODE_UNSPECIFIED),
                "100.64.0.9:7443"
            )
            .unwrap(),
            SshPeerMode::SSH_PEER_MODE_DIRECT_MTLS
        );
        assert_eq!(clamp_invite_ttl_secs(0), 300);
        assert_eq!(clamp_invite_ttl_secs(120), 120);
        assert_eq!(clamp_invite_ttl_secs(3600), 900);
    }
}
