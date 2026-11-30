# Frontend Style

> Status: Accepted · Canonical source: docs/SPEC.md §1.3, §4.1, §7

Applies to `packages/*` (pnpm workspace). Modeled after
[`clash-nyanpasu`](https://github.com/libnyanpasu/clash-nyanpasu).

## Tooling gate (CI, zero tolerance)

```sh
pnpm install --frozen-lockfile
pnpm build          # tokens → web-ui
pnpm typecheck      # tsc --noEmit (TypeScript 7) in every package
pnpm lint           # oxlint --deny-warnings
pnpm knip           # zero unused files / exports / dependencies
pnpm test           # vitest
pnpm format:check   # prettier
```

- pnpm ≥ 9 (repo pins pnpm 12 via `packageManager`); never npm/yarn. pnpm's supply-chain
  `minimumReleaseAge` policy stays on; deliberate exceptions go in `pnpm-workspace.yaml` with a note.
- Shared versions live in the pnpm `catalog:`.
- `tsconfig.base.json`: `strict`, `noUncheckedIndexedAccess`, `exactOptionalPropertyTypes`,
  `verbatimModuleSyntax`, `moduleResolution: bundler`.

## Stack

Vite · React 19 · TypeScript · `@tanstack/react-router` (file-based routes) ·
`@tanstack/react-query` v5 · `@connectrpc/connect-web` + `@connectrpc/connect-query` v2 (consuming
the generated descriptors in `@soramux/proto-ts`) · Tailwind CSS v4 with `@soramux/tokens` ·
Radix UI primitives · `@agentclientprotocol/sdk` types for ACP transcripts · `xterm.js` for PTY
sessions · `react-hook-form` + `zod` for forms.

Banned: `openapi-typescript`, `openapi-fetch`, `openapi-react-query`, `rspc` (checked by
`cargo xtask ledger`), 1-second JSON polling of any kind.

## Layering (`packages/web-ui/src`)

| Folder              | Allowed contents                                                                                                                                                     |
| :------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `api/`              | Connect transport, connect-query usage, `EventStreamManager`. **The only place** that talks to the daemon. No raw `fetch`, no hand-built `WebSocket` URLs elsewhere. |
| `components/ui/`    | Headless primitives (Radix + Tailwind tokens). Zero domain logic, no API imports.                                                                                    |
| `features/<slice>/` | Domain slices: `sessions/`, `asks/`, `accounts/`, `transcript/`, `terminal/`, `workspace/`. May use `api/` and `components/ui/`, not other slices' internals.        |
| `routes/`           | TanStack Router route files: composition only.                                                                                                                       |

## Data flow

- Server state = connect-query caches keyed by `[clusterId, …]`. No duplicated client stores.
- One `EventStreamManager` consumes `SessionService.WatchEvents({ afterSeq })`, tracks the last
  `seq`, reconnects with jittered exponential backoff, and patches query caches. On `out_of_range`
  it invalidates and re-snapshots.
- ACP transcripts: fetch with `GetTranscript`, append live `acp_update` events, render
  `JSON.parse(update_json)` typed with `@agentclientprotocol/sdk` `SessionUpdate`. Never invent a
  parallel schema.
- ACP permission requests arrive as `AskRequest{kind: PERMISSION}` — render `options` as buttons and
  answer with `ResolveAsk({ selectedOptionId })`.

## Minimalist UX

Primary screen: **Active Sessions**, **Needs Attention**, **Account Quota**, and the selected
session's **Transcript / Terminal / Diff**. Worktree diagnostics, peer debugging and storage tools
live behind an opt-in **Advanced** drawer or in the CLI/MCP.

## Styling

- Tailwind v4 utilities driven by `@soramux/tokens` (`@theme` variables). No hard-coded colors or
  spacing outside tokens.
- Accessible by default: Radix primitives, visible focus, `prefers-reduced-motion` respected.

## Code conventions

- Function components + hooks; no default exports except where a tool requires them.
- Generated code (`packages/proto-ts/src/gen`, `routeTree.gen.ts`) is never edited by hand and is
  excluded from lint/format.
- Tests: vitest for pure logic (`*.test.ts` next to the code); Playwright E2E in Phase 2.
