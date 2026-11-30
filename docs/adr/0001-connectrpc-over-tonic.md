# ADR 0001: ConnectRPC over tonic/gRPC

> Status: Accepted · Date: 2026-12-01

## Context

`soramux` has one canonical protobuf contract (`proto/soramux/v1/`) consumed by
Rust (`soramuxd`, `soramux-sdk`, `soramux-cli`) and TypeScript
(`packages/proto-ts`, `packages/web-ui`), plus future framework-agnostic
native clients (docs/SPEC.md §4.1, §7). Hard requirements from the spec:

- **Browser-native RPC without a proxy.** The Phase 2 Pure WebUI (docs/SPEC.md
  §8) must talk to the daemon directly; gRPC in browsers requires a grpc-web
  translation layer, which is an extra process and an extra security surface.
- **One contract for both languages.** A single `.proto` set must produce Rust
  service traits and TS service descriptors from the same codegen pipeline
  (docs/SPEC.md §5, ADR 0005).
- **Server streaming for `WatchEvents`.** `SessionService.WatchEvents` is a
  cursor-resumable typed event stream (docs/SPEC.md §5.4) replacing SSE.
- **Transport flexibility.** The same router must serve HTTP/1.1 + h2c over
  UDS (Linux/macOS) and Named Pipes (Windows) in default zero-port mode
  (docs/SPEC.md §6), as well as the hardened loopback `--web` bridge, with
  `tower` layers and `axum 0.8` (docs/SPEC.md §4.1). `x-cluster-id` routing via
  `ClusterRouterLayer` and `/ws/pty` must compose with the same stack.
- **Community-first.** docs/SPEC.md §1.2 requires preferring established
  crates; the spec pins `connectrpc/connect-rust` `0.9.x` + `buffa`
  (docs/SPEC.md §4.1).

## Decision

Use **ConnectRPC** via `connectrpc/connect-rust` `0.9` with `buffa` for message
types and service traits. The daemon mounts the connect `Router` on `axum 0.8`
over a `tokio` hyper service, which serves:

- the Connect protocol on HTTP/1.1 and HTTP/2 (h2c) over UDS/Named Pipe,
- the Connect protocol over the loopback `--web` bridge,
- the independent `GET /ws/pty` WebSocket upgrade (see
  docs/protocols/connectrpc-and-pty.md).

TS uses `@connectrpc/connect-web` + `@connectrpc/connect-query` v2 against the
same generated descriptors. Both language outputs come from one root
`buf.gen.yaml` (ADR 0005).

## Alternatives considered

- **tonic + grpc-web.** tonic is the mature Rust gRPC stack. Rejected because
  browsers cannot speak gRPC natively; the web UI would need a `grpc-web` proxy
  (envoy or a hand-rolled translator), which adds a second network hop, a
  second binary to package, and another attack surface on a product whose
  headline promise is zero-port local security (docs/SPEC.md §6). It also
  fragments the TS story (grpc-web codegen differs from Connect's Connect Web
  client).
- **REST + OpenAPI.** Plausible for simple CRUD, but `WatchEvents` server
  streaming, typed oneofs (`DaemonEvent`), and binary `bytes` payloads degrade
  to SSE or polling — exactly the pattern docs/SPEC.md §4.2 prohibits
  ("NO 1-second JSON WebSocket polling"). The allowed TS toolchain
  (`openapi-typescript`, `openapi-fetch`, `openapi-react-query`) is on the
  §4.2 prohibited list, so the OpenAPI path would require a prohibited-crate
  ADR just to start.
- **rspc.** A Rust-first RPC layer with a TS client, but it is paused
  (docs/SPEC.md §4.2 prohibits it) and does not speak the standard Connect
  protocol, so browser and future native clients lose a widely implemented
  wire contract. Rejected.
- **Do nothing (untyped HTTP JSON).** Rejected: loses the single canonical
  contract (docs/SPEC.md §5), loses generated types for both languages, and
  reintroduces the polling anti-pattern.

## Consequences

- Positive: browsers speak Connect directly with no proxy; one `.proto` set
  drives Rust + TS; `WatchEvents` is real server streaming; `tower`/`axum`
  layers (auth, `x-cluster-id`, CORS-free loopback checks) compose naturally;
  the same router runs over UDS/Named Pipe.
- Positive: the `x-cluster-id` header and `/ws/pty` sit on the same hyper
  service, so the Phase 3 `ClusterRouterLayer` has one place to intercept.
- Negative: we depend on the Connect/Buffa ecosystem instead of the much larger
  tonic ecosystem; debugging tools for Connect are less common than for gRPC.
  Buffa generated types and `connect-rust` traits are newer and may need
  upstream fixes (pinned by version, see ADR 0005).
- Neutral: some gRPC-only features (gRPC metadata trailers as first-class,
  HTTP/2-only flow control) are not used; `soramux` does not need them.
- Obligation: any future native client must implement Connect (HTTP/1.1
  unary + server streaming), not gRPC; that is the documented contract.

## Status

`Accepted` (2026-12-01). Binding for the Phase 1 transport stack and all
clients. A change of RPC framework requires a superseding ADR.

## Date

2026-12-01

## Open Questions

- Does `connect-rust 0.9` support all browser Connect features (server
  streaming over HTTP/1.1 with trailers) on the exact `axum 0.8`/`hyper-util
0.1.20` versions pinned in docs/SPEC.md §4.1? Verify in Phase 1 with an
  `EventStreamManager` integration test.
- The `--web` bridge and `ClusterRouterLayer` both inspect headers; confirm
  layer ordering so `x-cluster-id` cannot spoof a local-only route. Tracked in
  docs/protocols/connectrpc-and-pty.md.
