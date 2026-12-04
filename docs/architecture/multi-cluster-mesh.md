# Multi-Cluster Mesh

> Status: Implemented (Phase 3 federation) · Canonical source: docs/SPEC.md §5, §8 (Phase 3)
>
> Code: `crates/soramux-transport/src/peer/` (identity, mTLS, signed headers, listener, client),
> `crates/soramux-daemon/src/actors/peer.rs` (`PeerRegistryActor`),
> `crates/soramux-daemon/src/rpc/cluster_router.rs` (`ClusterRouterLayer`),
> `crates/soramux-daemon/src/rpc/ws_pty.rs` (`/ws/pty` gateway),
> `crates/soramux-daemon/tests/federation_e2e.rs` (verification gate).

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

| Case                                 | Behavior                                                                          |
| ------------------------------------ | --------------------------------------------------------------------------------- |
| Header absent                        | Use `"local"`                                                                     |
| Header `"local"`                     | Dispatch to the local cluster                                                     |
| Header equals self alias/fingerprint | Dispatch locally                                                                  |
| Header matches a registered peer     | Forward through the peer pool                                                     |
| Unknown or offline peer              | Error; no silent local fallback                                                   |
| Header on `/ws/pty`                  | Route the PTY stream (`PTY_KIND_AGENT` or `PTY_KIND_TERMINAL`) to the owning peer |

Implemented rules on top of the table:

- The header may name a peer by its **canonical cluster id** (what the peer calls itself, learned
  with a signed `Ping` during pairing) **or its local alias**; aliases must be unique and may not
  shadow another peer's id or this daemon's id. Forwarded requests always carry the canonical id.
- Exactly one `x-cluster-id` value is accepted (`invalid_argument` otherwise).
- Only the local operator may route with the header. Scoped agent tokens get `permission_denied`;
  agents reach other clusters through the `target_cluster_id` / `to_cluster_id` request fields,
  which are scoped to the agent's own session before forwarding.
- Requests that arrived from a peer are never forwarded again (`permission_denied`): no multi-hop.

## `ClusterRouterLayer`

The router layer is a tower/axum middleware with a narrow contract:

1. Extract and normalize `x-cluster-id`.
2. Resolve the target cluster through `PeerRegistryActor` or the local alias map.
3. Attach routing metadata to request extensions.
4. For local targets, pass the request to the ConnectRPC router unchanged.
5. For remote targets, select a healthy HTTP/2 pool and proxy the request.
6. Strip hop-by-hop headers, preserve end-to-end headers, and add a signed peer identity (always,
   in addition to mTLS).

Concretely, `Host`, `Authorization` (the operator's credential never leaves the daemon) and every
client-supplied `x-soramux-peer-*` header are stripped before signing. Request bodies are bounded
to 16 MiB; response bodies (unary and streaming) are relayed as streams with HTTP/2 flow control
as backpressure, and only a connection that fails before the request is sent is retried.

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

### Implementation

- **Identity:** `<data_dir>/peer_identity.key` holds a PKCS#8 PEM Ed25519 key (`0600`; group/world
  bits are stripped on load). It is created on first start even in local mode (no port is opened).
  Public keys travel as base64url without padding (`ed25519:` prefix and standard base64 are also
  accepted). The fingerprint `ed25519-<first 16 bytes of SHA-256(key), hex>` is a valid
  `ClusterId`; the short form `abcd:ef01:2345:6789` is shown for out-of-band checks.
- **Cluster id:** `soramuxd --cluster-id` (or `SORAMUXD_CLUSTER_ID`). A daemon serving peers without one uses
  its fingerprint, so its sessions, reports and events carry a routable id. The fingerprint is
  always also accepted as "this cluster".
- **Ceremony** (`soramux cluster pair --endpoint https://peer:7443 [--alias b] [--pubkey K] --token T`):
  1. The daemon dials the peer over mTLS and reads the Ed25519 key the peer proves in the
     handshake. With `--pubkey`, a different key fails with `unauthenticated` before anything is
     sent; without it, the observed fingerprint is printed for out-of-band verification.
  2. With the key pinned, it calls the peer's `RegisterPeer` (signed; alias = its own cluster id,
     its advertised endpoint, its public key, the pairing token).
  3. The peer accepts a **new** key only with its configured `--pairing-token` (constant-time
     compare; without a configured token it accepts no new peers). The body key must equal the
     key proven by mTLS and the header signature. A known cluster id may only re-register with the
     **same** key — key rotation requires `RemovePeer` and a fresh pairing.
  4. A signed `Ping` returns the peer's canonical cluster id; the peer is stored (online, RTT).
     Pairing tokens are never logged or persisted.
