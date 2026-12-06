# Provider Instance & Account Management (T3 Code Alignment)

> Status: Proposed · Canonical source: `docs/SPEC.md` §2.2, §5, §6.4 · Related: [ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md), [ADR 0010](../adr/0010-acp-provider-resolution-and-terminal-mode.md), [ADR 0011](../adr/0011-t3code-ux-quota-and-orchestration.md), [ADR 0012](../adr/0012-provider-instances-and-account-management.md)

This specification defines the upgraded provider-instance & account management model, protobuf contract, dual-tier home directory isolation, live authentication/version status probing, local provider auto-discovery/import, and unified **Agent Providers** Master-Detail Settings UI in `soramux`.

---

## 1. Motivation & Design Goals

Previously, `soramux` split **Settings → Accounts** and **Settings → Agents** into disconnected screens, offered only a minimal `AccountProfile` (`name`, `provider` enum, `extra_env`, boolean `auth_ready`), lacked an update RPC, lacked per-instance runtime overrides, and forced every profile into an empty `<data_dir>/profiles/<uuid>` directory that could not reuse host configuration (skills, rules, MCP settings).

This design aligns `soramux` with **T3 Code's Agent Providers (智能体提供方)** workflow while preserving soramux's ACP-native, Rust + ConnectRPC, multi-cluster-ready architecture:

1. **Unified Provider Instance model:** An `AccountProfile` represents a concrete **provider instance** bound to a canonical `provider_id` (`claude_code`, `codex`, `antigravity`, `opencode`, `cursor`, `registry:<id>`, `custom:<slug>`). A single provider may have multiple instances (e.g. `Antigravity`, `Antigravity Pro`, `Codex Personal`, `Codex Work`).
2. **Scheme A Settings IA:** Merge **Settings → Accounts** and **Settings → Agents** into a single **Settings → Providers (`智能体提供方`)** Master-Detail view. Legacy routes (`/settings/accounts`, `/settings/accounts/new`, `/settings/agents`) remain wired or redirect cleanly so existing links never break.
3. **Rich live status probing (zero token leakage):** Probe and cache binary version, update availability, authentication state (`authenticated` / `unauthenticated` / `disabled` / `error`), identity label (e.g. email/account), subscription tier (e.g. `ChatGPT Free Subscription`, `Claude Pro Subscription`, `Google account`, `API Key`), and `last_checked_unix_ms`. Fixes the Codex `config.toml` false-positive `auth_ready` bug.
4. **Dual-tier home isolation:** Support both a shared base `provider_home_dir` (e.g. `~/.codex`, `~/.claude`) and an account-dedicated `isolated_config_dir` (e.g. `<data_dir>/profiles/<id>` or custom path). Non-credential state (config, skills, rules) can be shared from `provider_home_dir` via safe symlinks while credential artifacts (`auth.json`, `.credentials.json`, etc.) remain strictly isolated in `isolated_config_dir`.
5. **Auto-bootstrap + user-triggered import:** On first run when `account_profiles` is empty, automatically create default enabled instances for locally detected built-in providers; expose an explicit `ImportLocalProviders` RPC so users can scan/import newly installed local providers at any time.
6. **Clean coexistence with ADR 0011:** All protobuf field numbers and SQLite migration numbering (`0006`) are coordinated with [ADR 0011](../adr/0011-t3code-ux-quota-and-orchestration.md) (`0005`).

---

## 2. Protobuf Contract (`proto/soramux/v1/account.proto` & `session.proto`)

All additions are strictly additive (`pnpm proto:lint` and `buf breaking` clean):

### 2.1 `account.proto`

- **New enum `AccountAuthState`:**
  - `ACCOUNT_AUTH_STATE_UNSPECIFIED = 0`
  - `ACCOUNT_AUTH_STATE_AUTHENTICATED = 1`
  - `ACCOUNT_AUTH_STATE_UNAUTHENTICATED = 2`
  - `ACCOUNT_AUTH_STATE_DISABLED = 3`
  - `ACCOUNT_AUTH_STATE_ERROR = 4`
