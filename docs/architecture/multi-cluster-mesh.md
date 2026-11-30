# Multi-Cluster Mesh

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §5, §8 (Phase 3)

`ClusterId` is the routing primitive for every RPC. Local by default, the mesh grows to peer daemons without changing the proto contract. Phase 3 adds routing, peering, and gateway proxying behind the same ConnectRPC and `/ws/pty` surface.

## Cluster Identity and Routing

- Every request carries `x-cluster-id`; missing or empty resolves to `"local"`.
- `ClusterRef.cluster_id` is `"local"` or an Ed25519 fingerprint/alias for a peer.
- `ClusterRouterLayer` runs before ConnectRPC dispatch. It parses the header, validates the target against the peer registry, and either dispatches locally or forwards.
- Entity IDs are UUIDv7 strings. `ClusterId` accepts `"local"`, an alias, or an Ed25519 fingerprint and is validated as a newtype, not an unchecked `String`.
- Grouping is native to the contract: sessions, asks, messages, reports, and quota snapshots all carry `cluster_id`.
- `DaemonEvent`s—including high-frequency `acp_update` / `turn_ended` and `ask_created` (ACP permission/elicitation Asks)—are routed across clusters exactly like any other event: the originating `cluster_id` travels on `WatchEvents` replay and live streams, and `ResolveAsk` is forwarded to the owning peer.
- A `"local"` request is never forwarded. An unknown cluster ID returns a typed not-found/unavailable error rather than falling back to local.
- Requests addressed to a remote cluster preserve the original method, body, headers, and stream semantics.
- Northbound, `soramux acp` (Phase 2) can place sessions on a remote cluster by calling `SessionService.CreateSession` with `x-cluster-id` set to that peer; placement follows the same routing rules, so ACP editors can drive soramux-managed sessions on any cluster.

### Header Rules

| Case                                 | Behavior                                                              |
| ------------------------------------ | --------------------------------------------------------------------- |
| Header absent                        | Use `"local"`                                                         |
| Header `"local"`                     | Dispatch to the local cluster                                         |
| Header equals self alias/fingerprint | Dispatch locally                                                      |
| Header matches a registered peer     | Forward through the peer pool                                         |
| Unknown or offline peer              | Error; no silent local fallback                                       |
| Header on `/ws/pty`                  | Route the PTY stream to the owning peer (PTY-transport sessions only) |

## `ClusterRouterLayer`

The router layer is a tower/axum middleware with a narrow contract:

1. Extract and normalize `x-cluster-id`.
2. Resolve the target cluster through `PeerRegistryActor` or the local alias map.
3. Attach routing metadata to request extensions.
4. For local targets, pass the request to the ConnectRPC router unchanged.
5. For remote targets, select a healthy HTTP/2 pool and proxy the request.
6. Strip hop-by-hop headers, preserve end-to-end headers, and add a signed peer identity where mTLS is not used.

The layer does not parse business payloads. It does not rewrite messages, invent RPCs, or make session decisions. Handlers behind it remain thin and cluster-agnostic.

## Peering and Pairing

Peering uses Ed25519 identities and an explicit pairing ceremony:

```text
soramux cluster pair --endpoint https://peer:7443 --alias peer-b
```

The CLI flow:

1. The initiating daemon generates or loads its Ed25519 key pair.
2. It fetches the peer's public key and cluster identity over the authenticated pairing channel.
3. Both sides display a short fingerprint for out-of-band verification.
4. The initiator sends `RegisterPeer` with alias, endpoint URL, public key, and a pairing auth token.
5. The peer validates the token, records the initiator, and starts health pings.
6. The registry persists the peer in SQLite and begins `Ping` probes.

Keys are stored in the daemon's private data directory, never in the repository. Pairing tokens are short-lived and must not be logged. Private keys never leave the owning daemon.

## `PeerRegistryActor`

- **Owned state:** peer records, public keys, online state, RTT, and HTTP/2 connection pools.
- **Messages:** `Register`, `Remove`, `List`, `RecordHealth` (see `actor-supervision.md`).
- **Storage:** SQLite `clusters` and `peers`; no direct database access from RPC handlers.
- **Health:** periodic `ClusterService.Ping`; failures mark the peer offline and evict pooled connections.
- **Routing:** `ClusterRouterLayer` asks for a pool or endpoint; the registry never proxies requests itself.
- **Security:** validates Ed25519 signatures/identity consistency on registration and rejects key changes without an explicit re-pair.

## Gateway Proxying

### ConnectRPC

- Preserve unary and server-streaming semantics. `WatchEvents` is a server stream and must be forwarded as a stream, never buffered into a JSON list.
- Preserve `x-cluster-id` so downstream events keep their originating cluster identity.
- Preserve response status codes and ConnectRPC error details.
- Apply bounded request/response sizes for unary calls; streams use backpressure and idle timeouts.
- Do not follow redirects, strip authorization accidentally, or retry non-idempotent mutations.
- Local handlers remain the same code path; proxying happens above the service layer.

### `/ws/pty`

