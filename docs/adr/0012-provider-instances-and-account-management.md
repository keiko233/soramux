# ADR 0012: Unified provider instances, dual-tier home isolation, and live account status management

## Context

`soramux` currently separates **Settings → Accounts** from **Settings → Agents**, models `AccountProfile` with only `(name, provider, isolated_config_dir, extra_env, auth_ready)`, provides no `UpdateAccountProfile` RPC, exposes no delete action in the Web UI, and performs only a coarse file-existence check for `auth_ready` (which falsely marks newly created Codex profiles as `auth_ready = true` because `create_profile` writes `config.toml`). Furthermore, forcing every profile into an empty `<data_dir>/profiles/<uuid>` directory prevents users from reusing host CLI settings (skills, rules, MCP config) while isolating credentials across multiple accounts of the same provider.

The detailed architecture is documented in [docs/architecture/provider-instance-and-account-management.md](../architecture/provider-instance-and-account-management.md). `docs/adr/README.md` requires an ADR for all protobuf contract changes.

## Decision

We will evolve `AccountProfile` into a first-class **Provider Instance** model aligned with T3 Code's Agent Providers UX while preserving soramux's ACP-native, multi-cluster-ready architecture and clean coexistence with [ADR 0011](./0011-t3code-ux-quota-and-orchestration.md):

1. **Additive Protobuf Contract (`proto/soramux/v1/account.proto`, `session.proto`):**
   - Add `AccountAuthState` enum and `AccountStatus` message (`auth_state`, `identity_label`, `subscription_tier`, `auth_source`, `binary_version`, `latest_version`, `update_available`, `last_checked_unix_ms`, `error_message`).
   - Extend `AccountProfile` (matching ADR 0011's `short_badge = 9` and starting ADR 0012 fields at `10`): `provider_id = 10`, `enabled = 11`, `usage_access_enabled = 12`, `executable_path = 13`, `provider_home_dir = 14`, `launch_args = 15`, `status = 16`.
   - Extend `ListAccountsRequest` (`provider_id_filter = 2`, `enabled_only = 3`) and `CreateAccountProfileRequest` (`short_badge = 4`, `provider_id = 5`, `enabled = 6`, `usage_access_enabled = 7`, `executable_path = 8`, `provider_home_dir = 9`, `isolated_config_dir = 10`, `launch_args = 11`).
   - Add `UpdateAccountProfile`, `CheckAccountStatus`, `CheckAllAccountStatuses`, and `ImportLocalProviders` RPCs to `AccountService` (operator-only; denied to scoped agent tokens).
   - Add `DaemonEvent.account_status_updated = 22` (reserving `21` for ADR 0011's `delegated_task_updated`).
2. **Hybrid Storage (`soramux-storage`):**
   - Add SQLite migration `0006_provider_instances_and_account_config.sql` (reserving `0005` for ADR 0011) storing `short_badge`, `provider_id`, `enabled`, `usage_access_enabled`, `executable_path`, `provider_home_dir`, and `launch_args_json`.
   - Add `redb` table `account_status_v1` (via `AccountStatusCacheStore` in `soramux-core`) for fast, non-blocking caching of `AccountStatus` snapshots.
3. **Dual-Tier Home Isolation & Per-Instance Runtime Overrides (`soramux-runtime` + `soramux-daemon`):**
   - Support sharing non-credential configuration from `provider_home_dir` into `isolated_config_dir` via safe symlinks while keeping credential files (`auth.json`, `.credentials.json`, etc.) strictly isolated inside `isolated_config_dir`.
   - Honor per-instance `executable_path`, `launch_args`, `enabled` (blocks session launches when disabled), and `usage_access_enabled` (gates `UsageScannerActor` and background quota probes).
4. **Live Status Probing & Local Provider Bootstrap/Import:**
   - Implement `ProviderStatusProber` to extract binary version, auth state, non-secret identity label (email/account), and subscription tier without ever logging or returning tokens, fixing the Codex `config.toml` false-positive bug.
   - Auto-bootstrap default instances for detected local built-in providers when `account_profiles` is empty on startup, and support explicit user-triggered `ImportLocalProviders`.
5. **Unified Master-Detail Settings UI (Scheme A):**
   - Merge **Settings → Accounts** and **Settings → Agents** into a unified **Agent Providers (`智能体提供方`)** Master-Detail page with per-instance enable switches, live status/version display, interactive terminal login, runtime environment fields, and an integrated `+ Add Provider` dialog covering Built-in Instances, ACP Registry, and Custom Agents.

## Alternatives considered

1. **Keep Settings → Accounts and Settings → Agents as two separate pages (Scheme B).**
   - _Why it lost:_ Forces users to switch between two pages to understand which agent adapters are installed versus which accounts are authenticated and enabled. Merging them matches T3 Code's intuitive single-surface model while still keeping ACP Registry and Custom Agent management accessible under `+ Add Provider`.
2. **Store `AccountStatus` in SQLite `account_profiles` columns.**
   - _Why it lost:_ Status checks run frequently and concurrently; storing volatile probe snapshots in `redb` (`account_status_v1`) matches the existing `quota_cache_v1` and `capabilities_cache_v1` hybrid storage architecture (ADR 0003) and avoids SQLite write contention.

## Consequences

- **Positive:**
  - Users can manage multiple accounts per provider, toggle instances on/off, share base host configs while isolating auth credentials, and inspect real auth identities and CLI versions in one Master-Detail view.
  - Field numbers and migration numbering (`0006`) avoid wire collisions with ADR 0011 (`0005`).
- **Negative / Obligations:**
  - When merging ADR 0011 (`0007_orchestration_runtime_mode.sql`) and ADR 0012 (`0006_provider_instances_and_account_config.sql`), keep `short_badge` in `0006` and drop the duplicate `ALTER TABLE account_profiles ADD COLUMN short_badge` line from ADR 0011's migration.
  - Provider auth artifact formats (Codex `auth.json`, Claude `.credentials.json`, Antigravity `.gemini/google_accounts.json`) may evolve upstream; parsers must degrade gracefully to `authenticated` without identity/tier rather than failing.

## Status

`Proposed` — extends [ADR 0009](./0009-dynamic-agent-capability-discovery.md), [ADR 0010](./0010-acp-provider-resolution-and-terminal-mode.md), and coordinates with [ADR 0011](./0011-t3code-ux-quota-and-orchestration.md).

## Date

`2026-12-03`