- **Health:** every `--peer-probe-interval` seconds (default 30) the registry pings each peer with
  an endpoint; a failure (or a different cluster id) marks it offline and evicts its pooled HTTP/2
  connection. Connection-level proxy failures also mark the peer offline until the next probe.
- **Inbound-only peers:** a peer registering without an advertised endpoint is recorded but never
  routed to (`unavailable`).

## `PeerRegistryActor`

- **Owned state:** peer records, public keys, online state, RTT, and HTTP/2 connection pools.
- **Messages:** `Register`, `Remove`, `List`, `RecordHealth` (see `actor-supervision.md`).
- **Storage:** SQLite `clusters` and `peers`; no direct database access from RPC handlers.
- **Health:** periodic `ClusterService.Ping`; failures mark the peer offline and evict pooled connections.
- **Routing:** `ClusterRouterLayer` asks for a pool or endpoint; the registry never proxies requests itself.
- **Security:** validates Ed25519 signatures/identity consistency on registration and rejects key changes without an explicit re-pair.
- **Implemented messages:** `Pair` (operator ceremony, network work in a spawned task),
  `Accept` (peer self-registration), `Remove`, `List`, `Resolve { cluster_id }` → endpoint, pinned
  `PeerClient`, `KeyOf { cluster_id }` (federation request authentication), `RecordHealth`.

## Gateway Proxying

### ConnectRPC

- Preserve unary and server-streaming semantics. `WatchEvents` is a server stream and must be forwarded as a stream, never buffered into a JSON list.
- Preserve `x-cluster-id` so downstream events keep their originating cluster identity.
- Preserve response status codes and ConnectRPC error details.
- Apply bounded request/response sizes for unary calls; streams use backpressure and idle timeouts.
- Do not follow redirects, strip authorization accidentally, or retry non-idempotent mutations.
- Local handlers remain the same code path; proxying happens above the service layer.

### `/ws/pty`

- `/ws/pty` carries both legacy `PTY_KIND_AGENT` streams (for `AGENT_TRANSPORT_PTY` sessions) and operator-only `PTY_KIND_TERMINAL` interactive shells (on any session, including ACP sessions via `OperatorTerminalActor`, ADR 0010 §5.3). ACP agent transcripts continue to stream over `WatchEvents` (`acp_update` / `turn_ended`) and page via `GetTranscript`, proxied as ConnectRPC server streams.
- Route `GET /ws/pty?session_id=<id>&cluster_id=<id>` to the owning cluster.
- The gateway upgrades the client WebSocket, opens an upstream WebSocket, and relays binary `WsClientFrame`/`WsServerFrame` payloads without re-encoding.
- Preserve authentication and the `AuthHandshake` flow (including `AuthHandshake.kind`) end to end. Do not terminate bearer tokens at the gateway.
  - The gateway authenticates the client first (empty token only on local IPC). This daemon's own
    scoped tokens are refused for remote sessions (they cannot cover them).
  - Any other token is relayed **verbatim** and validated by the owning peer (e.g. a token the
    peer minted for that session; the peer rejects scoped agent tokens for `PTY_KIND_TERMINAL`).
  - The `--web` loopback token is the one exception: it must never reach a peer, so that single
    `auth` frame is re-encoded with an empty token while preserving `replay_scrollback` and
    `kind`, which the peer accepts only from a verified, paired peer over the federation
    listener. Every other frame is relayed byte for byte.
  - Unknown cluster → `auth_ack{ok=false}` + `1008`; unreachable peer → `auth_ack{ok=false}` + `1011`.
- Relay close codes and `PtyExit` frames; do not synthesize exit statuses.
- Apply bounded buffering, ping/pong, and idle timeouts; never fall back to 1-second JSON polling.
- A remote PTY failure closes the stream with an error frame but leaves other sessions untouched.

## Transport Security

