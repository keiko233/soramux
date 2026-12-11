# Soramux Missing Features Architecture Specification Suite (v0.2 → v1.0)

> **Target Repository**: <https://github.com/keiko233/soramux>  
> **Baseline Commit**: `5a0c6a8` (`v0.1.0`, post-ADR 0015, SQLite migration `0010_tool_integration_modes.sql`, `DaemonEvent` tags `10..=24`)  
> **Generated Date**: `2026-12-10`  
> **License**: `AGPL-3.0-or-later`

本目录包含针对 `keiko233/soramux` 对标 **T3 Code (`v0.1.15`)**、**Orca (`v1.4.294`)**、**Traycer**、**cmux** 与 **Paseo** 所缺失能力的 **6 份独立架构规格说明书（Specs）**。每份文档均严格遵循 `soramux` 仓库 `AGENTS.md`、`docs/SPEC.md` 与 `docs/standards/architecture-ledger.md` 的硬性约束，可直接拷入仓库 `docs/architecture/` 目录作为 Coding Agent（Claude Code / Codex / Antigravity）的实施蓝图。

---

## 1. 规格文档清单与目标落盘路径 (Spec Inventory & Target Repo Paths)

| 文件名 (Google Drive)                                            | 建议落盘仓库路径                                                                | 关联 ADR 编号 | 演进波次与优先级                | 预估工作量 | 核心补齐能力摘要                                                                                                                                                                                                                                                                                                        |
| :--------------------------------------------------------------- | :------------------------------------------------------------------------------ | :------------ | :------------------------------ | :--------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `01-source-control-diff-review-and-editor.md`                    | `docs/architecture/source-control-diff-review-and-editor.md`                    | **ADR 0016**  | Wave 1 · **P0**                 | ~2.5 人周  | 原生 Git Stage/Hunk/Commit/Push/PR 写闭环（淘汰 `buildCommitPrompt`）、4 范围 Split/Shiki Diff、逐行 Diff 批注回传 Agent、受限 `WriteFile` + CodeMirror 6 轻量编辑、完整 GFM/Mermaid 渲染与 WebGL 终端                                                                                                                  |
| `02-turn-checkpoints-prompt-queue-and-session-branching.md`      | `docs/architecture/turn-checkpoints-prompt-queue-and-session-branching.md`      | **ADR 0017**  | Wave 1 · **P0**                 | ~2.0 人周  | 每轮零污染 Git Tree Checkpoint 与一键回滚（Edit from here）、持久化服务端 `PromptQueue`（排队/实时插话 Steer/`/goal` 循环）、跨 Provider 会话分叉（Fork）、`/side` 旁路问答、旁路小模型标题/提交信息生成、不落盘私密 `ASK_KIND_SECRET` + `op://`                                                                        |
| `03-live-preview-tunnel-and-visual-design-mode.md`               | `docs/architecture/live-preview-tunnel-and-visual-design-mode.md`               | **ADR 0018**  | Wave 2 · **P1**                 | ~2.2 人周  | 宿主机/OCI 容器/微虚机/跨机节点 Dev Server 端口自动探测与隔离源反向代理隧道、正式激活 Dock `preview` 面板、Orca 级 **Design Mode**（点选 DOM 提取 HTML/计算 CSS/组件源码位置/局部截图直塞入框）与图片手绘标注                                                                                                           |
| `04-multi-repo-workspaces-lifecycle-hooks-and-quota-failover.md` | `docs/architecture/multi-repo-workspaces-lifecycle-hooks-and-quota-failover.md` | **ADR 0019**  | Wave 2 · **P1**                 | ~1.8 人周  | 多仓库工作区（父目录扫描 / `.code-workspace` / Submodule 联动 Worktree）、`soramux.toml` 仓库生命周期钩子与 `SORAMUX_PORT_OFFSET` 防端口冲突、TOFU 脚本信任守卫、429 配额自动切号与恢复续跑（清理 `TODO(wave-2)`）、25+ 内置 CLI 预设扩展                                                                               |
| `05-automations-issue-hub-shared-specs-and-race-mode.md`         | `docs/architecture/automations-issue-hub-shared-specs-and-race-mode.md`         | **ADR 0020**  | Wave 3 · **P2**                 | ~3.0 人周  | 新增 `automation.proto`（`jiff` Cron 定时调度、HMAC Webhook、PR CI 失败自愈、带 `SOUL.md`/`MEMORY.md` 的持久 Bot）、GitHub/GitLab/Linear Issues 聚合一键开 Worktree、Traycer 式跨 Agent 共享 `TaskSpec` 制品与独立交叉 Review、Orca 式一条指令多模型并行竞速（`RacePrompt`）                                            |
| `06-native-desktop-mobile-pwa-ssh-bootstrap-and-distribution.md` | `docs/architecture/native-desktop-mobile-pwa-ssh-bootstrap-and-distribution.md` | **ADR 0021**  | Wave 1 (分发) + Wave 4 · **P3** | ~4.5 人周  | `soramuxd` 编译期内嵌静态 WebUI 单二进制发布、跨平台 Release CI + `install.sh` / Homebrew / Winget / Nix、`soramux cluster ssh-bootstrap` 免拷证书一键远程节点引导、零端口 UDS 直连的 **Tauri 2 原生桌面壳**（含 `cmux` 式 `Cmd+Shift+U` 未读注意力跳转与语音听写）、响应式 Tailscale PWA + VAPID Web Push 手机一键审批 |

