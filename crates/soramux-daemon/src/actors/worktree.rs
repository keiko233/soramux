//! `WorktreeManagerActor`: the only actor that mutates git worktrees
//! (docs/architecture/worktree-management.md). One mailbox serializes every project
//! registration, worktree create/analyze/prune/lock/unlock/remove.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::ids::{ProjectId, WorktreeId};
use soramux_core::proto::{
    AnalyzeWorktreesResponse, Project, PruneWorktreesResponse, RegisterProjectRequest, RuntimeKind,
    WorktreeInfo,
};
use soramux_core::storage::{
    ProjectStore as _, SessionStore as _, WorktreeRecord, WorktreeStore as _,
};
use soramux_core::worktree::{WORKTREE_DIR, allocate_slug};
use soramux_runtime::worktree::{self as wt, BoundSessions};

use crate::actors::is_terminal;
use crate::context::{SharedCtx, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Messages accepted by [`WorktreeManagerActor`].
#[derive(Debug)]
pub enum WorktreeMsg {
    /// Register (or update) a project; also installs the `.worktree/` exclude.
    RegisterProject {
        /// The request.
        request: RegisterProjectRequest,
        /// Reply with the stored project.
        reply: RpcReplyPort<DaemonResult<Project>>,
    },
    /// Create `<repo_root>/.worktree/<slug>` for a new session.
    Create {
        /// Project id.
        project_id: String,
        /// Session the worktree is for (slug fallback).
        session_id: String,
        /// Session title (slug source).
        title: String,
        /// Explicit branch name (default `soramux/<slug>`).
        branch_name: Option<String>,
        /// Reply with the stored record.
        reply: RpcReplyPort<DaemonResult<WorktreeRecord>>,
    },
    /// Bind an existing worktree record to a (now persisted) session.
    Bind {
        /// Worktree path.
        path: String,
        /// Session id.
        session_id: String,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// Analyze a project's worktrees.
    Analyze {
        /// Project id.
        project_id: String,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<AnalyzeWorktreesResponse>>,
    },
    /// Prune stale worktrees.
    Prune {
        /// Project id.
        project_id: String,
        /// Only report.
        dry_run: bool,
        /// Also remove dirty worktrees.
        include_dirty: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<PruneWorktreesResponse>>,
    },
    /// `git worktree lock --reason`.
    Lock {
        /// Project id.
        project_id: String,
        /// Worktree slug.
        slug: String,
        /// Lock reason.
        reason: String,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<WorktreeInfo>>,
    },
    /// `git worktree unlock`.
    Unlock {
        /// Project id.
        project_id: String,
        /// Worktree slug.
        slug: String,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<WorktreeInfo>>,
    },
    /// Remove one clean worktree (session cleanup).
    Remove {
        /// Project id.
        project_id: String,
        /// Worktree path.
        path: String,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
}

/// The worktree manager actor.
#[derive(Debug)]
pub struct WorktreeManagerActor;

async fn project(ctx: &SharedCtx, project_id: &str) -> DaemonResult<Project> {
    ctx.sqlite
        .get_project(project_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("project `{project_id}` not found")))
}

async fn register_project(
    ctx: &SharedCtx,
    request: RegisterProjectRequest,
) -> DaemonResult<Project> {
    if request.repo_root.is_empty() {
        return Err(DaemonError::invalid("repo_root is required"));
    }
    let root = tokio::fs::canonicalize(&request.repo_root)
        .await
        .map_err(|e| DaemonError::invalid(format!("repo_root `{}`: {e}", request.repo_root)))?;
    if !tokio::fs::metadata(&root).await.is_ok_and(|m| m.is_dir()) {
        return Err(DaemonError::invalid("repo_root is not a directory"));
    }
    // Plain folders are valid projects (sessions run in the folder itself). Only git
    // repositories get `/.worktree/` installed in the common gitdir's `info/exclude`
    // (never the tracked `.gitignore`), since only they can host session worktrees.
    let is_git_repo = wt::is_git_work_tree(&root).await;
    if is_git_repo {
        wt::ensure_exclude(&root).await?;
    }

    let repo_root = root.to_string_lossy().into_owned();
    let existing = ctx
        .sqlite
        .get_project_by_repo_root(&ctx.cluster.cluster_id, &repo_root)
        .await?;
    let now = now_ms();
    let project = if let Some(prev) = existing {
        let name = if request.name.trim().is_empty() {
            prev.name
        } else {
            request.name.trim().to_owned()
        };
        let default_runtime = match request.default_runtime.as_known() {
            None | Some(RuntimeKind::RUNTIME_KIND_UNSPECIFIED) => prev.default_runtime,
            Some(kind) => kind.into(),
        };
        Project {
            project_id: prev.project_id,
            cluster_id: ctx.cluster.cluster_id.clone(),
            name,
            repo_root,
            default_runtime,
            share_rust_build_cache: prev.share_rust_build_cache || request.share_rust_build_cache,
            last_used_unix_ms: now.max(prev.last_used_unix_ms),
            cluster_display_name: ctx.cluster.display_name.clone(),
            ..Default::default()
        }
    } else {
        let name = if request.name.trim().is_empty() {
            root.file_name()
                .map_or_else(|| repo_root.clone(), |n| n.to_string_lossy().into_owned())
        } else {
            request.name.trim().to_owned()
        };
        let default_runtime = match request.default_runtime.as_known() {
            None | Some(RuntimeKind::RUNTIME_KIND_UNSPECIFIED) => RuntimeKind::RUNTIME_KIND_HOST,
            Some(kind) => kind,
        };
        Project {
            project_id: ProjectId::new().to_string(),
            cluster_id: ctx.cluster.cluster_id.clone(),
            name,
            repo_root,
            default_runtime: default_runtime.into(),
            share_rust_build_cache: request.share_rust_build_cache,
            last_used_unix_ms: now,
            cluster_display_name: ctx.cluster.display_name.clone(),
            ..Default::default()
        }
    };
    let cache_mode = project.share_rust_build_cache.then_some("sccache");
    ctx.sqlite.upsert_project(&project, cache_mode, now).await?;
    tracing::info!(project_id = %project.project_id, repo_root = %project.repo_root, is_git_repo, "registered project");
    Ok(Project {
        is_git_repo,
        ..project
    })
}

/// Slug → session id for worktrees bound to a live (non-terminal) session.
async fn bound_sessions(ctx: &SharedCtx, project_id: &str) -> DaemonResult<BoundSessions> {
    let mut bound = BTreeMap::new();
    for record in ctx.sqlite.list_worktrees(project_id).await? {
        let Some(session_id) = record.bound_session_id else {
            continue;
        };
        if let Some(session) = ctx.sqlite.get_session(&session_id).await?
            && !is_terminal(&session)
        {
            bound.insert(record.slug, session_id);
        }
    }
    Ok(bound)
}

async fn create(
    ctx: &SharedCtx,
    project_id: &str,
    session_id: &str,
    title: &str,
    branch_name: Option<String>,
) -> DaemonResult<WorktreeRecord> {
    let project = project(ctx, project_id).await?;
    let repo_root = PathBuf::from(&project.repo_root);
    if !wt::is_git_work_tree(&repo_root).await {
        return Err(DaemonError::precondition(format!(
            "project `{}` is not a git repository; worktrees need git (start the session in the folder instead)",
            project.name
        )));
    }
    // The folder may have been `git init`-ed after registration; make sure the
    // `.worktree/` exclude is in place before creating the first worktree.
    wt::ensure_exclude(&repo_root).await?;
    let mut existing: BTreeSet<String> = ctx
        .sqlite
        .list_worktrees(project_id)
        .await?
        .into_iter()
        .map(|r| r.slug)
        .collect();
    if let Ok(mut dir) = tokio::fs::read_dir(repo_root.join(WORKTREE_DIR)).await {
        while let Ok(Some(entry)) = dir.next_entry().await {
            existing.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    let slug = allocate_slug(title, session_id, &existing);
    let branch = branch_name
        .filter(|b| !b.trim().is_empty())
        .unwrap_or_else(|| format!("soramux/{slug}"));
    let info = wt::create_worktree(&repo_root, &slug, &branch).await?;
    let record = WorktreeRecord {
        worktree_id: WorktreeId::new().to_string(),
        project_id: project_id.to_owned(),
        slug,
        path: info.path,
        branch: info.branch,
        bound_session_id: None,
        locked: false,
        lock_reason: None,
        created_unix_ms: now_ms(),
        last_analyzed_unix_ms: None,
        disk_bytes: info.disk_bytes,
        is_dirty: info.is_dirty,
        unmerged_commits: info.unmerged_commits,
    };
    ctx.sqlite.upsert_worktree(&record).await?;
    tracing::info!(path = %record.path, branch = %record.branch, "created worktree");
    Ok(record)
}

async fn bind(ctx: &SharedCtx, path: &str, session_id: &str) -> DaemonResult<()> {
    let mut record = ctx
        .sqlite
        .get_worktree_by_path(path)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("worktree `{path}` not found")))?;
    record.bound_session_id = Some(session_id.to_owned());
    ctx.sqlite.upsert_worktree(&record).await?;
    Ok(())
}

/// Refreshes stored analysis columns for worktrees the daemon knows about.
async fn record_analysis(ctx: &SharedCtx, infos: &[WorktreeInfo]) -> DaemonResult<()> {
    let now = now_ms();
    for info in infos {
        if let Some(mut record) = ctx.sqlite.get_worktree_by_path(&info.path).await? {
            record.disk_bytes = info.disk_bytes;
            record.is_dirty = info.is_dirty;
            record.unmerged_commits = info.unmerged_commits;
            record.locked = info.locked;
            record.lock_reason = Some(info.lock_reason.clone()).filter(|r| !r.is_empty());
            record.last_analyzed_unix_ms = Some(now);
            ctx.sqlite.upsert_worktree(&record).await?;
        }
    }
    Ok(())
}

async fn analyze(ctx: &SharedCtx, project_id: &str) -> DaemonResult<AnalyzeWorktreesResponse> {
    let project = project(ctx, project_id).await?;
    let bound = bound_sessions(ctx, project_id).await?;
    let analysis = wt::analyze_worktrees(Path::new(&project.repo_root), &bound).await?;
    record_analysis(ctx, &analysis.worktrees).await?;
    Ok(analysis)
}

async fn prune(
    ctx: &SharedCtx,
    project_id: &str,
    dry_run: bool,
    include_dirty: bool,
) -> DaemonResult<PruneWorktreesResponse> {
    let project = project(ctx, project_id).await?;
    let bound = bound_sessions(ctx, project_id).await?;
    let pruned = wt::prune_worktrees(
        Path::new(&project.repo_root),
        dry_run,
        include_dirty,
        &bound,
    )
    .await?;
    if !dry_run {
        for path in &pruned.removed_paths {
            ctx.sqlite.delete_worktree_by_path(path).await?;
        }
    }
    Ok(pruned)
}

async fn set_lock(
    ctx: &SharedCtx,
    project_id: &str,
    slug: &str,
    lock: Option<&str>,
) -> DaemonResult<WorktreeInfo> {
    let project = project(ctx, project_id).await?;
    let root = Path::new(&project.repo_root);
    let info = match lock {
        Some(reason) => wt::lock_worktree(root, slug, reason).await?,
        None => wt::unlock_worktree(root, slug).await?,
    };
    record_analysis(ctx, std::slice::from_ref(&info)).await?;
    Ok(info)
}

async fn remove(ctx: &SharedCtx, project_id: &str, path: &str) -> DaemonResult<()> {
    let project = project(ctx, project_id).await?;
    let bound = bound_sessions(ctx, project_id).await?;
    wt::remove_worktree_safe(Path::new(&project.repo_root), Path::new(path), &bound).await?;
    ctx.sqlite.delete_worktree_by_path(path).await?;
    tracing::info!(%path, "removed session worktree");
    Ok(())
}

impl Actor for WorktreeManagerActor {
    type Msg = WorktreeMsg;
    type State = SharedCtx;
    type Arguments = SharedCtx;

    fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        std::future::ready(Ok(ctx))
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        ctx: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            WorktreeMsg::RegisterProject {
                request,
                reply: port,
            } => {
                reply(port, register_project(ctx, request).await);
            }
            WorktreeMsg::Create {
                project_id,
                session_id,
                title,
                branch_name,
                reply: port,
            } => reply(
                port,
                create(ctx, &project_id, &session_id, &title, branch_name).await,
            ),
            WorktreeMsg::Bind {
                path,
                session_id,
                reply: port,
            } => reply(port, bind(ctx, &path, &session_id).await),
            WorktreeMsg::Analyze {
                project_id,
                reply: port,
            } => {
                reply(port, analyze(ctx, &project_id).await);
            }
            WorktreeMsg::Prune {
                project_id,
                dry_run,
                include_dirty,
                reply: port,
            } => reply(port, prune(ctx, &project_id, dry_run, include_dirty).await),
            WorktreeMsg::Lock {
                project_id,
                slug,
                reason,
                reply: port,
            } => reply(port, set_lock(ctx, &project_id, &slug, Some(&reason)).await),
            WorktreeMsg::Unlock {
                project_id,
                slug,
                reply: port,
            } => reply(port, set_lock(ctx, &project_id, &slug, None).await),
            WorktreeMsg::Remove {
                project_id,
                path,
                reply: port,
            } => reply(port, remove(ctx, &project_id, &path).await),
        }
        Ok(())
    }
}
