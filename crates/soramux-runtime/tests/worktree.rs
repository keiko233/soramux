//! Worktree manager tests against throwaway repositories
//! (docs/architecture/worktree-management.md#testing-rules).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns panic on setup failure"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use soramux_runtime::RuntimeError;
use soramux_runtime::workspace::get_git_diff;
use soramux_runtime::worktree::{
    BoundSessions, analyze_worktrees, create_worktree, ensure_exclude, find_worktree,
    lock_worktree, prune_worktrees, unlock_worktree,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git is installed");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Initializes a repo with one commit and a tracked `.gitignore`.
fn init_repo() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "soramux test"]);
    git(&repo, &["config", "user.email", "test@soramux.invalid"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let repo = repo.canonicalize().unwrap();
    (tmp, repo)
}

#[tokio::test]
async fn exclude_is_idempotent_and_never_touches_gitignore() {
    let (_tmp, repo) = init_repo();
    let gitignore_before = std::fs::read(repo.join(".gitignore")).unwrap();

    assert!(ensure_exclude(&repo).await.unwrap());
    assert!(!ensure_exclude(&repo).await.unwrap());

    let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert_eq!(exclude.matches("/.worktree/").count(), 1, "{exclude}");
    assert_eq!(
        std::fs::read(repo.join(".gitignore")).unwrap(),
        gitignore_before
    );

    // A managed worktree never shows up as untracked in the main tree.
    create_worktree(&repo, "feat-a", "feat/a").await.unwrap();
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert_eq!(
        std::fs::read(repo.join(".gitignore")).unwrap(),
        gitignore_before
    );
}

#[tokio::test]
async fn create_validates_and_places_worktrees_under_dot_worktree() {
    let (_tmp, repo) = init_repo();
    let info = create_worktree(&repo, "feat-acp", "feat/acp")
        .await
        .unwrap();
    assert_eq!(PathBuf::from(&info.path), repo.join(".worktree/feat-acp"));
    assert_eq!(info.branch, "feat/acp");
    assert_eq!(info.slug, "feat-acp");
    assert!(!info.is_dirty && !info.locked);
    assert_eq!(info.unmerged_commits, 0);
    assert!(info.disk_bytes > 0);
    assert!(repo.join(".worktree/feat-acp/README.md").exists());

    // Existing branches are checked out instead of recreated.
    git(&repo, &["branch", "existing"]);
    let info = create_worktree(&repo, "reuse", "existing").await.unwrap();
    assert_eq!(info.branch, "existing");

    assert!(matches!(
        create_worktree(&repo, "../escape", "x").await,
        Err(RuntimeError::Core(_))
    ));
    assert!(matches!(
        create_worktree(&repo, "feat-acp", "other").await,
        Err(RuntimeError::InvalidSpec(_))
    ));
    assert!(matches!(
        create_worktree(&repo, "bad-branch", "bad..name").await,
        Err(RuntimeError::InvalidSpec(_))
    ));
    assert!(matches!(
        find_worktree(&repo, "missing", &BoundSessions::new()).await,
        Err(RuntimeError::NotFound(_))
    ));
}

#[tokio::test]
async fn analyze_lock_and_prune_respect_safety_rules() {
    let (_tmp, repo) = init_repo();
    for (slug, branch) in [
        ("bound", "wt/bound"),
        ("unmerged", "wt/unmerged"),
        ("dirty", "wt/dirty"),
        ("locked", "wt/locked"),
        ("stale", "wt/stale"),
    ] {
        create_worktree(&repo, slug, branch).await.unwrap();
    }
    // Shared Cargo target dir is never treated as a worktree.
    std::fs::create_dir_all(repo.join(".worktree/.shared-target/debug")).unwrap();

    let unmerged = repo.join(".worktree/unmerged");
    std::fs::write(unmerged.join("new.txt"), "x\n").unwrap();
    git(&unmerged, &["add", "new.txt"]);
    git(&unmerged, &["commit", "-q", "-m", "wip"]);
    std::fs::write(repo.join(".worktree/dirty/scratch.txt"), "dirty\n").unwrap();

    let locked = lock_worktree(&repo, "locked", "agent busy").await.unwrap();
    assert!(locked.locked);
    assert_eq!(locked.lock_reason, "agent busy");
    // Idempotent, and re-locking replaces the reason.
    assert!(
        lock_worktree(&repo, "locked", "agent busy")
            .await
            .unwrap()
            .locked
    );
    let relocked = lock_worktree(&repo, "locked", "still busy").await.unwrap();
    assert_eq!(relocked.lock_reason, "still busy");

    let mut bound = BoundSessions::new();
    bound.insert("bound".to_owned(), "sess-1".to_owned());

    let analysis = analyze_worktrees(&repo, &bound).await.unwrap();
    assert_eq!(analysis.worktrees.len(), 5);
    assert_eq!(analysis.orphaned_count, 4);
    let by = |slug: &str| {
        analysis
            .worktrees
            .iter()
            .find(|w| w.slug == slug)
            .unwrap()
            .clone()
    };
    assert_eq!(by("bound").bound_session_id, "sess-1");
    assert_eq!(by("unmerged").unmerged_commits, 1);
    assert!(by("dirty").is_dirty);
    assert!(!by("stale").is_dirty);
    assert!(by("locked").locked);
    assert_eq!(
        analysis.total_disk_bytes,
        analysis.worktrees.iter().map(|w| w.disk_bytes).sum::<u64>()
    );

    let stale_path = repo.join(".worktree/stale");
    let dry = prune_worktrees(&repo, true, false, &bound).await.unwrap();
    assert_eq!(
        dry.removed_paths,
        [stale_path.to_string_lossy().into_owned()]
    );
    assert!(dry.reclaimed_bytes > 0);
    assert!(stale_path.exists(), "dry run must not delete");

    let applied = prune_worktrees(&repo, false, false, &bound).await.unwrap();
    assert_eq!(applied.removed_paths, dry.removed_paths);
    assert!(!stale_path.exists());

    // Dirty worktrees only go with include_dirty; locked/bound/unmerged never.
    let dirty_path = repo.join(".worktree/dirty");
    let with_dirty = prune_worktrees(&repo, false, true, &bound).await.unwrap();
    assert_eq!(
        with_dirty.removed_paths,
        [dirty_path.to_string_lossy().into_owned()]
    );
    assert!(!dirty_path.exists());
    assert!(repo.join(".worktree/locked").exists());
    assert!(repo.join(".worktree/bound").exists());
    assert!(unmerged.exists());
    assert!(repo.join(".worktree/.shared-target").exists());

    // Unlocking makes it eligible.
    assert!(!unlock_worktree(&repo, "locked").await.unwrap().locked);
    assert!(!unlock_worktree(&repo, "locked").await.unwrap().locked);
    let after_unlock = prune_worktrees(&repo, false, false, &bound).await.unwrap();
    assert_eq!(after_unlock.removed_paths.len(), 1);
    assert!(!repo.join(".worktree/locked").exists());

    // The main tree is never a candidate and stays intact.
    assert!(repo.join("README.md").exists());
}

#[tokio::test]
async fn git_diff_reports_changes_in_worktree() {
    let (_tmp, repo) = init_repo();
    let info = create_worktree(&repo, "diffy", "wt/diffy").await.unwrap();
    let wt = PathBuf::from(&info.path);
    std::fs::write(wt.join("README.md"), "hello\nworld\n").unwrap();

    let diff = get_git_diff(&wt, false).await.unwrap();
    assert_eq!(diff.files_changed, 1);
    assert_eq!(diff.insertions, 1);
    assert_eq!(diff.deletions, 0);
    assert!(
        diff.unified_diff.contains("+world"),
        "{}",
        diff.unified_diff
    );

    let staged = get_git_diff(&wt, true).await.unwrap();
    assert_eq!(staged.files_changed, 0);
    git(&wt, &["add", "README.md"]);
    assert_eq!(get_git_diff(&wt, true).await.unwrap().files_changed, 1);
}
