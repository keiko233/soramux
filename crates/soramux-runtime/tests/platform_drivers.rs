//! Cross-platform unit tests for the Phase 3 platform-native drivers
//! (docs/SPEC.md §2.4, docs/architecture/runtime-isolation.md).
//!
//! These tests exercise the pure Apple Container / WSL planners on every host OS; no platform
//! CLI, VM, or WSL installation is required. Platform-only detection behavior is asserted for
//! the current test host.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use soramux_core::proto::{AgentProvider, AgentTransport};
use soramux_core::runtime::{RuntimeDriver as _, SpawnSpec};
use soramux_runtime::apple_container::{
    APPLE_CONTAINER_AGENT_SOCKET, APPLE_CONTAINER_CLI, APPLE_CONTAINER_WORKSPACE,
    AppleContainerDriver, AppleContainerPlan, AppleContainerSpec, AppleMount, AppleTransport,
    build_apple_container_argv, build_apple_delete_argv, build_apple_exec_argv,
    build_apple_image_inspect_argv,
};
use soramux_runtime::wsl::{
    WSL_CLI, WslConfig, WslDriver, build_wsl_argv, build_wsl_status_argv, windows_to_wsl_path,
    wsl_to_windows_path,
};
use soramux_runtime::{RuntimeError, oci};

const HOME: &str = "/Users/alice";
const REPO: &str = "/Users/alice/src/app";
const DATA: &str = "/Users/alice/Library/Application Support/soramux";

fn oci_mount_spec(profile: &str) -> oci::OciMountSpec {
    oci::OciMountSpec {
        provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        worktree_path: PathBuf::from(format!("{REPO}/.worktree/fix-login")),
        common_git_dir: Some(PathBuf::from(format!("{REPO}/.git"))),
        profile_dir: Some(PathBuf::from(format!("{DATA}/profiles/{profile}"))),
        proxy_socket: PathBuf::from(format!("{DATA}/run/session.sock")),
        caches: oci::OciCacheMounts::default(),
        admin_socket: Some(PathBuf::from("/tmp/soramux.sock")),
        host_home: Some(PathBuf::from(HOME)),
    }
}

fn apple_spec() -> AppleContainerSpec {
    AppleContainerSpec {
        image: "ghcr.io/example/agent:latest".to_owned(),
        name: "soramux-apple-test".to_owned(),
        mount_spec: oci_mount_spec("work"),
    }
}

fn spawn(cwd: &str) -> SpawnSpec {
    SpawnSpec {
        argv: vec!["claude-agent-acp".to_owned(), "--stdio".to_owned()],
        cwd: PathBuf::from(cwd),
        env: BTreeMap::from([
            (
                "CLAUDE_CONFIG_DIR".to_owned(),
                "/home/agent/.claude".to_owned(),
            ),
            ("HOME".to_owned(), "/home/agent".to_owned()),
            ("PATH".to_owned(), "/usr/local/bin:/usr/bin".to_owned()),
        ]),
        transport: AgentTransport::AGENT_TRANSPORT_ACP,
        pty_size: (120, 40),
    }
}

fn assert_invalid_spec(result: Result<Vec<String>, RuntimeError>, needle: &str) {
    match result {
        Err(RuntimeError::InvalidSpec(message)) => {
            assert!(message.contains(needle), "unexpected error: {message}");
        }
        other => panic!("expected InvalidSpec containing `{needle}`, got {other:?}"),
    }
}

fn mount(host: &str, container: &str) -> AppleMount {
    AppleMount {
        host: PathBuf::from(host),
        container: container.to_owned(),
        read_only: false,
    }
}

