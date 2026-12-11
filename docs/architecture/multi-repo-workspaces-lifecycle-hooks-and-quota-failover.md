# Multi-Repository Workspaces, `soramux.toml` Lifecycle Hooks & Quota Auto-Failover

> Status: Proposed (ADR 0019) · Canonical source: `docs/SPEC.md` §2.2, §3, §5, §6 · Related: [ADR 0004](../adr/0004-worktree-dotdir-standard.md), [ADR 0011](../adr/0011-t3code-ux-quota-and-orchestration.md), [ADR 0012](../adr/0012-provider-instances-and-account-management.md), [ADR 0015](../adr/0015-agent-tool-integration-modes.md)

This specification closes four structural gaps between `soramux` and **T3 Code (`v0.1.12–v0.1.15`)** / **Orca (`v1.4.x`)** in day-to-day polyrepo engineering and long-running unattended reliability:

1. **Multi-repository projects & submodule-aware worktrees** (plus live `HandoffToWorktree` and CoW clone acceleration).
2. **Checked-in `soramux.toml` project lifecycle hooks, 1-click project actions, and deterministic per-worktree port/env isolation** (with Trust-On-First-Use SHA-256 script approval).
3. **Daemon-enforced Quota 429 Auto-Failover & Quota-Reset Auto-Resume** (resolving `packages/web-ui/src/routes/(main)/_main/_modules/quota-dialog.tsx:383` `TODO(wave-2)`).
4. **Expanded built-in 25+ CLI/ACP provider preset catalog & ACP v2 capability negotiation.**

---

## 1. Multi-Repository Projects & Advanced Worktree Topologies

### 1.1 Project Topologies (`ProjectKind`)

Today, `Project` assumes `1 project == 1 git repository` (`Project.is_git_repo` is false for a parent directory holding `api/` and `web/`). Extend `Project` to support three topologies:

1. **`PROJECT_KIND_SINGLE_REPO` (Default):** Current behavior; worktrees live at `<repo_root>/.worktree/<slug>/`.
2. **`PROJECT_KIND_MULTI_REPO_DIR`:** A plain parent folder containing multiple child Git repositories up to depth 2 (e.g. `shop/backend`, `shop/frontend`, `shop/packages/contracts`), respecting `ignore_repositories` in `soramux.toml`.
   - When `CreateSession{create_worktree: true}` runs, `WorktreeManagerActor` creates an umbrella workspace directory `<project_root>/.worktree/<slug>/`, creates linked Git worktrees for each discovered child repository at `<project_root>/.worktree/<slug>/<rel_repo_path>`, and symlinks/copies top-level non-repo workspace files (`pnpm-workspace.yaml`, `soramux.toml`, `AGENTS.md`).
3. **`PROJECT_KIND_WORKSPACE` (`.code-workspace` & Tracked External Repos):**
   - Operator explicitly attaches up to `64` external repository roots (`AddProjectRepository` / `.code-workspace` import; never auto-granted without operator action).
   - `GetGitStatus` and `GetGitDiff` prefix multi-repo file paths with `<repo_alias>/` (and populate `GitFileChange.repo_alias`) so `ChangesPanel` groups diffs cleanly per repository!
4. **Submodule Policy (`worktree_submodules = "none" | "top_level" | "recursive"`):**
   - Configurable per project; initializes submodules inside the worktree via `git submodule update --init` without detaching unintended nested worktrees.

### 1.2 Fast CoW Worktree Acceleration & Live `HandoffToWorktree`

- **CoW Reflink Seeding:** On filesystems supporting Copy-on-Write clones (`APFS` `clonefile` on macOS, `Btrfs`/`XFS` `FICLONE` on Linux), optional `seed_untracked_caches = ["node_modules"]` reflinks dependencies into `.worktree/<slug>/` in `< 200 ms` with zero extra disk usage until mutated.
- **Live Checkout → Worktree Handoff (`SessionService.HandoffToWorktree` & MCP `soramux_worktree_handoff`):**
  - When a session starts in the primary checkout (`is_worktree = false`) for quick exploration and grows into a risky multi-file refactor, the operator (or agent via MCP approval) calls `HandoffToWorktree{branch_name}`.
  - `WorktreeManagerActor` creates `<repo_root>/.worktree/<slug>`, transfers uncommitted working-tree changes via temporary `git stash create` → `git apply --3way`, updates `Session.working_dir` / `is_worktree = true`, runs `soramux.toml` `post_create`, and resumes the ACP session seamlessly in the new directory!

---

## 2. Checked-In `soramux.toml` Lifecycle Hooks, Port Offsets & TOFU Security

