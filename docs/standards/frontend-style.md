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
Radix UI primitives · `@inlang/paraglide-js` for type-safe i18n (`messages/{en,zh}.json` compiled to `src/paraglide/`) · `@agentclientprotocol/sdk` types for ACP transcripts · `xterm.js` for
Terminal sessions and operator shells · `react-hook-form` + `zod` for forms.

Banned: `openapi-typescript`, `openapi-fetch`, `openapi-react-query`, `rspc` (checked by
`cargo xtask ledger`), 1-second JSON polling of any kind.

## Layering (`packages/web-ui/src`)

| Folder              | Allowed contents                                                                                                                                                                                                                                                        |
| :------------------ | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `api/`              | Connect transport, connect-query options/hooks, `EventStreamManager`. **The only place** that talks to the daemon. No raw `fetch`, no hand-built `WebSocket` URLs elsewhere.                                                                                            |
| `components/ui/`    | Headless primitives (Radix + Tailwind tokens). Zero domain logic, no API imports.                                                                                                                                                                                       |
| `platform/`         | Portable multi-window host abstractions (`window-spec`, `window-bus`, `window-bridge`, `window-host-provider`, `window-dialog`, `window-pane`, `locale`). Encapsulates Web-only `iframe`/`BroadcastChannel`/`MessageChannel` hosting behind native-portable interfaces. |
| `features/<slice>/` | Domain slices: `sessions/`, `asks/`, `accounts/`, `transcript/`, `terminal/`, `workspace/`, `settings/`, `inspector/`, `dock/`. May use `api/`, `components/ui/`, and `platform/`, not other slices' internals.                                                         |
| `routes/`           | TanStack Router route groups (`(main)/`, `(settings)/`, `(inspector)/`): window lifecycles, route `loader`s, search validation, and composition only. Route-local private code lives in nested `_modules/` directories.                                                 |

## Multi-Window & Native-First Rules

- **Window route groups**: Top-level windows live in TanStack Router route groups (`(main)/_main` for `/` and `/session/$sessionId`, `(settings)/settings` for `/settings/*`, `(inspector)/inspector` for `/inspector/$sessionId/*`, and `(popout)/window/$windowId` for `window.open` dock pop-outs). Each window layout owns its `useWindowLifecycle()` rather than starting global background streams in `main.tsx`.
- **Single event stream**: `useWindowLifecycle()` wires `EventHub` (`src/api/event-hub.ts`) so the whole browser origin shares one `WatchEvents` connection across Main, Settings, the legacy Inspector iframe, and pop-outs; `useWindowEvents()` keeps the window-local subscription API. Never add a second `WatchEvents` stream per panel or per window.
- **Web hosting**: In-window panels (including the session Inspector surfaces) render directly in Main through `features/dock/` (`DockviewReact` + `WorkspaceLayoutStorage`), not in per-panel iframes. Secondary windows retain two same-origin `iframe` presentations (ADR 0007): **dialog** (`WindowDialog` for Settings) and the legacy **embedded pane** (`WindowPane` for `/inspector/$sessionId/*`). `window.open` pop-outs use `/(popout)/window/$windowId` and the `WindowBridge` `MessageChannel` (bearer token in memory, never in the URL). Never spawn new browser tabs or mix secondary route trees into Main's router.
- **Prompt dispatch**: `ChangesPanel` Commit / Create PR actions call `useSessionPromptDispatch()` first. When docked in Main a `SessionPromptProvider` sends `SessionService.SendPrompt` directly; when hosted in a pop-out or iframe the panel falls back to `postInspectorPrompt()`, which travels over `WindowBridge` / `WindowBus` to the owning Main window.
- **Native portability**: Feature slices must never touch `window`, `document`, `iframe`, `BroadcastChannel`, or `location.hash` directly; always use `useWindowHost()`, `WindowPane`, `useWindowEvents()`, `WindowBridge`, and `platform/` helpers so native clients can map `OpenWindowRequest` / embedded panes directly to OS windows or split panes.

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

Primary screen: a chat-first **Home** composer plus a collapsible **Project Sidebar** and the
selected session's **Transcript / Terminal**. The sidebar is a flat, recency-sorted list of
two-line session cards (title + time; project badge, project name, branch, agent logo), not a
per-project tree. A filter menu next to the search box (search, add project, all projects,
per-project and "No project" multi-select; persisted in `localStorage`) chooses which projects
are shown. Sessions needing input are called out by the amber `Needs attention` section and the
card's amber `Needs input` label.
The bottom-left utility bar exposes **Settings**, **Usage & Quota**, and cluster status. Cluster
peers, agent diagnostics, account management, and worktree analysis live in the dedicated
**Settings** window (`(settings)/`) or in the CLI/MCP.

- **No decorative indicators**: do not add dots, bullets, badges, or other marks (e.g. status
  dots, `·` separators) to a surface unless this document specifies them. State is conveyed by
  the specified text labels, pills, or colours above; new indicators need a spec change here
  first.
- **Settings window**: the Web host is a responsive shadcn `Dialog` (approx. `960×640`, Esc/close)
  containing the same-origin `(settings)` iframe. Inside the frame, use a two-column layout:
  a `220px` sidebar-coloured nav (`General`, `Accounts`, `Agents`, `Peers`, `Worktrees`) with
  TanStack `<Link>` active highlighting, plus a scrollable content column whose page title and
  one-line description come from the route. On narrow widths the nav becomes a horizontal scroll
  row. Sections use shadcn Cards, form controls, tables, and Switches rather than bespoke panels.