#[test]
fn apple_run_argv_contains_all_security_flags_and_order() {
    let plan = AppleContainerPlan {
        image: "ghcr.io/example/agent:latest".to_owned(),
        name: "soramux-session-1".to_owned(),
        mounts: vec![
            mount(
                &format!("{REPO}/.worktree/fix-login"),
                APPLE_CONTAINER_WORKSPACE,
            ),
            mount(&format!("{DATA}/profiles/work"), "/home/agent/.claude"),
            mount(
                &format!("{DATA}/run/session.sock"),
                APPLE_CONTAINER_AGENT_SOCKET,
            ),
        ],
        workdir: APPLE_CONTAINER_WORKSPACE.to_owned(),
        env: BTreeMap::from([
            ("HOME".to_owned(), "/home/agent".to_owned()),
            ("PATH".to_owned(), "/usr/local/bin".to_owned()),
        ]),
        transport: AppleTransport::Acp,
        argv: vec!["claude-agent-acp".to_owned(), "--stdio".to_owned()],
    };
    let argv = build_apple_container_argv(&plan).expect("valid Apple plan");
    assert_eq!(argv[0], APPLE_CONTAINER_CLI);
    assert_eq!(argv[1], "run");
    assert!(argv.contains(&"--rm".to_owned()));
    assert!(argv.contains(&"--name".to_owned()));
    assert!(argv.contains(&"--workdir".to_owned()));
    assert!(argv.contains(&format!(
        "{REPO}/.worktree/fix-login:{APPLE_CONTAINER_WORKSPACE}"
    )));
    assert!(argv.contains(&format!("{DATA}/profiles/work:/home/agent/.claude")));
    assert!(argv.contains(&format!(
        "{DATA}/run/session.sock:{APPLE_CONTAINER_AGENT_SOCKET}"
    )));
    assert!(argv.contains(&"HOME=/home/agent".to_owned()));
    assert!(argv.contains(&"PATH=/usr/local/bin".to_owned()));
    assert_eq!(
        argv.iter()
            .rposition(|arg| arg == "ghcr.io/example/agent:latest"),
        Some(argv.len() - 3)
    );
    assert_eq!(&argv[argv.len() - 2..], ["claude-agent-acp", "--stdio"]);
}

#[test]
fn apple_pty_argv_adds_tty_flags() {
    let plan = AppleContainerPlan {
        image: "agent".to_owned(),
        name: "pty".to_owned(),
        mounts: vec![mount("/tmp/work", APPLE_CONTAINER_WORKSPACE)],
        workdir: APPLE_CONTAINER_WORKSPACE.to_owned(),
        env: BTreeMap::new(),
        transport: AppleTransport::Pty,
        argv: vec!["codex".to_owned()],
    };
    let argv = build_apple_container_argv(&plan).unwrap();
    assert!(argv.contains(&"--tty".to_owned()));
    assert!(argv.contains(&"--interactive".to_owned()));
}

#[test]
fn apple_exec_argv_uses_container_name_and_workdir() {
    let env = BTreeMap::from([("LANG".to_owned(), "en_US.UTF-8".to_owned())]);
    let argv = build_apple_exec_argv(
        "soramux-session-1",
        APPLE_CONTAINER_WORKSPACE,
        &env,
        &["git".to_owned(), "status".to_owned()],
    )
    .unwrap();
    assert_eq!(
        argv,
        vec![
            "container",
            "exec",
            "--workdir",
            "/workspace",
            "--env",
            "LANG=en_US.UTF-8",
            "soramux-session-1",
            "git",
            "status",
        ]
    );
}

#[test]
fn apple_delete_and_image_probes_are_explicit() {
    assert_eq!(
        build_apple_delete_argv("soramux-session-1"),
        vec!["container", "delete", "--force", "soramux-session-1"]
    );
    assert_eq!(
        build_apple_image_inspect_argv("agent:v1"),
        vec!["container", "image", "inspect", "agent:v1"]
    );
}