- **New message `AccountStatus`:**
  - `profile_id = 1`, `auth_state = 2`, `identity_label = 3`, `subscription_tier = 4`, `auth_source = 5`, `binary_version = 6`, `latest_version = 7`, `update_available = 8`, `last_checked_unix_ms = 9`, `error_message = 10`.
- **Extended `AccountProfile`** (field `9` matches ADR 0011):
  - `string short_badge = 9;` (1–4 char badge)
  - `string provider_id = 10;` (canonical `ProviderId` string)
  - `bool enabled = 11;` (default `true`)
  - `bool usage_access_enabled = 12;` (default `true`)
  - `string executable_path = 13;` (optional per-instance binary override)
  - `string provider_home_dir = 14;` (optional base/shared provider home)
  - `repeated string launch_args = 15;` (optional extra CLI args)
  - `AccountStatus status = 16;` (read-only latest probed status, populated from `redb` cache)
- **Extended `ListAccountsRequest`:**
  - `string provider_id_filter = 2;`
  - `bool enabled_only = 3;` (default `false` returns all profiles)
- **Extended `CreateAccountProfileRequest`** (field `4` matches ADR 0011):
  - `string short_badge = 4;`
  - `string provider_id = 5;`
  - `optional bool enabled = 6;`
  - `optional bool usage_access_enabled = 7;`
  - `string executable_path = 8;`
  - `string provider_home_dir = 9;`
  - `string isolated_config_dir = 10;`
  - `repeated string launch_args = 11;`
- **New `UpdateAccountProfileRequest`** (fields `1..=3` match ADR 0011):
  - `profile_id = 1`, `optional string name = 2`, `optional string short_badge = 3`
  - `optional bool enabled = 4`, `optional bool usage_access_enabled = 5`
  - `optional string executable_path = 6`, `optional string provider_home_dir = 7`, `optional string isolated_config_dir = 8`
  - `bool replace_launch_args = 9`, `repeated string launch_args = 10`
  - `bool replace_extra_env = 11`, `map<string, string> extra_env = 12`
- **New RPCs on `AccountService`** (operator-only; rejected for scoped agent tokens in `soramux-core::auth`):
  - `UpdateAccountProfile(UpdateAccountProfileRequest) returns (AccountProfile)`
  - `CheckAccountStatus(CheckAccountStatusRequest) returns (AccountStatus)`
  - `CheckAllAccountStatuses(CheckAllAccountStatusesRequest) returns (CheckAllAccountStatusesResponse)`
  - `ImportLocalProviders(ImportLocalProvidersRequest) returns (ImportLocalProvidersResponse)`

### 2.2 `session.proto`

- **`DaemonEvent.payload`** (field `21` reserved for ADR 0011 `delegated_task_updated`):
  - `AccountStatus account_status_updated = 22;`

---

## 3. Storage Schema (`soramux-storage`)

### 3.1 SQLite Migration `0006_provider_instances_and_account_config.sql`

Adds columns to `account_profiles`:

