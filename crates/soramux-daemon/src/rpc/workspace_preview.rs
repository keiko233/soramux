//! Isolated-origin live dev-server preview tunnel RPC handlers (ADR 0018).

#[path = "preview_proxy_engine.rs"]
mod preview_proxy_engine;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use connectrpc::{RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    ClosePreviewTunnelRequest, Empty, ListPreviewEndpointsRequest, ListPreviewEndpointsResponse,
    OpenPreviewTunnelRequest, PreviewEndpoint, PreviewEndpointUpdated,
};
use soramux_core::storage::{ScrollbackStore as _, SessionStore as _, TranscriptStore as _};

use crate::context::{SharedCtx, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::rpc;
use crate::rpc::workspace::WorkspaceRpc;

use self::preview_proxy_engine::{
    DetectedPort, PreviewTunnelHandle, extract_ports_from_text, infer_port_label,
    scan_linux_listening_ports,
};

/// Maximum transcript pages scanned for passive dev-server URL discovery.
const TRANSCRIPT_SCAN_MAX_PAGES: usize = 6;
/// Page size per transcript scan query.
const TRANSCRIPT_SCAN_PAGE_LIMIT: u32 = 200;

/// Per-daemon active preview tunnel table, keyed by `(session_id, target_port)`.
#[derive(Debug, Default)]
struct PreviewRegistry {
    tunnels: Mutex<HashMap<(String, u16), PreviewTunnelHandle>>,
}

impl PreviewRegistry {
    fn bound_preview_ports(&self) -> BTreeSet<u16> {
        let guard = self
            .tunnels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.values().map(|t| t.preview_port).collect()
    }

    fn session_snapshots(&self, session_id: &str) -> BTreeMap<u16, PreviewEndpoint> {
        let guard = self
            .tunnels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .filter(|((sid, _), _)| sid == session_id)
            .map(|((_, port), handle)| (*port, handle.to_proto()))
            .collect()
    }

    fn update_existing(
        &self,
        session_id: &str,
        target_port: u16,
        label: &str,
        design_mode_enabled: bool,
    ) -> Option<PreviewEndpoint> {
        let guard = self
            .tunnels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let handle = guard.get(&(session_id.to_owned(), target_port))?;
        handle.update_settings(label, design_mode_enabled);
        Some(handle.to_proto())
    }

    fn insert_or_replace(&self, handle: PreviewTunnelHandle) -> PreviewEndpoint {
        let key = (handle.session_id.clone(), handle.target_port);
        let proto = handle.to_proto();
        let previous = {
            let mut guard = self
                .tunnels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(key, handle)
        };
        if let Some(old) = previous {
            old.close();
        }
        proto
    }

    fn remove_by_tunnel_id(&self, session_id: &str, tunnel_id: &str) -> Result<bool, DaemonError> {
        let removed = {
            let mut guard = self
                .tunnels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let found_key = guard
                .iter()
                .find(|(_, handle)| handle.tunnel_id == tunnel_id)
                .map(|(k, _)| k.clone());
            match found_key {
                Some((owner_session, port)) if owner_session == session_id => {
                    guard.remove(&(owner_session, port))
                }
                Some(_) => {
                    return Err(DaemonError::not_found(format!(
                        "preview tunnel `{tunnel_id}` not found for session `{session_id}`"
                    )));
                }
                None => None,
            }
        };
        if let Some(handle) = removed {
            handle.close();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn shutdown_all(&self) {
        let drained: Vec<PreviewTunnelHandle> = {
            let mut guard = self
                .tunnels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().map(|(_, handle)| handle).collect()
        };
        for handle in drained {
            handle.close();
        }
    }
}

fn registries() -> &'static Mutex<HashMap<String, Arc<PreviewRegistry>>> {
    static REGISTRIES: OnceLock<Mutex<HashMap<String, Arc<PreviewRegistry>>>> = OnceLock::new();
    REGISTRIES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn registry_for(ctx: &SharedCtx) -> Arc<PreviewRegistry> {
    let mut map = registries()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = map.get(&ctx.ns) {
        return Arc::clone(existing);
    }
    let created = Arc::new(PreviewRegistry::default());
    map.insert(ctx.ns.clone(), Arc::clone(&created));

    let ns = ctx.ns.clone();
    let shutdown = ctx.shutdown.clone();
    let cleanup_ref = Arc::clone(&created);
    tokio::spawn(async move {
        shutdown.cancelled().await;
        cleanup_ref.shutdown_all();
        let mut guard = registries()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&ns);
    });
    created
}

/// Discovers candidate dev-server ports for `session_id` by combining:
/// 1. `http://localhost:<port>` / `127.0.0.1:<port>` / `[::1]:<port>` URLs in PTY scrollback,
/// 2. dev-server ready URLs in persisted ACP transcript updates, and
/// 3. active local non-ephemeral TCP listeners in Linux `/proc/net/tcp` and `/proc/net/tcp6`.
pub(crate) async fn detect_listening_ports(
    ctx: &SharedCtx,
    session_id: &str,
    excluded_ports: &BTreeSet<u16>,
) -> Vec<DetectedPort> {
    let mut merged: BTreeMap<u16, String> = BTreeMap::new();

    if let Ok(Some(scrollback)) = ctx.hot.read_scrollback(session_id).await {
        let text = String::from_utf8_lossy(&scrollback);
        for item in extract_ports_from_text(&text) {
            if !excluded_ports.contains(&item.port) {
                merged.insert(item.port, item.label);
            }
        }
    }

    let mut cursor = 0_u64;
    for _ in 0..TRANSCRIPT_SCAN_MAX_PAGES {
        let Ok(page) = ctx
            .sqlite
            .list_transcript_after(session_id, cursor, TRANSCRIPT_SCAN_PAGE_LIMIT)
            .await
        else {
            break;
        };
        for update in &page.updates {
            for item in extract_ports_from_text(&update.update_json) {
                if !excluded_ports.contains(&item.port) {
                    merged.entry(item.port).or_insert(item.label);
                }
            }
        }
        if !page.has_more || page.next_index <= cursor {
            break;
        }
        cursor = page.next_index;
    }

    for port in scan_linux_listening_ports(excluded_ports).await {
        merged
            .entry(port)
            .or_insert_with(|| infer_port_label(port).to_owned());
    }

    merged
        .into_iter()
        .map(|(port, label)| DetectedPort { port, label })
        .collect()
}

impl WorkspaceRpc {
    async fn require_existing_session(&self, session_id: &str) -> DaemonResult<()> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return Err(DaemonError::invalid("session_id is required"));
        }
        let exists = self.ctx.sqlite.get_session(trimmed).await?.is_some();
        if !exists {
            return Err(DaemonError::not_found(format!(
                "session `{trimmed}` not found"
            )));
        }
        Ok(())
    }

    async fn collect_session_endpoints(
        &self,
        registry: &PreviewRegistry,
        session_id: &str,
    ) -> Vec<PreviewEndpoint> {
        let excluded = registry.bound_preview_ports();
        let mut by_port = registry.session_snapshots(session_id);
        let detected_at = now_ms();
        for item in detect_listening_ports(&self.ctx, session_id, &excluded).await {
            by_port.entry(item.port).or_insert_with(|| PreviewEndpoint {
                tunnel_id: String::new(),
                session_id: session_id.to_owned(),
                target_port: u32::from(item.port),
                label: item.label,
                local_preview_url: String::new(),
                design_mode_enabled: false,
                active: false,
                detected_unix_ms: detected_at,
                ..Default::default()
            });
        }
        by_port.into_values().collect()
    }

    fn publish_preview_endpoints(&self, session_id: &str, endpoints: Vec<PreviewEndpoint>) {
        self.ctx.publish(
            PreviewEndpointUpdated {
                session_id: session_id.to_owned(),
                endpoints,
                ..Default::default()
            }
            .into(),
        );
    }

    pub(crate) async fn handle_list_preview_endpoints(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, ListPreviewEndpointsRequest>,
    ) -> ServiceResult<ListPreviewEndpointsResponse> {
        Self::require_operator(ctx)?;
        let req = request.to_owned_message();
        let result = async {
            let session_id = req.session_id.trim();
            self.require_existing_session(session_id).await?;
            let registry = registry_for(&self.ctx);
            let endpoints = self.collect_session_endpoints(&registry, session_id).await;
            Ok(ListPreviewEndpointsResponse {
                endpoints,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    pub(crate) async fn handle_open_preview_tunnel(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, OpenPreviewTunnelRequest>,
    ) -> ServiceResult<PreviewEndpoint> {
        Self::require_operator(ctx)?;
        let req = request.to_owned_message();
        let result = async {
            let session_id = req.session_id.trim();
            self.require_existing_session(session_id).await?;
            let Ok(target_port) = u16::try_from(req.target_port) else {
                return Err(DaemonError::invalid("target_port must be in 1..=65535"));
            };
            if target_port == 0 {
                return Err(DaemonError::invalid("target_port must be in 1..=65535"));
            }

            let registry = registry_for(&self.ctx);
            let excluded = registry.bound_preview_ports();
            if excluded.contains(&target_port) {
                return Err(DaemonError::invalid(
                    "target_port cannot target an active preview tunnel listener",
                ));
            }

            let resolved_label = if req.label.trim().is_empty() {
                detect_listening_ports(&self.ctx, session_id, &excluded)
                    .await
                    .into_iter()
                    .find(|d| d.port == target_port)
                    .map_or_else(|| infer_port_label(target_port).to_owned(), |d| d.label)
            } else {
                req.label.trim().to_owned()
            };

            let endpoint = if let Some(updated) = registry.update_existing(
                session_id,
                target_port,
                &resolved_label,
                req.design_mode_enabled,
            ) {
                updated
            } else {
                let handle = PreviewTunnelHandle::bind_and_serve(
                    session_id.to_owned(),
                    target_port,
                    resolved_label,
                    req.design_mode_enabled,
                    now_ms(),
                    self.ctx.shutdown.clone(),
                )
                .await
                .map_err(DaemonError::Internal)?;
                registry.insert_or_replace(handle)
            };

            let endpoints = self.collect_session_endpoints(&registry, session_id).await;
            self.publish_preview_endpoints(session_id, endpoints);
            Ok(endpoint)
        }
        .await;
        rpc(result)
    }

    pub(crate) async fn handle_close_preview_tunnel(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, ClosePreviewTunnelRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator(ctx)?;
        let req = request.to_owned_message();
        let result = async {
            let session_id = req.session_id.trim();
            self.require_existing_session(session_id).await?;
            let tunnel_id = req.tunnel_id.trim();
            if tunnel_id.is_empty() {
                return Err(DaemonError::invalid("tunnel_id is required"));
            }

            let registry = registry_for(&self.ctx);
            let closed = registry.remove_by_tunnel_id(session_id, tunnel_id)?;
            if closed {
                let endpoints = self.collect_session_endpoints(&registry, session_id).await;
                self.publish_preview_endpoints(session_id, endpoints);
            }
            Ok(Empty::default())
        }
        .await;
        rpc(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soramux_core::proto::{AcpUpdate, AgentProvider, Session, SessionStatus};

    use crate::test_support::test_ctx;

    async fn seed_session(ctx: &SharedCtx, session_id: &str) -> anyhow::Result<()> {
        ctx.sqlite
            .upsert_session(
                &Session {
                    session_id: session_id.to_owned(),
                    cluster_id: "local".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                    status: SessionStatus::SESSION_STATUS_STARTING.into(),
                    working_dir: "/tmp".to_owned(),
                    created_unix_ms: 1,
                    updated_unix_ms: 1,
                    ..Default::default()
                },
                None,
                None,
            )
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn detect_ports_from_scrollback_transcript_and_manage_registry() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = test_ctx(dir.path()).await;
        let session_id = "sess_preview_rpc";
        seed_session(&ctx, session_id).await?;

        ctx.hot
            .write_scrollback(
                session_id,
                b"VITE v8.4.0 ready\n  Local: http://localhost:5173/\n",
            )
            .await?;
        ctx.sqlite
            .append_transcript(&AcpUpdate {
                session_id: session_id.to_owned(),
                index: 1,
                update_json: "{\"text\":\"Astro dev server listening on http://127.0.0.1:4321\"}"
                    .to_owned(),
                unix_ms: 10,
                ..Default::default()
            })
            .await?;

        let rpc_svc = WorkspaceRpc::new(&ctx);
        let registry = registry_for(&ctx);

        let initial = rpc_svc
            .collect_session_endpoints(&registry, session_id)
            .await;
        let vite_ep = initial
            .iter()
            .find(|e| e.target_port == 5173)
            .ok_or_else(|| anyhow::anyhow!("expected detected port 5173"))?;
        assert!(!vite_ep.active);
        assert_eq!(vite_ep.label, "vite");

        let astro_ep = initial
            .iter()
            .find(|e| e.target_port == 4321)
            .ok_or_else(|| anyhow::anyhow!("expected detected port 4321"))?;
        assert!(!astro_ep.active);
        assert_eq!(astro_ep.label, "astro");

        let handle = PreviewTunnelHandle::bind_and_serve(
            session_id.to_owned(),
            5173,
            "vite".to_owned(),
            true,
            100,
            ctx.shutdown.clone(),
        )
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
        let preview_port = handle.preview_port;
        let opened = registry.insert_or_replace(handle);
        assert!(opened.active);
        assert!(opened.design_mode_enabled);
        assert!(opened.local_preview_url.starts_with(&format!(
            "http://127.0.0.1:{preview_port}/?__soramux_preview_ticket="
        )));

        // Toggle Design Mode off in-place without changing the bound preview origin.
        let toggled = registry
            .update_existing(session_id, 5173, "vite-custom", false)
            .ok_or_else(|| anyhow::anyhow!("expected existing tunnel"))?;
        assert!(!toggled.design_mode_enabled);
        assert_eq!(toggled.label, "vite-custom");
        assert_eq!(toggled.local_preview_url, opened.local_preview_url);

        // Closing for wrong session fails closed; closing for owning session succeeds.
        assert!(
            registry
                .remove_by_tunnel_id("other_sess", &opened.tunnel_id)
                .is_err()
        );
        assert!(registry.remove_by_tunnel_id(session_id, &opened.tunnel_id)?);
        assert!(!registry.remove_by_tunnel_id(session_id, &opened.tunnel_id)?);

        ctx.shutdown.cancel();
        Ok(())
    }
}