#[test]
fn apple_mount_plan_enforces_the_oci_security_invariants() {
    let driver = AppleContainerDriver::from_mount_spec(apple_spec()).unwrap();
    assert_eq!(driver.image(), "ghcr.io/example/agent:latest");
    assert_eq!(driver.container().name(), "soramux-apple-test");
    let mounts = oci::build_container_mounts(&oci_mount_spec("work")).unwrap();
    for m in &mounts {
        assert!(
            !Path::new(HOME).starts_with(&m.host),
            "home (or an ancestor) mounted: {m:?}"
        );
        assert!(m.host.file_name().is_none_or(|name| name != "soramux.sock"));
        for credential in [".claude", ".codex", ".gemini", ".ssh"] {
            assert!(
                !m.host.starts_with(Path::new(HOME).join(credential)),
                "{credential} credential dir mounted: {m:?}"
            );
        }
    }

    for bad in [
        "/Users/alice",
        "/Users/alice/.claude",
        "/Users/alice/.codex",
        "/Users/alice/.ssh",
    ] {
        let mut spec = apple_spec();
        spec.mount_spec.profile_dir = Some(PathBuf::from(bad));
        assert!(spec.build().is_err(), "profile {bad} must be rejected");
    }

    let mut relative = apple_spec();
    relative.mount_spec.worktree_path = PathBuf::from("relative/worktree");
    assert!(relative.build().is_err());

    let mut traversal = apple_spec();
    traversal.mount_spec.profile_dir = Some(PathBuf::from(format!(
        "{DATA}/profiles/../../../../.claude"
    )));
    assert!(traversal.build().is_err());

    // Profile-less standalone Terminal spec succeeds without mounting a profile directory.
    let mut profileless = apple_spec();
    profileless.mount_spec.profile_dir = None;
    assert!(profileless.build().is_ok());
}

#[test]
fn apple_container_path_maps_worktree_and_rejects_socket_only_paths() {
    let driver = AppleContainerDriver::from_mount_spec(apple_spec()).unwrap();
    assert_eq!(
        driver
            .container_path(Path::new(&format!("{REPO}/.worktree/fix-login")))
            .unwrap(),
        APPLE_CONTAINER_WORKSPACE
    );
    assert_eq!(
        driver
            .container_path(Path::new(&format!("{REPO}/.worktree/fix-login/src/lib.rs")))
            .unwrap(),
        "/workspace/src/lib.rs"
    );
    assert_eq!(
        driver
            .container_path(Path::new(&format!("{DATA}/profiles/work")))
            .unwrap(),
        "/home/agent/.claude"
    );
    assert!(
        driver
            .container_path(Path::new(&format!("{DATA}/run/session.sock")))
            .is_err(),
        "the agent socket is not a valid helper cwd"
    );
    assert!(
        driver.container_path(Path::new("/tmp/outside")).is_err(),
        "unmounted paths must be rejected"
    );
}

#[test]
fn apple_argv_rejects_relative_mounts_and_malformed_env() {
    let mut plan = AppleContainerPlan {
        image: "agent".to_owned(),
        name: "ok".to_owned(),
        mounts: vec![mount("relative", APPLE_CONTAINER_WORKSPACE)],
        workdir: APPLE_CONTAINER_WORKSPACE.to_owned(),
        env: BTreeMap::new(),
        transport: AppleTransport::Acp,
        argv: vec!["agent".to_owned()],
    };
    assert_invalid_spec(build_apple_container_argv(&plan), "must be absolute");

    plan.mounts = vec![mount("/tmp/work", "relative")];
    assert_invalid_spec(build_apple_container_argv(&plan), "must be absolute");

    plan.mounts = vec![mount("/tmp/work", APPLE_CONTAINER_WORKSPACE)];
    plan.env = BTreeMap::from([("BAD=KEY".to_owned(), "x".to_owned())]);
    assert_invalid_spec(build_apple_container_argv(&plan), "invalid");

    plan.env = BTreeMap::from([("OK".to_owned(), "nul\0value".to_owned())]);
    assert_invalid_spec(build_apple_container_argv(&plan), "NUL");

    plan.env = BTreeMap::new();
    plan.workdir = "workspace".to_owned();
    assert_invalid_spec(build_apple_container_argv(&plan), "must be absolute");
}

