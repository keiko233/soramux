# Frontend Style

> Status: Accepted · Canonical source: docs/SPEC.md §1.3, §4.1, §7

Applies to `packages/*` (pnpm workspace). Modeled after
[`clash-nyanpasu`](https://github.com/libnyanpasu/clash-nyanpasu).

## Tooling gate (CI, zero tolerance)

```sh
pnpm install --frozen-lockfile
pnpm build          # tokens → web-ui
pnpm typecheck      # tsc --noEmit (TypeScript 7) in every package
pnpm lint           # oxlint --deny-warnings (includes kebab-case filename check)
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

| Folder              | Allowed contents                                                                                                                                                                                                            |
| :------------------ | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `api/`              | Connect transport, connect-query options/hooks, `EventStreamManager`. **The only place** that talks to the daemon. No raw `fetch`, no hand-built `WebSocket` URLs elsewhere.                                                |
| `components/ui/`    | Headless primitives (Radix + Tailwind tokens). Zero domain logic, no API imports.                                                                                                                                           |
| `platform/`         | Portable multi-window host abstractions (`window-spec`, `window-bus`, `window-host-provider`, `window-dialog`, `window-pane`). Encapsulates Web-only `iframe`/`BroadcastChannel` hosting behind native-portable interfaces. |
| `features/<slice>/` | Domain slices: `sessions/`, `asks/`, `accounts/`, `transcript/`, `terminal/`, `workspace/`, `settings/`, `inspector/`. May use `api/`, `components/ui/`, and `platform/`, not other slices' internals.                      |
| `routes/`           | TanStack Router route groups (`(main)/`, `(settings)/`, `(inspector)/`): window lifecycles, route `loader`s, search validation, and composition only. Route-local private code lives in nested `_modules/` directories.     |

## Multi-Window & Native-First Rules

- **Window route groups**: Top-level windows live in TanStack Router route groups (`(main)/_main` for `/` and `/session/$sessionId`, `(settings)/settings` for `/settings/*`, and `(inspector)/inspector` for `/inspector/$sessionId/*`). Each window layout owns its `useWindowLifecycle()` (`EventStreamManager` + `WindowBus`) rather than starting global background streams in `main.tsx`.
- **Web hosting**: Secondary windows use two same-origin `iframe` presentations (ADR 0007): **dialog** (`WindowDialog` for Settings) and **embedded pane** (`WindowPane` / `SessionInspectorPane` for the session Inspector, kept mounted across internal tab `<Link>` transitions and reloaded only when `sessionId` changes). Never spawn new browser tabs or mix secondary route trees into Main's router.
- **Native portability**: Feature slices must never touch `window`, `document`, `iframe`, `BroadcastChannel`, or `location.hash` directly; always use `useWindowHost()`, `WindowPane`, and `platform/` helpers so native clients can map `OpenWindowRequest` / embedded panes directly to OS windows or split panes.

## Data flow

- Server state = connect-query caches keyed by `[clusterId, …]`. No duplicated client stores. Route `loader`s use `createQueryOptions()` helpers from `api/` with `queryClient.ensureQueryData(...)`.
- Each window's `EventStreamManager` consumes `SessionService.WatchEvents({ afterSeq })`, tracks the last
  `seq`, reconnects with jittered exponential backoff, and patches query caches. On `out_of_range`
  it invalidates and re-snapshots.
- ACP transcripts: fetch with `GetTranscript`, append live `acp_update` events, render
  `JSON.parse(update_json)` typed with `@agentclientprotocol/sdk` `SessionUpdate`. Never invent a
  parallel schema.
- ACP permission requests arrive as `AskRequest{kind: PERMISSION}` — render `options` as buttons and
  answer with `ResolveAsk({ selectedOptionId })`.

## Minimalist UX

Primary screen: a chat-first **Home** composer plus a collapsible **Project Sidebar** (project →
session tree, running/attention status, new session, project picker entry) and the selected
session's **Transcript / Terminal**. The bottom-left utility bar exposes **Settings**, **Usage &
Quota**, and cluster status. The session inspector (Changes / Context / Terminal / Files) is scoped
to the session surface as it lands. Cluster peers, agent diagnostics, account management, and
worktree analysis live in the dedicated **Settings** window (`(settings)/`) or in the CLI/MCP.

## Styling

- Tailwind v4 utilities driven by `@soramux/tokens` (`@theme inline` shadcn CSS variables:
  `--background`, `--card`, `--sidebar-*`, `--warning`, `--success`, `--diff-*`, …). shadcn/ui
  conventions (new-york), zinc palette, dark by default, Geist / Geist Mono self-hosted via
  `@fontsource-variable/*`. No hard-coded colors or spacing outside tokens.
- Shared primitives live in `components/ui/` with kebab-case filenames (`button.tsx`,
  `dropdown-menu.tsx`); prefer canonical shadcn APIs and `class-variance-authority` variants over
  bespoke component APIs.
- Accessible by default: Radix primitives, visible focus, `prefers-reduced-motion` respected.

## Naming

- **All hand-authored files and directories are lowercase kebab-case.** This applies to every
  frontend module, not only React components: components, hooks, helpers, API modules, platform
  adapters, and tests. Examples: `account-quota-panel.tsx`, `use-window-lifecycle.ts`,
  `window-host-provider.tsx`, `account-quota-panel.test.ts`. Never use PascalCase, camelCase, or
  underscore filenames such as `AccountQuotaPanel.tsx`, `useWindowLifecycle.ts`, or
  `use_window_lifecycle.ts`. `oxlint`'s `unicorn/filename-case` rule enforces this in CI.
- **Hooks use `use-<subject>.ts` on disk and `use<Subject>()` in code.** A hook module's filename
  starts with lowercase `use-`; its exported identifier starts with `use` and remains camelCase
  because JavaScript identifiers cannot contain `-`. A hook test is `use-<subject>.test.ts`.
  Components or mixed API modules may contain hooks alongside query-option helpers and keep their
  domain kebab-case name (for example `api/accounts.ts`); when a module's primary purpose is one
  hook, name it after that hook (`use-window-lifecycle.ts`).
- **Symbols keep their language convention.** React components and types stay PascalCase
  (`<AccountQuotaPanel />`, `WindowHostProvider`); hooks, functions, and values stay camelCase
  (`useWindowLifecycle`, `openWindow`). A file's kebab-case name must not be used as an identifier.
- **Acronyms are lowercased in filenames.** `ACP` becomes `acp` and `PTY` becomes `pty`: use
  `acp-transcript-panel.tsx` and `pty-terminal-panel.tsx`, never `ACPTranscriptPanel.tsx`.
- **Framework exceptions are explicit.** TanStack Router's file-based conventions (`__root.tsx`,
  `_layout` segments, `$parameter` segments, and `(group)` directories), route-private
  `_modules/` directories, and generated files (`route-tree.gen.ts`,
  `packages/proto-ts/src/gen`) keep their required names. The router's generated
  `route-tree.gen.ts` is never renamed or edited by hand.

## Route-local `_modules`

- **`_modules/` is for code that belongs to one route subtree only.** Components, hooks, utils,
  schemas, and constants used exclusively by that route or its descendants go under the nearest
  route directory as `_modules/`, for example
  `routes/(settings)/settings/_modules/quota-table.tsx` and
  `routes/(settings)/settings/_modules/use-quota-filter.ts`. The path explains ownership without
  adding a route URL segment.
- **Route files compose; `_modules/` implements.** A route file (`*.tsx`) exports `Route` and
  wires loaders, search validation, and composition. Put reusable UI/logic in `_modules/` when it
  is route-private, or in `features/<slice>/` when another route may need it.
- **The dependency direction is one-way.** Route files may import from their sibling `_modules/`;
  `_modules/` must never import its parent route file. Cross-route imports go through a feature
  slice, not another route's `_modules/`.
- **Names inside `_modules/` follow the same rules.** Files and directories are lowercase
  kebab-case (`quota-table.tsx`), hooks are `use-<subject>.ts` plus `use<Subject>()` identifiers,
  and tests sit next to the module (`use-quota-filter.test.ts`).
- **Router generation ignores `_modules`.** `routeFileIgnorePattern: "_modules"` in
  `vite.config.ts` tells TanStack Router not to create routes from these directories.

## Code conventions

- Function components + hooks; no default exports except where a tool requires them.
- Generated code (`packages/proto-ts/src/gen`, `route-tree.gen.ts`) is never edited by hand and is
  excluded from lint/format.
- Tests: vitest for pure logic (`*.test.ts` next to the code); Playwright E2E in Phase 2.