---

## 2. 全局契约防冲突分配表 (Global Wire & Storage Reservation Ledger)

为保证 6 份 Spec 可由多个并行 Coding Agent 在不同 `.worktree/` 中独立实施且合并零冲突，所有跨文档共享编号在此统一预分配：

### 2.1 ADR 与 SQLite 迁移编号 (`crates/soramux-storage/migrations/`)

| 迁移文件                                     | 所属 Spec / ADR    | 新增/变更核心表                                                                                                    |
| :------------------------------------------- | :----------------- | :----------------------------------------------------------------------------------------------------------------- |
| _(基线 `0010_tool_integration_modes.sql`)_   | ADR 0015 (`main`)  | `account_profiles` / `sessions` 工具集成字段                                                                       |
| `0011_diff_review_viewed_files.sql`          | Spec 01 / ADR 0016 | `session_viewed_files`（按 `(session_id, path, blob_sha)` 记录已审阅状态）                                         |
| `0012_turn_checkpoints_and_prompt_queue.sql` | Spec 02 / ADR 0017 | `session_checkpoints`, `session_queued_prompts`, `session_side_chats`, `text_generators`, `sessions.forked_from_*` |
| `0013_multi_repo_hooks_and_quota_policy.sql` | Spec 04 / ADR 0019 | `project_repositories`, `project_config_trust`, `account_failover_policies`                                        |
| `0014_automations_bots_and_shared_specs.sql` | Spec 05 / ADR 0020 | `automation_bots`, `automation_runs`, `task_specs`, `task_tickets`, `race_groups`, `race_entries`                  |
| `0015_web_push_subscriptions.sql`            | Spec 06 / ADR 0021 | `web_push_subscriptions`, `daemon_vapid_keys`                                                                      |

### 2.2 `DaemonEvent.payload` 字段号预留 (`proto/soramux/v1/session.proto`)

基线已占用 `10..=24`（`24 = workspace_layout_changed`）。新增事件严格递增且互不重叠：