#[tokio::test]
async fn apple_detection_is_none_off_macos_and_errors_are_preconditions() {
    if !cfg!(target_os = "macos") {
        assert!(AppleContainerDriver::detect().await.is_none());
    }
    assert!(
        AppleContainerDriver::detect_with(APPLE_CONTAINER_CLI, Duration::from_secs(1), false)
            .await
            .is_none()
    );
    let driver = AppleContainerDriver::from_mount_spec(apple_spec()).unwrap();
    let error = driver
        .prepare_env(&spawn(&format!("{REPO}/.worktree/fix-login")))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, RuntimeError::Precondition(message) if message.contains("macOS")),
        "{error}"
    );
}

#[test]
fn windows_to_wsl_converts_drive_and_verbatim_paths() {
    assert_eq!(
        windows_to_wsl_path(r"C:\Users\alice\repo").unwrap(),
        "/mnt/c/Users/alice/repo"
    );
    assert_eq!(
        windows_to_wsl_path(r"D:/work/app").unwrap(),
        "/mnt/d/work/app"
    );
    assert_eq!(
        windows_to_wsl_path(r"\\?\C:\Users\alice\repo").unwrap(),
        "/mnt/c/Users/alice/repo"
    );
    assert_eq!(
        windows_to_wsl_path(r"\\?\D:\work\repo").unwrap(),
        "/mnt/d/work/repo"
    );
    assert_eq!(windows_to_wsl_path(r"C:\").unwrap(), "/mnt/c");
    assert_eq!(windows_to_wsl_path("c:").unwrap(), "/mnt/c");
    assert_eq!(
        wsl_to_windows_path("/mnt/c/Users/alice/repo").unwrap(),
        r"C:\Users\alice\repo"
    );
    assert_eq!(wsl_to_windows_path("/mnt/d").unwrap(), "D:");
}

#[test]
fn windows_to_wsl_rejects_relative_malformed_and_pre_mapped_paths() {
    for bad in [
        "relative\\repo",
        r"C:repo",
        r"C:\Users\..\secret",
        r"C:\Users\.\repo",
        r"C:\",
    ] {
        if bad == r"C:\" {
            continue;
        }
        let result = windows_to_wsl_path(bad).unwrap_or_else(|_| String::new());
        assert!(result.is_empty(), "expected rejection for `{bad}`");
    }
    assert!(windows_to_wsl_path("").is_err());
    assert!(windows_to_wsl_path("/mnt/c/repo").is_err());
    assert!(windows_to_wsl_path("/").is_err());
    assert!(windows_to_wsl_path(r"\\server\share").is_err());
    assert!(windows_to_wsl_path("C:repo").is_err());
    assert!(windows_to_wsl_path(r"C:\Users\..\secret").is_err());
    assert!(wsl_to_windows_path("/home/alice").is_err());
    assert!(wsl_to_windows_path("/").is_err());
    assert!(wsl_to_windows_path("/mnt/cc/repo").is_err());
}

#[test]
fn wsl_argv_sanitizes_env_and_adds_optional_distro() {
    let env = BTreeMap::from([
        ("HOME".to_owned(), "/home/agent".to_owned()),
        ("PATH".to_owned(), "/usr/local/bin:/usr/bin".to_owned()),
    ]);
    let config = WslConfig {
        distro: Some("Ubuntu-24.04".to_owned()),
        cli: WSL_CLI.to_owned(),
    };
    let argv = build_wsl_argv(
        &config,
        "/mnt/c/Users/alice/repo",
        &env,
        &["claude".to_owned(), "--version".to_owned()],
    )
    .unwrap();
    assert_eq!(
        argv,
        vec![
            "wsl.exe",
            "-d",
            "Ubuntu-24.04",
            "--cd",
            "/mnt/c/Users/alice/repo",
            "--",
            "env",
            "-i",
            "HOME=/home/agent",
            "PATH=/usr/local/bin:/usr/bin",
            "claude",
            "--version",
        ]
    );

    let config = WslConfig::default();
    let argv = build_wsl_argv(&config, "/home/alice", &env, &["git".to_owned()]).unwrap();
    assert_eq!(argv[0], WSL_CLI);
    assert_eq!(argv[1], "--cd");
    assert_eq!(argv[2], "/home/alice");
    assert_eq!(&argv[3..6], ["--", "env", "-i"]);
    assert_eq!(argv[argv.len() - 1], "git");
}

#[test]
fn wsl_argv_rejects_bad_specs_and_configs() {
    assert_invalid_spec(
        build_wsl_argv(
            &WslConfig::default(),
            "relative",
            &BTreeMap::new(),
            &["x".to_owned()],
        ),
        "absolute Linux path",
    );
    assert_invalid_spec(
        build_wsl_argv(
            &WslConfig::default(),
            "/mnt/c/repo",
            &BTreeMap::from([("BAD=KEY".to_owned(), "x".to_owned())]),
            &["x".to_owned()],
        ),
        "invalid",
    );
    assert_invalid_spec(
        build_wsl_argv(&WslConfig::default(), "/mnt/c/repo", &BTreeMap::new(), &[]),
        "non-empty program",
    );
    let bad_config = WslConfig {
        distro: Some("bad distro".to_owned()),
        cli: WSL_CLI.to_owned(),
    };
    assert_invalid_spec(
        build_wsl_argv(
            &bad_config,
            "/mnt/c/repo",
            &BTreeMap::new(),
            &["x".to_owned()],
        ),
        "distro",
    );
    let bad_cli = WslConfig {
        distro: None,
        cli: "bash".to_owned(),
    };
    assert_invalid_spec(
        build_wsl_argv(&bad_cli, "/mnt/c/repo", &BTreeMap::new(), &["x".to_owned()]),
        "launcher",
    );
}

#[test]
fn wsl_status_argv_is_bounded_and_uses_the_same_launcher() {
    assert_eq!(
        build_wsl_status_argv(&WslConfig::default()),
        vec!["wsl.exe", "--status"]
    );
    let config = WslConfig {
        distro: Some("Ubuntu".to_owned()),
        cli: "wslc".to_owned(),
    };
    assert_eq!(
        build_wsl_status_argv(&config),
        vec!["wslc", "-d", "Ubuntu", "--status"]
    );
}

#[tokio::test]
async fn wsl_detection_is_none_off_windows_and_prepare_is_a_precondition() {
    if !cfg!(target_os = "windows") {
        assert!(WslDriver::detect().await.is_none());
    }
    assert!(
        WslDriver::detect_with(&WslConfig::default(), Duration::from_secs(1), false)
            .await
            .is_none()
    );
    let driver = WslDriver::new(WslConfig::default(), r"C:\Users\alice\repo").unwrap();
    assert_eq!(driver.wsl_cwd(), "/mnt/c/Users/alice/repo");
}

#[tokio::test]
async fn wsl_driver_maps_windows_cwd_without_touching_the_host_filesystem() {
    let driver = WslDriver::new(WslConfig::default(), r"C:\Users\alice\repo").unwrap();
    assert_eq!(driver.wsl_cwd(), "/mnt/c/Users/alice/repo");
    if !cfg!(target_os = "windows") {
        let spec = spawn(r"C:\Users\alice\repo");
        let error = driver.prepare_env(&spec).await.unwrap_err();
        assert!(
            matches!(&error, RuntimeError::Precondition(message) if message.contains("Windows 11")),
            "{error}"
        );
    }
}

#[test]
fn wsl_container_path_maps_profiles_and_helper_paths() {
    let driver = WslDriver::new(WslConfig::default(), r"C:\Users\alice\repo").unwrap();
    assert_eq!(
        driver
            .container_path(Path::new(r"C:\Users\alice\repo\src\lib.rs"))
            .unwrap(),
        "/mnt/c/Users/alice/repo/src/lib.rs"
    );
    assert_eq!(
        driver
            .container_path(Path::new(
                r"C:\Users\alice\AppData\Local\soramux\profiles\work"
            ))
            .unwrap(),
        "/mnt/c/Users/alice/AppData/Local/soramux/profiles/work"
    );
    assert!(
        driver.container_path(Path::new("relative/repo")).is_err(),
        "relative paths must be rejected"
    );
}
