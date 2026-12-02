//! Pure `OciDriver` mount-plan and engine-discovery tests (docs/architecture/runtime-isolation.md
//! "Container Mode" and "Testing Rules": no host admin socket, no home-directory mount, profiles
//! never shared). No container engine is needed.
#![cfg(unix)]

use std::path::{Path, PathBuf};

use soramux_core::proto::AgentProvider;
use soramux_runtime::RuntimeError;
use soramux_runtime::oci::{
    CONTAINER_AGENT_SOCKET, CONTAINER_PNPM_STORE_DIR, CONTAINER_SCCACHE_DIR, CONTAINER_WORKSPACE,
    OciCacheMounts, OciContainerSpec, OciEngineKind, OciMount, OciMountKind, OciMountSpec,
    OciSocketSource, build_container_mounts, cache_env, container_config_dir,
    docker_socket_candidates, podman_socket_candidates, resolve_socket, socket_candidates,
};

const HOME: &str = "/home/alice";
const REPO: &str = "/home/alice/src/app";
const DATA: &str = "/home/alice/.local/share/soramux";

fn spec(profile: &str) -> OciMountSpec {
    OciMountSpec {
        provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        worktree_path: PathBuf::from(format!("{REPO}/.worktree/fix-login")),
        common_git_dir: Some(PathBuf::from(format!("{REPO}/.git"))),
        profile_dir: Some(PathBuf::from(format!("{DATA}/profiles/{profile}"))),
        proxy_socket: PathBuf::from(format!("{DATA}/run/0190-session.sock")),
        caches: OciCacheMounts::default(),
        admin_socket: Some(PathBuf::from("/run/user/1000/soramux.sock")),
        host_home: Some(PathBuf::from(HOME)),
    }
}

fn find(mounts: &[OciMount], kind: OciMountKind) -> &OciMount {
    mounts
        .iter()
        .find(|m| m.kind == kind)
        .unwrap_or_else(|| panic!("missing {kind:?} mount in {mounts:#?}"))
}

fn assert_rejected(result: Result<Vec<OciMount>, RuntimeError>, needle: &str) {
    match result {
        Err(RuntimeError::InvalidSpec(msg)) => {
            assert!(msg.contains(needle), "unexpected rejection: {msg}");
        }
        other => panic!("expected InvalidSpec containing `{needle}`, got {other:?}"),
    }
}

#[test]
fn plan_mounts_worktree_git_profile_and_proxy() {
    let mounts = build_container_mounts(&spec("work")).unwrap();
    assert_eq!(mounts.len(), 4, "{mounts:#?}");

    let ws = find(&mounts, OciMountKind::Workspace);
    assert_eq!(ws.host, Path::new(&format!("{REPO}/.worktree/fix-login")));
    assert_eq!(ws.container, CONTAINER_WORKSPACE);
    assert!(!ws.read_only);

    let git = find(&mounts, OciMountKind::CommonGitDir);
    assert_eq!(git.host, Path::new(&format!("{REPO}/.git")));
    assert_eq!(git.container, format!("{REPO}/.git"), "same absolute path");
    assert!(!git.read_only);

    let profile = find(&mounts, OciMountKind::Profile);
    assert_eq!(profile.host, Path::new(&format!("{DATA}/profiles/work")));
    assert_eq!(profile.container, "/home/agent/.claude");

    let sock = find(&mounts, OciMountKind::AgentSocket);
    assert_eq!(sock.container, CONTAINER_AGENT_SOCKET);
    assert_eq!(
        sock.host,
        Path::new(&format!("{DATA}/run/0190-session.sock"))
    );
    assert_eq!(
        sock.bind(),
        format!("{DATA}/run/0190-session.sock:/run/soramux/agent.sock:rw")
    );

    // No cache mounts unless enabled.
    assert!(
        mounts
            .iter()
            .all(|m| !matches!(m.kind, OciMountKind::Sccache | OciMountKind::PnpmStore))
    );
    assert!(cache_env(&OciCacheMounts::default()).is_empty());
}

#[test]
fn plan_without_profile_dir_skips_profile_mount_for_terminal_sessions() {
    let mut s = spec("unused");
    s.profile_dir = None;
    let mounts = build_container_mounts(&s).unwrap();
    assert_eq!(mounts.len(), 3, "{mounts:#?}");
    assert!(mounts.iter().all(|m| m.kind != OciMountKind::Profile));
    find(&mounts, OciMountKind::Workspace);
    find(&mounts, OciMountKind::CommonGitDir);
    find(&mounts, OciMountKind::AgentSocket);
}

#[test]
fn plan_without_git_worktree_skips_common_git_dir() {
    let mut s = spec("work");
    s.common_git_dir = None;
    let mounts = build_container_mounts(&s).unwrap();
    assert!(mounts.iter().all(|m| m.kind != OciMountKind::CommonGitDir));
}