- This path exists only for PTY-transport sessions. ACP sessions have no PTY: their transcript streams over `WatchEvents` (`acp_update` / `turn_ended`) and pages via `GetTranscript`, so they are proxied as ConnectRPC server streams, never over `/ws/pty`.
- Route `GET /ws/pty?session_id=<id>&cluster_id=<id>` to the owning cluster.
- The gateway upgrades the client WebSocket, opens an upstream WebSocket, and relays binary `WsClientFrame`/`WsServerFrame` payloads without re-encoding.
- Preserve authentication and the `AuthHandshake` flow end to end. Do not terminate bearer tokens at the gateway.
- Relay close codes and `PtyExit` frames; do not synthesize exit statuses.
- Apply bounded buffering, ping/pong, and idle timeouts; never fall back to 1-second JSON polling.
- A remote PTY failure closes the stream with an error frame but leaves other sessions untouched.

## Transport Security

Phase 3 peer transport uses mTLS and/or Tailscale:

- **mTLS:** peer daemons present certificates whose identity binds to their `ClusterRef`; the router validates the chain and cluster identity before forwarding.
- **Tailscale:** use tailnet identity as an additional network boundary, not as a replacement for Ed25519 peer authentication.
- **Local mode:** remains zero-port over UDS/Named Pipe. Federation is opt-in; no listener is opened unless configured.
- **`--web`:** loopback bridge hardening (Host allowlist, exact Origin, bearer token) still applies before any gateway routing.
- **Headers:** gateway strips client-supplied identity headers that could spoof a peer, then inserts its own authenticated identity.
- **Replay:** pairing tokens and proxied mutation requests are bound to short lifetimes and peer identity.

## Cross-Cluster Delegation

When Cluster A delegates to Cluster B, A creates the child session through B's `CoordinationService.DelegateTask`, then routes the child's output and task reports back to A. For a PTY child that is the proxied `/ws/pty` stream; for an ACP child the `acp_update` / `turn_ended` events and permission Asks arrive over the proxied `WatchEvents` stream instead. The parent remains in A; the child session's `cluster_id` is B.

```mermaid
sequenceDiagram
    participant AgentA as "Agent in Cluster A"
    participant DaemonA as "soramuxd A"
    participant PeerA as "PeerRegistryActor A"
    participant DaemonB as "soramuxd B"
    participant SessionB as "SessionActor B"
    participant BusB as "EventBusActor B"
    AgentA->>DaemonA: "DelegateTask target_cluster_id=B"
    DaemonA->>PeerA: "resolve endpoint and key"
    PeerA-->>DaemonA: "authenticated peer pool"
    DaemonA->>DaemonB: "CoordinationService.DelegateTask"
    DaemonB->>SessionB: "SessionSupervisor create child"
    SessionB->>BusB: "session_upserted"
    DaemonB-->>DaemonA: "DelegateTaskResponse child_session_id"
    DaemonA-->>AgentA: "child session routed to B"
    AgentA->>DaemonA: "GET /ws/pty cluster_id=B"
    DaemonA->>DaemonB: "proxy WebSocket"
    DaemonB-->>DaemonA: "binary PTY frames"
    SessionB->>BusB: "TaskReport"
    DaemonB-->>DaemonA: "WatchEvents stream with cluster_id=B"
    DaemonA-->>AgentA: "report delivered to parent"
```

The diagram shows the PTY path; for an ACP child, replace the `/ws/pty` proxy leg with the proxied `WatchEvents` stream (`acp_update` / `turn_ended`) and `GetTranscript` paging.

Failure handling:

- B's child creation failure returns a typed error; A does not create a local child as a fallback.
- If B goes offline mid-stream, the PTY or ACP event stream closes and A surfaces an unavailable peer error.
- If A loses the delegation response, the idempotency key or parent/child correlation prevents duplicate children.
- Reports carry B's `cluster_id` and the child session ID; A routes them to the parent session without rewriting identity.

## Phase 3 Verification Gate

Federation is not complete until all of the following pass:

1. Two daemons pair with verified Ed25519 identities and reject an unknown key.
2. Cluster A delegates a task to Cluster B and receives a `DelegateTaskResponse` with B's child session ID.
3. Cluster A proxies B's `/ws/pty` and receives live terminal output and exit status.
4. Cluster A receives B's `TaskReport` through `WatchEvents` with `cluster_id=B`.
5. `x-cluster-id` routing is enforced for unary, streaming, and WebSocket paths; unknown IDs fail closed.
6. mTLS/Tailscale negative tests reject untrusted peers and spoofed identity headers.
7. Local mode still opens zero TCP ports when federation is disabled.

## Open Questions

- **Proposed:** Pairing token format, lifetime, and out-of-band fingerprint verification UX are not specified.
- **Proposed:** Whether `x-cluster-id` accepts aliases and fingerprints interchangeably, and how alias collisions are resolved, needs definition.
- **Proposed:** mTLS certificate issuance and rotation are unspecified; whether Tailscale can replace mTLS for all deployments is unresolved.
- **Proposed:** Cross-cluster `WatchEvents` subscription semantics (whether A subscribes to B's event bus or only receives proxied events) need an ADR.
- **Proposed:** Delegation idempotency and retry keys are not represented in the current proto.