- `short_badge TEXT NOT NULL DEFAULT ''` _(Note: shared with ADR 0011's `0005`; when merging `0005` and `0006`, remove the duplicate `short_badge` `ALTER TABLE` statement from `0006`.)_
- `provider_id TEXT NOT NULL DEFAULT ''` (backfilled from `provider` for existing rows)
- `enabled INTEGER NOT NULL DEFAULT 1`
- `usage_access_enabled INTEGER NOT NULL DEFAULT 1`
- `executable_path TEXT NOT NULL DEFAULT ''`
- `provider_home_dir TEXT NOT NULL DEFAULT ''`
- `launch_args_json TEXT NOT NULL DEFAULT '[]'`

### 3.2 Hot Cache (`redb` `account_status_v1`)

- New `redb` table `account_status_v1` (`&str` `profile_id` → protobuf-encoded `AccountStatus`).
- Pure trait `AccountStatusCacheStore` in `soramux-core::storage` implemented by `HotStore`.
- Cleared automatically on `DeleteAccountProfile`.

---

## 4. Dual-Tier Home Isolation & Per-Instance Runtime Plumbing (`soramux-runtime`)

### 4.1 Sharing Base State While Isolating Credentials

When an instance configures both `provider_home_dir` (e.g. `~/.codex` or `~/.claude`) and `isolated_config_dir` (e.g. `<data_dir>/profiles/<id>` or `~/.codex-soramux/personal`):

1. `soramux-runtime` ensures `isolated_config_dir` exists with mode `0700` on Unix.
2. **Path safety:** Reject `provider_home_dir == isolated_config_dir` (if identical, treat as direct home without symlinking), and never follow symlinks that escape or form cycles.
3. For each top-level entry in `provider_home_dir` that is **not** in `provider_auth_filenames(provider)` and **not** already present in `isolated_config_dir`, create a symlink inside `isolated_config_dir` pointing to the corresponding entry in `provider_home_dir` (non-destructive: never overwrites an existing file/dir in `isolated_config_dir`).
4. **Isolated credential files (never symlinked from `provider_home_dir`):**
   - **Codex:** `auth.json`, `sessions`, `.soramux-rate-limit.json`
   - **Claude Code:** `.credentials.json`, `.claude.json`, `credentials.json`, `projects`, `.soramux-rate-limit.json`
   - **Antigravity:** `antigravity-cli`, `.soramux-rate-limit.json` (plus `.gemini/oauth_creds.json` / `.gemini/google_accounts.json` when inside `.gemini`)
   - **OpenCode:** `auth.json`, `.soramux-rate-limit.json`
   - **Cursor:** `auth.json`, `.cursor`, `.soramux-rate-limit.json`
5. **Codex `config.toml`:** Only write `cli_auth_credentials_store = "file"` if `config.toml` does not already exist in `isolated_config_dir` (and do not count `config.toml` alone as `auth_ready`!).

### 4.2 Per-Instance Executable Path & Launch Args

- If `profile.executable_path` is non-empty, `SessionActor` / capability probing / status probing uses it as the program override (for native ACP/CLI providers or via `CODEX_PATH` / command program substitution, validated to contain no NUL bytes).
- If `profile.launch_args` is non-empty, they are appended to the resolved command argv before spawning.
- If `profile.enabled == false`, `SessionSupervisor` rejects new session launches for that profile with `FAILED_PRECONDITION`.
- If `profile.usage_access_enabled == false`, `UsageScannerActor` skips JSONL scanning for that profile and `AccountQuotaActor` skips background quota probing for it.

---

## 5. Live Account & Version Status Probing (`soramux-runtime` + `soramux-daemon`)

A dedicated `ProviderStatusProber` (in `soramux-runtime`, invoked by `AccountQuotaActor` in `soramux-daemon`) probes each instance with bounded timeouts (5 s per command) and **never logs or returns raw tokens**:

| Provider                        | Auth Artifact / Identity Extraction                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | Version Probe                                      |
| :------------------------------ | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------- |
| **Codex (`codex`)**             | Inspect `<isolated_config_dir>/auth.json` (only `auth.json` or `OPENAI_API_KEY`/`CODEX_API_KEY` counts as authenticated — fixes `config.toml` false positive). Decode non-secret JWT payload claims (`email`, `https://api.openai.com/auth.chatgpt_plan_type`) to format e.g. `user@example.com` + `ChatGPT Free/Plus/Pro Subscription`.                                                                                                                                                                                                                                                                               | `<exe or codex> --version`                         |
| **Claude Code (`claude_code`)** | Inspect `<isolated_config_dir>/.credentials.json` / `.claude.json` (extract `oauthAccount.emailAddress`, `claudeAiOauth.subscriptionType` / `rateLimitTier` without exposing access/refresh tokens) or `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN`.                                                                                                                                                                                                                                                                                                                                                                   | `<exe or claude> --version`                        |
| **Antigravity (`antigravity`)** | Run `agy usage --json` (login is in the OS keyring; `status: SUCCESS` ⇒ authenticated, "not logged in" ⇒ unauthenticated). The account email is parsed from the startup log (`--log-file`, `OAuth: authenticated successfully as …`) and the subscription name from `_meta.antigravity.tier.name` of an `agy acp` `session/new` response (read through the ACP SDK). Only when the CLI is inconclusive: inspect `<isolated_config_dir>/.gemini/google_accounts.json` or `oauth_creds.json` / `antigravity-cli` or `GEMINI_API_KEY` / `GOOGLE_API_KEY`; extract active Google account email & `"Google account"` label. | `<exe or agy> --version`                           |
| **OpenCode (`opencode`)**       | Inspect `<isolated_config_dir>/auth.json` or `OPENCODE_API_KEY`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | `<exe or opencode> --version`                      |
| **Cursor (`cursor`)**           | Inspect `<isolated_config_dir>/auth.json` or `CURSOR_API_KEY`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `<exe or cursor-agent> --version`                  |
| **Registry / Custom**           | Check `extra_env` credentials or agent config dir presence.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Optional `--version` when `executable_path` is set |

- When `profile.enabled == false`, `status.auth_state` is reported as `ACCOUNT_AUTH_STATE_DISABLED` without spawning subprocesses.
- `CheckAllAccountStatuses` probes profiles concurrently (bounded concurrency = 4), caches results in `redb` (`account_status_v1`), updates `account_profiles.auth_ready` in SQLite when changed, and broadcasts `DaemonEvent.account_status_updated`.

---

## 6. Auto-Bootstrap & User-Triggered Local Provider Import

- **Startup Auto-Bootstrap:** On daemon startup (or on first `ListAccounts` when `account_profiles` is completely empty), run `import_local_providers(dry_run = false)` once:
  - Scans the 5 built-in providers (`claude_code`, `codex`, `antigravity`, `opencode`, `cursor`) for installed CLI binaries on `PATH` or existing default host config dirs (`~/.claude`, `~/.codex`, `~/.gemini`, `~/.config/opencode`, `~/.cursor`).
  - For each detected provider that does not yet have any profile, creates a default enabled `AccountProfile` (e.g. name `"Claude"`, `"Codex"`, `"Antigravity"`, `"OpenCode"`, `"Cursor"`), sets `provider_home_dir` to the detected host dir (if it exists), and prepares its isolated home dir.
- **User-Triggered Import (`ImportLocalProviders` RPC):**
  - Available in Web UI ("扫描本机提供方" / "Import local providers") and CLI (`soramux account import`).
  - Safe and idempotent: never overwrites or duplicates providers that already have a profile; returns `{ imported, skipped_provider_ids }`.

---

## 7. Web UI — Unified Agent Providers Master-Detail View (Scheme A)

Replaces the disconnected Accounts + Agents pages with a cohesive T3-Code-style Master-Detail layout in `packages/web-ui/src/features/settings/providers/`:

1. **Settings Navigation (`settings-window-shell.tsx`):**
   - Merge **Accounts** + **Agents** nav entries into **Agent Providers (`智能体提供方`)** pointing to `/settings/accounts` (keep `/settings/agents` redirecting or rendering the same view with the Registry/Catalog drawer open so deep links remain valid).
   - Expand the settings content container (`max-w-5xl`) on the Providers page so the Master-Detail split has comfortable breathing room.
2. **Top Toolbar:**
   - Left: Title `智能体提供方` + `[+]` quick-add icon button.
   - Right: `导入本机` (Import local providers), `全部检查` (Check all statuses with spinner), and `↻ 检查时间: 刚刚` (relative time from latest `last_checked_unix_ms`).
3. **Left Master List (`w-[280px]`):**
   - Lists all `AccountProfile` instances (grouped/sorted deterministically; supports multiple instances per provider).
   - Each row displays: `AgentLogo`, display name, version (`v0.173.0`) + update indicator (`↑` when `updateAvailable`), status subtitle (`已认证 · ChatGPT Free Subscription` / `未认证` / `已停用`), and right-side **Enable/Disable `Switch`** (calls `UpdateAccountProfile`).
   - Footer button: `+ 添加提供方` (opens **Add Provider Dialog** with 3 tabs: **内置提供方实例 (Built-in Instance)**, **ACP Registry**, and **自定义智能体 (Custom Agent)**, consolidating the old `AgentsSettingsSection` cleanly).
4. **Right Detail Pane:**
   - **Header:** `AgentLogo` + display name + version + single-instance refresh button (`↺` → `CheckAccountStatus(force = true)`) + Delete button (with confirmation dialog & `wipeConfigDir` checkbox).
   - **状态 (Status):** Displays `已认证身份: <identityLabel> · <subscriptionTier>` (or unauthenticated/error banner), ACP adapter resolution status & one-click adapter install button (reusing existing `AdapterInstallRow`), and an **在终端中登录 (Sign in via Terminal)** button that launches an isolated `TERMINAL` session bound to this `profileId`.
   - **显示名称 (Display Name):** Inline-editable `name` + `short_badge` badge editor.
   - **用量访问 (Usage Access):** `Switch` (`读取其会话历史。`) controlling `usageAccessEnabled`.
   - **运行环境 (Runtime Environment):**
     - **可执行文件路径 (`executablePath`)**
     - **Provider 主目录路径 (`providerHomeDir`)** — dynamically labeled (`CODEX_HOME 路径` / `CLAUDE_CONFIG_DIR 路径` / `GEMINI_HOME 路径` / `XDG_CONFIG_HOME 路径`)
     - **独立主目录路径 (`isolatedConfigDir`)** — with clear helper copy explaining shared base state + isolated auth
     - **启动参数 (`launchArgs`)**
     - **高级：额外环境变量 (`extraEnv`)** — collapsible key-value editor with masked secret values
   - Save / Reset bar (or auto-save on toggle + explicit Save for text fields with dirty-state indicator).
5. **Event Stream Integration (`event-stream.ts`):**
   - Handle `accountStatusUpdated` events to live-patch the `listAccounts` query cache across windows.
   - Filter disabled profiles (`!account.enabled`) out of the composer's `AgentModelPicker`.

---

## 8. Execution Waves & Verification

- **Wave 0 (Leader):** Spec + ADR 0012 + `proto/` + `pnpm proto:gen` + `soramux-core` + `soramux-storage` migration `0006` + `HotStore` `account_status_v1`.
- **Wave 1 (Parallel Codex Workers via `delegate_task` with `isolation: "worktree"`):**
  - **Slice A (`soramux-runtime`):** Dual-tier home preparation (`prepare_isolated_profile_dir`), `ProviderStatusProber` (auth identity + subscription tier + binary version, fixing Codex `config.toml` bug), unit tests.
  - **Slice B (`soramux-daemon` + `soramux-sdk` + `soramux-cli`):** `AccountQuotaActor` (`UpdateProfile`, `CheckStatus`, `CheckAllStatuses`, `ImportLocalProviders`, startup auto-bootstrap), `AccountRpc`, `UsageScannerActor` `usage_access_enabled` gating, `SessionSupervisor`/`SessionActor` `enabled`/`executable_path`/`launch_args`/dual-tier home plumbing, SDK methods + CLI `account` subcommands, tests.
  - **Slice C (`packages/web-ui`):** Merged Agent Providers Master-Detail settings UI (Scheme A), Add Provider dialog (Built-in / ACP Registry / Custom Agent), API hooks + `EventStreamManager` `accountStatusUpdated`, Paraglide `en` + `zh` copy, vitest tests.
- **Wave 2 (Leader):** Merge all slices, code review, run full `AGENTS.md` gates (`cargo fmt`, `cargo clippy`, `cargo test`, `cargo xtask ledger`, `pnpm proto:lint`, `pnpm build && pnpm typecheck && pnpm lint && pnpm knip && pnpm test && pnpm format:check`).