### 2.1 `soramux.toml` Schema

Checked into `<project_root>/soramux.toml`:

```toml
version = 1
ignore_repositories = ["vendor/legacy"]

[worktree]
branch_prefix = "smux/"
submodules = "none" # "none" | "top_level" | "recursive"
# Deterministic port block reservation: each active worktree gets a unique slot index (1..64)
# exposing SORAMUX_PORT_SLOT=N and SORAMUX_PORT_<NAME> = base + N * stride.
port_stride = 10

[worktree.ports]
WEB = 3000      # Worktree slot 1 -> SORAMUX_PORT_WEB=3010, slot 2 -> 3020
API = 8080      # Worktree slot 1 -> SORAMUX_PORT_API=8090, slot 2 -> 8100

[hooks]
post_create = ["cp -n .env.example .env || true", "pnpm install --prefer-offline"]
pre_remove = ["docker compose -p smux-${SORAMUX_WORKTREE_SLUG} down -v || true"]

[actions.dev]
label = "Dev Server"
command = ["pnpm", "dev", "--port", "${SORAMUX_PORT_WEB}"]
stop_on_session_settle = false

[actions.test]
label = "Test Suite"
command = ["cargo", "test", "--workspace"]
stop_on_session_settle = true
```

### 2.2 Trust-On-First-Use (TOFU) Hook Guardrail

**Security invariant:** Cloning an untrusted repository and opening a worktree MUST NOT execute `hooks.post_create` shell commands automatically!

- SQLite table `project_config_trust` (`project_id`, `approved_sha256`, `approved_unix_ms`) stores the SHA-256 digest of the last operator-approved `soramux.toml`.
- When `soramux.toml` is unapproved or its SHA-256 changes (e.g. modified by an agent or `git pull`), `WorktreeManagerActor` skips `[hooks]` execution, records an explicit warning banner in the session UI, and waits for operator-only `WorkspaceService.ApproveProjectConfig{project_id, sha256}` (scoped agent tokens are strictly denied!).

---

## 3. Quota 429 Auto-Failover & Reset Auto-Resume (`TODO(wave-2)` Resolution)

`packages/web-ui/src/routes/(main)/_main/_modules/quota-dialog.tsx:383` currently leaves `auto-switch` unpersisted. Complete the backend & frontend loop inside `AccountQuotaActor` and `SessionActor`:

1. **Persisted `AccountFailoverPolicy` (`0013_multi_repo_hooks_and_quota_policy.sql`):**
   - Keyed by `provider_id` (or global default):
     - `auto_switch_on_rate_limit: bool` (default `false` to prevent unexpected cross-account billing without opt-in).
     - `fallback_profile_ids: Vec<String>` (ordered priority ring of enabled, authenticated profiles for the same `provider_id`; profiles hitting `rate_limited == true` or `used_percent >= threshold_percent` are skipped).
     - `threshold_percent: f64` (default `98.0` for pre-turn proactive routing; `100.0` / HTTP 429 for mid-session failover).
     - `auto_resume_on_reset: bool` (default `true` when opted in: if all profiles in the ring are exhausted, `SessionActor` transitions to `SESSION_STATUS_RATE_LIMITED`, schedules a `jiff`-computed wakeup timer for `min(resets_at_unix_ms) + 5_000 ms`, and resumes the interrupted/queued turn automatically without injecting a fake user prompt!).
2. **Cross-Account Session Continuity:**
   - When failing over from `profile_a` to `profile_b`:
     - **Codex** (shared `provider_home_dir` + isolated `auth.json` per ADR 0012): reloads the exact native session seamlessly.
     - **Claude Code / Antigravity / OpenCode** (isolated session stores): uses ADR 0017's structured context handoff digest on a fresh `AcpClientActor` process under `profile_b`, emitting `DaemonEvent.quota_failover_triggered` (`tag = 29`) rendered as an inline system banner (`"Switched from Claude Personal (5h limit reached) → Claude Work"`).

---

## 4. Expanded 25+ Provider Catalog & ACP v2 Negotiation

1. **String-Keyed Built-In Catalog Expansion (`crates/soramux-core/src/agent.rs`):**
   - Because ADR 0010/0012 already migrated routing to canonical `provider_id: String` (keeping `enum AgentProvider` only as a backward-compatible category tag), add first-class built-in `AgentCatalogEntry` definitions, brand marks (`agent-brand-marks.tsx`), auth-status probes (`provider_status.rs`), and skill directory projections (`integration.rs`) for:
     - `grok_build` (`grok`), `kiro` (`kiro-cli`), `pi` (`pi`), `fx` (`fx`), `github_copilot` (`gh copilot` / Copilot ACP), `gemini_cli` (`gemini --experimental-acp`), `qwen_code` (`qwen`), `kimi_code` (`kimi`), `deepseek` (`dsh`), `amp` (`amp`), `goose` (`goose`), `factory_droid` (`droid`), `cline` (`cline`), `aider` (`aider`), `rovo_dev` (`acli rovodev`), `mistral_vibe` (`vibe`).