#[test]
fn optional_caches_are_mounted_with_env() {
    let mut s = spec("work");
    s.caches = OciCacheMounts {
        sccache_dir: Some(PathBuf::from("/home/alice/.cache/sccache")),
        pnpm_store_dir: Some(PathBuf::from("/home/alice/.local/share/pnpm/store")),
    };
    let mounts = build_container_mounts(&s).unwrap();
    let sccache = find(&mounts, OciMountKind::Sccache);
    assert_eq!(sccache.container, CONTAINER_SCCACHE_DIR);
    assert_eq!(sccache.host, Path::new("/home/alice/.cache/sccache"));
    let pnpm = find(&mounts, OciMountKind::PnpmStore);
    assert_eq!(pnpm.container, CONTAINER_PNPM_STORE_DIR);

    let env = cache_env(&s.caches);
    assert_eq!(
        env.get("SCCACHE_DIR").map(String::as_str),
        Some("/cache/sccache")
    );
    assert_eq!(
        env.get("RUSTC_WRAPPER").map(String::as_str),
        Some("sccache")
    );
    assert_eq!(
        env.get("PNPM_STORE_DIR").map(String::as_str),
        Some("/cache/pnpm-store")
    );
}

#[test]
fn provider_config_paths() {
    use AgentProvider as P;
    assert_eq!(
        container_config_dir(P::AGENT_PROVIDER_CLAUDE_CODE),
        "/home/agent/.claude"
    );
    assert_eq!(
        container_config_dir(P::AGENT_PROVIDER_CODEX),
        "/home/agent/.codex"
    );
    assert_eq!(
        container_config_dir(P::AGENT_PROVIDER_OPENCODE),
        "/home/agent/.config/opencode"
    );
    assert_eq!(
        container_config_dir(P::AGENT_PROVIDER_ANTIGRAVITY),
        "/home/agent/.gemini"
    );
    assert_eq!(
        container_config_dir(P::AGENT_PROVIDER_CUSTOM),
        "/home/agent/.config/soramux-profile"
    );

    let mut s = spec("codex-a");
    s.provider = P::AGENT_PROVIDER_CODEX;
    let mounts = build_container_mounts(&s).unwrap();
    assert_eq!(
        find(&mounts, OciMountKind::Profile).container,
        "/home/agent/.codex"
    );
}

#[test]
fn admin_socket_is_never_mounted() {
    // The proxy slot pointed at the admin socket itself.
    let mut s = spec("work");
    s.proxy_socket = PathBuf::from("/run/user/1000/soramux.sock");
    assert_rejected(build_container_mounts(&s), "admin socket");

    // Any `soramux.sock`, even at an unexpected path.
    let mut s = spec("work");
    s.proxy_socket = PathBuf::from(format!("{DATA}/run/soramux.sock"));
    assert_rejected(build_container_mounts(&s), "admin socket");

    // A cache dir that contains the admin socket.
    let mut s = spec("work");
    s.caches.sccache_dir = Some(PathBuf::from("/run/user/1000"));
    assert_rejected(build_container_mounts(&s), "admin socket");

    // A valid plan never mentions the admin socket.
    let mounts = build_container_mounts(&spec("work")).unwrap();
    for m in &mounts {
        assert!(
            !Path::new("/run/user/1000/soramux.sock").starts_with(&m.host),
            "{m:?}"
        );
        assert_ne!(
            m.host.file_name().and_then(|n| n.to_str()),
            Some("soramux.sock")
        );
    }
}

#[test]
fn host_home_and_credential_dirs_are_never_mounted() {
    for (field, path) in [
        ("profile", "/home/alice/.claude"),
        ("profile", "/home/alice/.codex"),
        ("profile", "/home/alice/.config/opencode"),
        ("profile", "/home/alice/.gemini"),
        ("profile", "/home/alice"),
        ("worktree", "/home/alice"),
        ("worktree", "/home"),
        ("worktree", "/"),
        ("cache", "/home/alice/.claude/projects"),
        ("cache", "/home/alice/.ssh"),
    ] {
        let mut s = spec("work");
        let p = PathBuf::from(path);
        match field {
            "profile" => s.profile_dir = Some(p),
            "worktree" => {
                s.worktree_path = p;
                s.common_git_dir = None;
            }
            _ => s.caches.sccache_dir = Some(p),
        }
        let result = build_container_mounts(&s);
        assert!(
            matches!(result, Err(RuntimeError::InvalidSpec(_))),
            "{field} = {path} must be rejected, got {result:?}"
        );
    }

    let mounts = build_container_mounts(&spec("work")).unwrap();
    let home = Path::new(HOME);
    for m in &mounts {
        assert!(
            !home.starts_with(&m.host),
            "home (or ancestor) mounted: {m:?}"
        );
        for cred in [".claude", ".codex", ".gemini", ".config"] {
            assert!(
                !m.host.starts_with(home.join(cred)),
                "credential dir: {m:?}"
            );
        }
    }
}