- **Session strip**: the top strip carries the collapsed-sidebar toggle (only when collapsed), new
  session, a centred `project / session title` with a status pill, and the inspector toggle.
  Map session state to `Running`, `Needs approval` (amber, pulsing), `Stopped`, or `Error`; keep the
  composer's Stop control available while a turn is in flight, including `WAITING_ASK`.
- **Session inspector**: scoped to the session surface and toggled per window by
  `useSessionInspector` (`localStorage` with `try/catch`, ⌘I, panel menu). In Main it is a dock
  group inside `DockWorkspace` with Changes/Context/Terminal/Files panels (`features/dock/` +
  `features/inspector/`); closing the inspector maximizes the transcript group. The legacy
  `(inspector)` iframe route remains for `WindowPane` hosts. The Terminal panel always connects
  `/ws/pty` with `PTY_KIND_TERMINAL` (ADR 0010 §5.3), including on ACP and legacy PTY sessions.
- **Transcript**: centred at `max-width: 760px`. User messages are right-aligned muted bubbles;
  agent text is rendered as plain markdown-ish prose without adding a markdown dependency. Fold
  consecutive tool calls into collapsible `Explored N files` / `Ran N commands` / `Edited N files`
  groups that show each tool's kind and title/path. Edit calls with ACP diffs render as diff cards
  with a file path, `+/-` counts, and coloured lines. Plans/thoughts/usage stay visually subtle.
  Auto-scroll to the bottom only while the reader is near it; otherwise show **Jump to latest**.
- **Asks and composer**: render pending asks/permission requests for the session docked above the
  composer as an amber card wired to `ResolveAsk` (permission options as buttons,
  elicitation/custom answers as form controls). The composer supports Enter to send and
  Shift+Enter for a newline, disables sending for stopped sessions, shows a provider chip, exposes
  ACP modes from `session.acpInitJson` via `SetSessionMode`, and swaps its Send button for
  Stop (`CancelPrompt`) while the agent is running. The `+` attachment control uploads through
  `UploadAttachment`; pasted/dropped files and `@` workspace
  mentions insert atomic inline pills (`[Image: …; ref=att_…]`, `[File: …; ref=att_…]`,
  `@relative/path`) into the rich `contentEditable` prompt editor. Attachment previews use
  `GetAttachment` (images via cached object URLs) and the transcript renders folded
  `soramux-attachment://` / `soramux-workspace://` resource links as preview strips. All
  composer/attachment API access stays in `src/api/` (`attachments.ts`, `workspace.ts`).
- **Session bodies**: ACP sessions render `AcpTranscriptPanel` plus the composer; standalone
  `AGENT_TRANSPORT_TERMINAL` sessions render `PtyTerminalPanel` (`PTY_KIND_TERMINAL`); legacy
  explicit `AGENT_TRANSPORT_PTY` sessions render `PtyTerminalPanel` (`PTY_KIND_AGENT`).
- **Home composer agent picker**: select catalog rows by `providerId` (not the `AgentProvider`
  enum; several `custom:*` rows share `AGENT_PROVIDER_CUSTOM`). Keep the "Custom command" option
  UI-local, key saved model/effort/profile choices by `providerId`, and show `installHint` for
  unavailable agents. When an agent lacks ACP, offer **Install / Prepare ACP adapter** and
  **Switch to Terminal mode** (a standalone `AGENT_TRANSPORT_TERMINAL` session in the chosen
  project/worktree, optionally with the selected profile). Before `CreateSession` for a
  `resolutionSource === RUNNER` agent, run the async `InstallAgentAdapter` preflight and render
  `adapter_install_updated` progress until `COMPLETED`/`FAILED`.
- **Settings → Agents**: catalog rows keyed by `providerId` show resolution source, default
  transport, `installHint`, and an Install adapter action with live progress; also expose
  Reload config, simple custom-agent add/remove, and an optional minimal registry sync/list.

## Styling

- Tailwind v4 utilities driven by `@soramux/tokens` (`@theme inline` shadcn CSS variables:
  `--background`, `--card`, `--sidebar-*`, `--warning`, `--success`, `--diff-*`, …) and the
  **Sora / Zinc** design language: dark-only zinc surfaces separated by fill steps
  (`--bg`, `--side`, `--s1`–`--s4`) instead of outlines or hairlines, text steps `--tx`/`--tx2`/
  `--tx3`, a single zinc accent (`--ac`), and `--ok`/`--warn`/`--err` reserved for state. Radius
  is `0` everywhere; the only visible outline is the 2px focus ring. Spacing follows the 4px
  scale (4·8·12·16·24·32·48); Geist / Geist Mono are self-hosted via `@fontsource-variable/*`.
  No hard-coded colors or spacing outside tokens.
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
- Generated code (`packages/proto-ts/src/gen`, `route-tree.gen.ts`, `packages/web-ui/src/paraglide`) is never edited by hand and is
  excluded from lint/format.
- Tests: vitest for pure logic (`*.test.ts` next to the code); Playwright E2E in Phase 2.