2. **ACP v2 Preview Feature Flag Negotiation:**
   - In `crates/soramux-runtime/src/acp/mod.rs`, advertise ACP v2 preview client capabilities alongside v1 during `initialize`, automatically utilizing richer v2 compaction (`CompactSession`), native usage deltas, and structured sub-plan updates when the adapter negotiates v2, with transparent v1 fallback.

---

## 5. Additive Protobuf Contract (`workspace.proto` & `account.proto`)

```protobuf
// In proto/soramux/v1/workspace.proto:
enum ProjectKind {
  PROJECT_KIND_UNSPECIFIED = 0; // Treated as SINGLE_REPO (or plain folder when !is_git_repo)
  PROJECT_KIND_SINGLE_REPO = 1;
  PROJECT_KIND_MULTI_REPO_DIR = 2;
  PROJECT_KIND_WORKSPACE = 3;
}

message ProjectRepository {
  string alias = 1; // e.g. "api", "web"
  string repo_root = 2;
  string default_branch = 3;
}

// Additive fields on existing Project (1..9 exist):
//   ProjectKind kind = 10;
//   repeated ProjectRepository repositories = 11;
//   bool config_approval_required = 12;
//   string unapproved_config_sha256 = 13;

message ProjectActionState {
  string session_id = 1;
  string action_id = 2; // e.g. "dev", "test"
  string label = 3;
  bool running = 4;
  optional int32 last_exit_code = 5;
}

// New RPCs on WorkspaceService:
//   rpc AddProjectRepository(AddProjectRepositoryRequest) returns (Project);
//   rpc RemoveProjectRepository(RemoveProjectRepositoryRequest) returns (Project);
//   rpc ApproveProjectConfig(ApproveProjectConfigRequest) returns (Project);
//   rpc RunProjectAction(RunProjectActionRequest) returns (ProjectActionState);
//   rpc StopProjectAction(StopProjectActionRequest) returns (ProjectActionState);
// New RPC on SessionService:
//   rpc HandoffToWorktree(HandoffToWorktreeRequest) returns (Session);

// In proto/soramux/v1/account.proto:
message AccountFailoverPolicy {
  string provider_id = 1; // "*" for global default, or canonical provider_id
  bool auto_switch_on_rate_limit = 2;
  repeated string fallback_profile_ids = 3;
  double proactive_threshold_percent = 4; // 0 = only on hard 429 / 100%
  bool auto_resume_on_reset = 5;
}

message QuotaFailoverTriggered {
  string session_id = 1;
  string provider_id = 2;
  string from_profile_id = 3;
  string to_profile_id = 4; // Empty when paused awaiting resets_at_unix_ms
  int64 scheduled_resume_unix_ms = 5;
  string reason = 6;
}

// New RPCs on AccountService:
//   rpc GetAccountFailoverPolicies(Empty) returns (GetAccountFailoverPoliciesResponse);
//   rpc SetAccountFailoverPolicy(AccountFailoverPolicy) returns (AccountFailoverPolicy);

// Additive DaemonEvent.payload tags in session.proto:
//   ProjectActionState project_action_updated = 28;
//   QuotaFailoverTriggered quota_failover_triggered = 29;
```

---

## 6. Verification Gates

1. **TOFU Hook Security Test:** Register a Git repository containing a `soramux.toml` with `post_create = ["touch /tmp/pwned"]`; create a worktree session without calling `ApproveProjectConfig` and assert the hook is **not** executed and `Project.config_approval_required == true`. Also assert scoped agent tokens receive `PermissionDenied` on `ApproveProjectConfig`.
2. **Multi-Repo Worktree & Port Slot Test:** Register a parent folder with 2 child git repos (`api/`, `web/`), spawn 2 concurrent worktree sessions, and assert both child repos get synchronized branch worktrees and non-overlapping `SORAMUX_PORT_WEB` (`3010` vs `3020`) env vars.
3. **429 Auto-Failover & Reset Timer E2E Test:** Mock `profile_1` returning an ACP rate-limit error; verify `SessionActor` switches automatically to `profile_2` when `auto_switch_on_rate_limit = true`, and schedules a wakeup timer at `resets_at_unix_ms` when all profiles are rate-limited.