|  Tag | 字段名与消息类型                                  | 定义位置             | 所属 Spec          |
| ---: | :------------------------------------------------ | :------------------- | :----------------- |
| `25` | `SessionCheckpoint checkpoint_created`            | `session.proto`      | Spec 02 (ADR 0017) |
| `26` | `PromptQueueUpdated prompt_queue_updated`         | `session.proto`      | Spec 02 (ADR 0017) |
| `27` | `PreviewEndpointUpdated preview_endpoint_updated` | `workspace.proto`    | Spec 03 (ADR 0018) |
| `28` | `ProjectActionUpdated project_action_updated`     | `workspace.proto`    | Spec 04 (ADR 0019) |
| `29` | `QuotaFailoverTriggered quota_failover_triggered` | `account.proto`      | Spec 04 (ADR 0019) |
| `30` | `AutomationRunUpdated automation_run_updated`     | `automation.proto`   | Spec 05 (ADR 0020) |
| `31` | `TaskSpecUpdated task_spec_updated`               | `coordination.proto` | Spec 05 (ADR 0020) |
| `32` | `RaceGroupUpdated race_group_updated`             | `coordination.proto` | Spec 05 (ADR 0020) |

> **Proto 导入无环铁律 (`AGENTS.md` §Hard rules #5)**：`session.proto` 是顶层事件聚合文件，单向 `import` `common.proto`、`acp.proto`、`account.proto`、`cluster.proto`、`coordination.proto`、`workspace.proto` 与新增的 `automation.proto`。**任何其他 `.proto` 文件严禁反向 `import "soramux/v1/session.proto"`**。

### 2.3 架构分层与禁止项护栏 (`cargo xtask ledger`)

所有 6 份规格均严格遵守以下不变式：

1. **`soramux-core` 纯洁性**：仅包含纯领域结构、错误枚举与异步无关的 Trait（无 `tokio`、`sqlx`、`redb`、`hyper`、`axum`、`ractor`、`bollard`）。
2. **平级隔离**：`soramux-storage`、`soramux-transport`、`soramux-runtime` 互不依赖，仅由 `soramux-daemon` 组装 Actor 与 RPC 路由。
3. **禁止依赖**：全仓统一使用 `jiff` 处理时间戳与 Cron 时区（严禁引入 `chrono`）；加密与 Web Push 签名统一复用 `aws-lc-rs` / `ed25519-dalek`（严禁混入 `ring` 或 `openssl`）；严禁 `unwrap()`（`clippy::unwrap_used = "deny"`）。
4. **前端命名与通信边界**：`packages/web-ui/src/` 下所有手写文件与目录一律使用 `lowercase-kebab-case`；组件严禁直接调用 `fetch` 或裸 `WebSocket`，一切后端交互必须经由 `src/api/` 的 ConnectRPC Query Hooks 或 `EventHub`；所有可见文案同步更新 `messages/en.json` 与 `messages/zh.json`。

---

## 3. 推荐实施依赖拓扑 (Recommended Execution DAG)

```mermaid
flowchart LR
    S06A["Spec 06 §2-§3: 单二进制嵌入 WebUI + Release CI (Wave 1)"]
    S01["Spec 01: 原生 Git 写闭环 + Split Diff 批注 + 轻量编辑 (Wave 1 P0)"]
    S02["Spec 02: 单轮 Git Checkpoint 回滚 + 消息队列 + Fork/SideChat (Wave 1 P0)"]
    S04["Spec 04: 多仓库 + soramux.toml 钩子 + 配额自动切号 (Wave 2 P1)"]
    S03["Spec 03: 容器/跨机预览隧道 + Dock Preview + Design Mode (Wave 2 P1)"]
    S05["Spec 05: Issues 中心 + 定时/Webhook Bots + 共享 TaskSpec + 竞速 (Wave 3 P2)"]
    S06B["Spec 06 §4-§6: ssh-bootstrap + Tauri 2 桌面壳 + PWA Web Push (Wave 4 P3)"]

    S01 --> S03
    S02 --> S05
    S04 --> S03
    S04 --> S05
    S06A --> S06B
    S01 --> S05
```

- **最快见效组合（前 5–6 周）**：并行推进 **Spec 01** + **Spec 02** + **Spec 06 的 §2–§3（单二进制嵌入与 `install.sh` 发布流水线）**。完成后，`soramux` 即可直接作为日常主力开发工具替代 T3 Code 的核心单机工作流，并具备社区一键安装能力。