Phase 3 peer transport uses mTLS and/or Tailscale:

- **mTLS:** peer daemons present certificates whose identity binds to their `ClusterRef`; the router validates the chain and cluster identity before forwarding.
  Implemented as **key pinning without a CA**: each daemon presents a self-signed Ed25519 X.509
  certificate (`rcgen` with `aws_lc_rs`) for its identity key over TLS 1.3 (`rustls` with the
  `aws-lc-rs` provider, ADR 0013). The workspace providers are centralized in
  `soramux_transport::crypto`: federation uses `peer_crypto_provider(policy)`, and public
  WebPKI HTTPS clients use `webpki_crypto_provider()`. Clients pin
  the registered server key; the federation listener (`--peer-listen`) requires a client
  certificate whose key signs the handshake, and the router then requires
  `x-soramux-peer-id` / `x-soramux-peer-ts` / `x-soramux-peer-sig` — an Ed25519 signature by the
  **same** key over `soramux-peer-v1\n<method>\n<path+query>\n<x-cluster-id>\n<peer-id>\n<ts>`,
  within a ±60 s replay window, for a peer id paired with exactly that key. An unpaired key may
  only call `RegisterPeer`; paired peers act with operator scope except `RemovePeer`.
  Federation key exchange prefers hybrid post-quantum `X25519MLKEM768` through
  `soramux_transport::PeerPqPolicy`: the default `Preferred` offers
  `[X25519MLKEM768, X25519]` (classical fallback for rolling upgrades), while `Required`
  offers only `[X25519MLKEM768]` and rejects classical-only peers. Configure with
  `soramuxd --peer-pq-policy preferred|required` or `SORAMUXD_PEER_PQ_POLICY` (default
  `preferred`); the policy is threaded into `PeerListener::bind` and `PeerClient`. After each
  federation handshake, both listener and client log the negotiated key-exchange group at
  `tracing::debug!` (never secrets).
- **Tailscale:** use tailnet identity as an additional network boundary, not as a replacement for Ed25519 peer authentication.
- **Local mode:** remains zero-port over UDS/Named Pipe. Federation is opt-in; no listener is opened unless configured (`soramuxd --peer-listen <addr> [--peer-advertise https://host:port] [--pairing-token T] [--peer-pq-policy preferred|required]`). Outbound pairing and routing need no listener.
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

Implementation notes:

- A delegates with `target_cluster_id` (id or alias) after scoping `parent_session_id` to the
  caller. Profiles and projects are cluster-local, so only the parent's provider is inherited; an
  explicit `profile_id` / `project_id` names B's records.
- On B, a `DelegateTask` from a verified peer may name a parent that only exists on A: the child
  is created without a local parent row (the `sessions.parent_session_id` foreign key cannot
  reference another cluster), its title records `delegated from <A>/<parent>`, and `provider` is
  required. `SendMessage` from a peer records the peer as `from_cluster_id`.
- B persists `TaskReport`s with `cluster_id = B`; A's clients see them by watching B through A
  (`WatchEvents` with `x-cluster-id: B`), which is proxied live.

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

All seven items are exercised by `crates/soramux-daemon/tests/federation_e2e.rs` (two daemons in one
process over loopback mTLS; the delegated child is a PTY agent).

## Open Questions

- **Resolved:** Pairing tokens are operator-configured secrets (`soramuxd --pairing-token` /
  `SORAMUXD_PAIRING_TOKEN`; the pairing side passes it with `soramux cluster pair --token` or
  `SORAMUX_PAIRING_TOKEN`), compared in constant time, never logged or persisted; fingerprints are
  verified with `soramux cluster info` on both sides. **Still proposed:** token lifetime/rotation
  (currently until the daemon restarts with another value).
- **Resolved:** `x-cluster-id` accepts a peer's canonical id or its unique local alias; this
  daemon's id, its fingerprint, `local` and empty all mean local.
- **Resolved:** certificates are self-signed per identity key, trust is by key pinning; rotation is
  remove + re-pair. **Still proposed:** whether Tailscale can replace mTLS for all deployments.
- **Proposed:** Cross-cluster `WatchEvents` subscription semantics (whether A subscribes to B's event bus or only receives proxied events) need an ADR.
- **Proposed:** Delegation idempotency and retry keys are not represented in the current proto.