#[test]
fn rejects_relative_unnormalized_and_repo_root_paths() {
    let mut s = spec("work");
    s.worktree_path = PathBuf::from("relative/wt");
    assert_rejected(build_container_mounts(&s), "absolute");

    let mut s = spec("work");
    s.profile_dir = Some(PathBuf::from(format!(
        "{DATA}/profiles/../../../../.claude"
    )));
    assert_rejected(build_container_mounts(&s), "normalized");

    // The "common git dir" must never be the repo root (it would contain the worktree).
    let mut s = spec("work");
    s.common_git_dir = Some(PathBuf::from(REPO));
    assert_rejected(build_container_mounts(&s), "repository root");

    // A profile is never a shared cache.
    let mut s = spec("work");
    s.caches.pnpm_store_dir = Some(PathBuf::from(format!("{DATA}/profiles/work")));
    assert_rejected(build_container_mounts(&s), "profile");
}

#[test]
fn two_profiles_produce_disjoint_mounts() {
    let a = build_container_mounts(&spec("work")).unwrap();
    let mut sb = spec("personal");
    sb.proxy_socket = PathBuf::from(format!("{DATA}/run/0191-other.sock"));
    sb.worktree_path = PathBuf::from(format!("{REPO}/.worktree/other"));
    let b = build_container_mounts(&sb).unwrap();

    let pa = find(&a, OciMountKind::Profile);
    let pb = find(&b, OciMountKind::Profile);
    assert_ne!(pa.host, pb.host);
    assert!(!pa.host.starts_with(&pb.host) && !pb.host.starts_with(&pa.host));
    // Neither container sees the other's profile, socket or worktree.
    for ma in &a {
        if ma.kind == OciMountKind::CommonGitDir {
            continue; // same repository by design
        }
        assert!(
            b.iter().all(|mb| mb.host != ma.host),
            "{ma:?} shared with B"
        );
    }
}

#[test]
fn container_paths_follow_the_mount_table() {
    let mounts = build_container_mounts(&spec("work")).unwrap();
    let cs = OciContainerSpec::new("img", "name", mounts);
    assert_eq!(
        cs.container_path(Path::new(&format!("{REPO}/.worktree/fix-login")))
            .unwrap(),
        "/workspace"
    );
    assert_eq!(
        cs.container_path(Path::new(&format!("{REPO}/.worktree/fix-login/src/lib.rs")))
            .unwrap(),
        "/workspace/src/lib.rs"
    );
    assert!(cs.container_path(Path::new("/etc")).is_err());
    assert!(cs.container_path(Path::new(HOME)).is_err());
}

#[test]
fn discovery_prefers_rootless_podman_over_docker() {
    let env = |k: &str| match k {
        "XDG_RUNTIME_DIR" => Some("/run/user/1000".to_owned()),
        "DOCKER_HOST" => Some("unix:///srv/docker.sock".to_owned()),
        _ => None,
    };
    let all = socket_candidates(env, Some(1000));
    let order: Vec<(OciEngineKind, OciSocketSource, &str)> = all
        .iter()
        .map(|c| (c.engine, c.source, c.address.as_str()))
        .collect();
    assert_eq!(
        order,
        vec![
            (
                OciEngineKind::Podman,
                OciSocketSource::XdgRuntimeDir,
                "/run/user/1000/podman/podman.sock"
            ),
            (
                OciEngineKind::Docker,
                OciSocketSource::DockerHost,
                "/srv/docker.sock"
            ),
            (
                OciEngineKind::Docker,
                OciSocketSource::DefaultUnix,
                "/var/run/docker.sock"
            ),
        ],
        "the XDG and /run/user candidates coincide and are deduplicated"
    );

    // Without XDG_RUNTIME_DIR, /run/user/<uid> is the rootless candidate.
    let podman = podman_socket_candidates(|_| None, Some(4242));
    assert_eq!(podman.len(), 1);
    assert_eq!(podman[0].address, "/run/user/4242/podman/podman.sock");
    assert_eq!(podman[0].source, OciSocketSource::RunUser);

    // When both exist, Podman wins; when only Docker exists, Docker is chosen.
    let both = resolve_socket(env, Some(1000), |_| true).unwrap();
    assert_eq!(both.engine, OciEngineKind::Podman);
    let docker_only =
        resolve_socket(env, Some(1000), |p| p == Path::new("/var/run/docker.sock")).unwrap();
    assert_eq!(docker_only.engine, OciEngineKind::Docker);
    assert_eq!(docker_only.source, OciSocketSource::DefaultUnix);
    assert!(resolve_socket(env, Some(1000), |_| false).is_none());
}

#[test]
fn docker_host_network_schemes_are_ignored() {
    let tcp = docker_socket_candidates(|k| {
        (k == "DOCKER_HOST").then(|| "tcp://10.0.0.1:2375".to_owned())
    });
    assert_eq!(tcp.len(), 1);
    assert_eq!(tcp[0].address, "/var/run/docker.sock");

    let podman_via_docker_host = docker_socket_candidates(|k| {
        (k == "DOCKER_HOST").then(|| "unix:///run/user/1000/podman/podman.sock".to_owned())
    });
    assert_eq!(podman_via_docker_host[0].engine, OciEngineKind::Podman);
}
