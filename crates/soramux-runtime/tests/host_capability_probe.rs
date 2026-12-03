//! End-to-end tests for [`HostCapabilityProbe`] provider chains, ACP probe-only sessions,
//! scratch directory cleanup, and secret redaction.
//!
//! Uses a custom `main` (`harness = false`): when invoked with `--mock-acp-agent`, this test
//! binary runs an official `agent-client-protocol` SDK mock agent over stdin/stdout so temp-`PATH`
//! wrapper scripts (`codex-acp`, `claude-agent-acp`, `agy`, `opencode`) exercise the full
//! `HostDriver` -> `AcpSessionHandle::probe` -> teardown pipeline.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "integration test binary with custom harness"
)]

use std::process::ExitCode;

type TestCase = (&'static str, fn(&tokio::runtime::Runtime));

fn all_tests() -> Vec<TestCase> {
    vec![
        ("unsupported_providers_and_non_host_runtimes", |rt| {
            rt.block_on(cases::unsupported_providers_and_non_host_runtimes());
        }),
        #[cfg(unix)]
        ("codex_prefers_fresh_local_cache_without_spawning", |rt| {
            rt.block_on(cases::codex_prefers_fresh_local_cache_without_spawning());
        }),
        #[cfg(unix)]
        (
            "codex_falls_back_to_debug_models_on_stale_or_force_and_redacts_errors",
            |rt| {
                rt.block_on(
                    cases::codex_falls_back_to_debug_models_on_stale_or_force_and_redacts_errors(),
                );
            },
        ),
        #[cfg(unix)]
        ("codex_falls_back_to_codex_acp_when_cli_fails", |rt| {
            rt.block_on(cases::codex_falls_back_to_codex_acp_when_cli_fails());
        }),
        #[cfg(unix)]
        (
            "claude_absent_returns_none_and_never_invokes_claude_cli",
            |rt| {
                rt.block_on(cases::claude_absent_returns_none_and_never_invokes_claude_cli());
            },
        ),
        #[cfg(unix)]
        ("claude_acp_probe_and_auth_required_redaction", |rt| {
            rt.block_on(cases::claude_acp_probe_and_auth_required_redaction());
        }),
        #[cfg(unix)]
        ("antigravity_acp_probe_passes_isolation_args", |rt| {
            rt.block_on(cases::antigravity_acp_probe_passes_isolation_args());
        }),
        #[cfg(unix)]
        ("antigravity_cli_probe_uses_home_isolation_and_wins", |rt| {
            rt.block_on(cases::antigravity_cli_probe_uses_home_isolation_and_wins());
        }),
        #[cfg(unix)]
        ("antigravity_cli_models_with_efforts_skip_acp_probe", |rt| {
            rt.block_on(cases::antigravity_cli_models_with_efforts_skip_acp_probe());
        }),
        #[cfg(unix)]
        ("antigravity_cli_malformed_falls_back_to_acp", |rt| {
            rt.block_on(cases::antigravity_cli_malformed_falls_back_to_acp());
        }),
        #[cfg(unix)]
        (
            "antigravity_cli_auth_required_and_malformed_fall_back",
            |rt| {
                rt.block_on(cases::antigravity_cli_auth_required_and_malformed_fall_back());
            },
        ),
        #[cfg(unix)]
        ("opencode_cli_force_refresh_and_acp_fallback", |rt| {
            rt.block_on(cases::opencode_cli_force_refresh_and_acp_fallback());
        }),
        #[cfg(unix)]
        ("timeout_cleans_up_scratch_dir", |rt| {
            rt.block_on(cases::timeout_cleans_up_scratch_dir());
        }),
        #[cfg(unix)]
        (
            "probe_launches_resolved_entrypoint_outside_path_and_skips_when_none",
            |rt| {
                rt.block_on(
                    cases::probe_launches_resolved_entrypoint_outside_path_and_skips_when_none(),
                );
            },
        ),
        #[cfg(unix)]
        (
            "probe_skips_tier4_runner_entrypoint_without_spawning",
            |rt| {
                rt.block_on(cases::probe_skips_tier4_runner_entrypoint_without_spawning());
            },
        ),
        #[cfg(unix)]
        (
            "missing_cli_is_not_fatal_when_acp_entrypoint_is_present",
            |rt| {
                rt.block_on(cases::missing_cli_is_not_fatal_when_acp_entrypoint_is_present());
            },
        ),
        #[cfg(unix)]
        (
            "custom_probe_isolates_xdg_config_dir_and_env_layers",
            |rt| {
                rt.block_on(cases::custom_probe_isolates_xdg_config_dir_and_env_layers());
            },
        ),
        #[cfg(unix)]
        ("registry_probe_redacts_entrypoint_and_override_env", |rt| {
            rt.block_on(cases::registry_probe_redacts_entrypoint_and_override_env());
        }),
    ]
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--mock-acp-agent") {
        return mock_agent::run(&args);
    }

    let tests = all_tests();

    if args.iter().any(|arg| arg == "--list") {
        for (name, _) in &tests {
            println!("{name}: test");
        }
        return ExitCode::SUCCESS;
    }

    let filter = args
        .iter()
        .skip(1)
        .find(|arg| !arg.starts_with('-'))
        .map(String::as_str);

    let selected: Vec<_> = tests
        .into_iter()
        .filter(|(name, _)| filter.is_none_or(|f| name.contains(f)))
        .collect();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    println!("running {} tests", selected.len());
    let mut passed = 0usize;
    let mut failed = 0usize;
    for (name, func) in selected {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| func(&runtime)));
        if res.is_ok() {
            println!("test {name} ... ok");
            passed += 1;
        } else {
            println!("test {name} ... FAILED");
            failed += 1;
        }
    }
    let summary = if failed == 0 { "ok" } else { "FAILED" };
    println!("\ntest result: {summary}. {passed} passed; {failed} failed");
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

mod mock_agent {
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::{Arc, Mutex};

    use agent_client_protocol::v1::schema::{
        AgentCapabilities, AuthMethod, AuthMethodAgent, CloseSessionRequest, CloseSessionResponse,
        Implementation, InitializeRequest, InitializeResponse, NewSessionRequest,
        NewSessionResponse, PromptRequest, PromptResponse, SessionCapabilities,
        SessionCloseCapabilities, SessionConfigOption, SessionConfigOptionCategory,
        SessionConfigSelectOption, StopReason,
    };
    use agent_client_protocol::{Agent, ByteStreams, ErrorCode};
    use serde::{Deserialize, Serialize};
    use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

    #[derive(Debug, Default, Serialize, Deserialize)]
    pub struct ObservedProbe {
        pub forwarded_args: Vec<String>,
        pub cwd: Option<String>,
        pub fs_read: Option<bool>,
        pub fs_write: Option<bool>,
        pub terminal: Option<bool>,
        pub mcp_servers_len: Option<usize>,
        pub init_calls: u32,
        pub new_session_calls: u32,
        pub close_session_calls: u32,
        pub prompt_calls: u32,
        pub claude_config_dir: Option<String>,
        pub codex_home: Option<String>,
        pub xdg_config_home: Option<String>,
        pub xdg_data_home: Option<String>,
        pub my_agent_home: Option<String>,
        pub path_env: Option<String>,
        pub shared_var: Option<String>,
        pub runner_only: Option<String>,
        pub has_session_token: bool,
    }

    struct AgentOpts {
        log_file: Option<PathBuf>,
        auth_error: Option<String>,
        advertise_close: bool,
        model_id: String,
        forwarded_args: Vec<String>,
    }

    fn parse_agent_args(args: &[String]) -> AgentOpts {
        let mut opts = AgentOpts {
            log_file: None,
            auth_error: None,
            advertise_close: false,
            model_id: "mock-acp-model".to_owned(),
            forwarded_args: Vec::new(),
        };
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--advertise-close" => {
                    opts.advertise_close = true;
                    i += 1;
                }
                "--log-file" if i + 1 < args.len() => {
                    opts.log_file = Some(PathBuf::from(&args[i + 1]));
                    i += 2;
                }
                "--auth-error" if i + 1 < args.len() => {
                    opts.auth_error = Some(args[i + 1].clone());
                    i += 2;
                }
                "--model-id" if i + 1 < args.len() => {
                    opts.model_id.clone_from(&args[i + 1]);
                    i += 2;
                }
                "--" => {
                    opts.forwarded_args.extend(args[i + 1..].iter().cloned());
                    break;
                }
                _ => i += 1,
            }
        }
        opts
    }

    fn sample_config_options(model_id: &str) -> Vec<SessionConfigOption> {
        vec![
            SessionConfigOption::select(
                "model",
                "Model",
                model_id.to_owned(),
                vec![
                    SessionConfigSelectOption::new(model_id.to_owned(), "Mock ACP Model")
                        .description("Advertised by ACP"),
                    SessionConfigSelectOption::new("mock-alt", "Mock Alt"),
                ],
            )
            .category(SessionConfigOptionCategory::Model),
            SessionConfigOption::select(
                "thought_level",
                "Reasoning Effort",
                "high",
                vec![
                    SessionConfigSelectOption::new("low", "Low"),
                    SessionConfigSelectOption::new("high", "High"),
                ],
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        ]
    }

    fn persist_observation(log_file: Option<&PathBuf>, obs: &Mutex<ObservedProbe>) {
        if let Some(path) = log_file {
            let snapshot = obs.lock().unwrap();
            let json = serde_json::to_string_pretty(&*snapshot).expect("serialize observation");
            let _ = std::fs::write(path, json);
        }
    }

    async fn serve_agent(
        opts: AgentOpts,
        obs: Arc<Mutex<ObservedProbe>>,
        log_file: Option<PathBuf>,
    ) {
        let (o1, o2, o3, o4) = (
            Arc::clone(&obs),
            Arc::clone(&obs),
            Arc::clone(&obs),
            Arc::clone(&obs),
        );
        let (l1, l2, l3, l4) = (
            log_file.clone(),
            log_file.clone(),
            log_file.clone(),
            log_file,
        );
        let advertise_close = opts.advertise_close;
        let auth_err_init = opts.auth_error.is_some();
        let auth_err_new = opts.auth_error;
        let model_for_new = opts.model_id;

        let _ = Agent
            .v1()
            .name("mock-probe-subprocess")
            .on_receive_request(
                async move |req: InitializeRequest, responder, _cx| {
                    {
                        let mut g = o1.lock().unwrap();
                        g.init_calls += 1;
                        g.fs_read = Some(req.client_capabilities.fs.read_text_file);
                        g.fs_write = Some(req.client_capabilities.fs.write_text_file);
                        g.terminal = Some(req.client_capabilities.terminal);
                    }
                    persist_observation(l1.as_ref(), &o1);
                    let mut session_caps = SessionCapabilities::new();
                    if advertise_close {
                        session_caps = session_caps.close(SessionCloseCapabilities::new());
                    }
                    let mut resp = InitializeResponse::new(req.protocol_version)
                        .agent_capabilities(
                            AgentCapabilities::new().session_capabilities(session_caps),
                        )
                        .agent_info(Implementation::new("mock-probe-subprocess", "1.0.0"));
                    if auth_err_init {
                        resp = resp.auth_methods(vec![AuthMethod::Agent(AuthMethodAgent::new(
                            "oauth",
                            "OAuth Login",
                        ))]);
                    }
                    responder.respond(resp)
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: NewSessionRequest, responder, _cx| {
                    {
                        let mut g = o2.lock().unwrap();
                        g.new_session_calls += 1;
                        g.cwd = Some(req.cwd.to_string_lossy().into_owned());
                        g.mcp_servers_len = Some(req.mcp_servers.len());
                    }
                    persist_observation(l2.as_ref(), &o2);
                    if let Some(msg) = &auth_err_new {
                        return responder.respond_with_error(agent_client_protocol::Error::new(
                            ErrorCode::AUTH_REQUIRED,
                            msg.clone(),
                        ));
                    }
                    responder.respond(
                        NewSessionResponse::new("probe-sess-1")
                            .config_options(sample_config_options(&model_for_new)),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_req: CloseSessionRequest, responder, _cx| {
                    o3.lock().unwrap().close_session_calls += 1;
                    persist_observation(l3.as_ref(), &o3);
                    responder.respond(CloseSessionResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_req: PromptRequest, responder, _cx| {
                    o4.lock().unwrap().prompt_calls += 1;
                    persist_observation(l4.as_ref(), &o4);
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(ByteStreams::new(
                tokio::io::stdout().compat_write(),
                tokio::io::stdin().compat(),
            ))
            .await;
    }

    pub fn run(args: &[String]) -> ExitCode {
        let mut opts = parse_agent_args(args);
        let log_file = opts.log_file.take();
        let obs = Arc::new(Mutex::new(ObservedProbe {
            forwarded_args: std::mem::take(&mut opts.forwarded_args),
            claude_config_dir: std::env::var("CLAUDE_CONFIG_DIR").ok(),
            codex_home: std::env::var("CODEX_HOME").ok(),
            xdg_config_home: std::env::var("XDG_CONFIG_HOME").ok(),
            xdg_data_home: std::env::var("XDG_DATA_HOME").ok(),
            my_agent_home: std::env::var("MY_AGENT_HOME").ok(),
            path_env: std::env::var("PATH").ok(),
            shared_var: std::env::var("SHARED_VAR").ok(),
            runner_only: std::env::var("RUNNER_ONLY").ok(),
            has_session_token: std::env::var_os("SORAMUX_SESSION_TOKEN").is_some(),
            ..Default::default()
        }));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("agent tokio runtime");
        rt.block_on(serve_agent(opts, Arc::clone(&obs), log_file.clone()));
        persist_observation(log_file.as_ref(), &obs);
        ExitCode::SUCCESS
    }
}

mod cases {
    use std::collections::BTreeMap;
    use std::path::Path;
    #[cfg(unix)]
    use std::time::Duration;

    use soramux_core::agent::{ResolvedAcpEntrypoint, builtin_provider_id};
    use soramux_core::proto::{AgentProvider, CapabilitySource, ResolutionSource, RuntimeKind};
    use soramux_runtime::capability::{
        CapabilityProbe as _, CapabilityProbeError, CapabilityProbeRequest, HostCapabilityProbe,
    };

    #[cfg(unix)]
    use super::mock_agent::ObservedProbe;

    #[cfg(unix)]
    const CODEX_DEBUG_FIXTURE: &str = include_str!("fixtures/capability/codex_debug_models.json");
    #[cfg(unix)]
    const OPENCODE_MODELS_FIXTURE: &str = include_str!("fixtures/capability/opencode_models.txt");
    #[cfg(unix)]
    const AGY_MODELS_FIXTURE: &str = include_str!("fixtures/capability/antigravity_models.json");
    #[cfg(unix)]
    const AGY_UNAUTHENTICATED_FIXTURE: &str =
        include_str!("fixtures/capability/antigravity_models_unauthenticated.json");

    fn make_request(
        provider: AgentProvider,
        isolated_config_dir: &Path,
        data_dir: &Path,
        force: bool,
    ) -> CapabilityProbeRequest {
        CapabilityProbeRequest {
            provider,
            provider_id: builtin_provider_id(provider).unwrap_or_default().to_owned(),
            profile_id: "01950000-0000-7000-8000-000000000001".to_owned(),
            isolated_config_dir: isolated_config_dir.to_path_buf(),
            extra_env: BTreeMap::new(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
            force,
            data_dir: data_dir.to_path_buf(),
            acp_entrypoint: None,
            override_env: BTreeMap::new(),
            node_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
        }
    }

    #[cfg(unix)]
    fn make_entrypoint(
        provider_id: &str,
        argv: Vec<String>,
        source: ResolutionSource,
    ) -> ResolvedAcpEntrypoint {
        ResolvedAcpEntrypoint {
            provider_id: provider_id.to_owned(),
            argv,
            env: BTreeMap::new(),
            override_env: BTreeMap::new(),
            config_dir_env: None,
            node_bin_dir: None,
            source,
            adapter_identity: "test".to_owned(),
            fingerprint_paths: Vec::new(),
        }
    }

    #[cfg(unix)]
    fn write_executable(dir: &Path, name: &str, script: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn write_acp_wrapper(dir: &Path, name: &str, log_file: &Path, extra_agent_flags: &str) {
        let exe = std::env::current_exe().unwrap();
        let script = format!(
            "#!/bin/sh\nexec \"{}\" --mock-acp-agent --log-file \"{}\" {} -- \"$@\"\n",
            exe.display(),
            log_file.display(),
            extra_agent_flags
        );
        write_executable(dir, name, &script);
    }

    #[cfg(unix)]
    fn assert_probe_dir_clean(data_dir: &Path) {
        let probe_root = data_dir.join("probe");
        if probe_root.exists() {
            let remaining: Vec<_> = std::fs::read_dir(&probe_root)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(remaining, Vec::<std::path::PathBuf>::new());
        }
    }

    #[cfg(unix)]
    fn path_with_system(bin_dir: &Path) -> std::ffi::OsString {
        let mut combined = std::ffi::OsString::from(bin_dir.as_os_str());
        combined.push(":/usr/bin:/bin");
        combined
    }

    pub async fn unsupported_providers_and_non_host_runtimes() {
        let tmp = tempfile::tempdir().unwrap();
        let profile_dir = tmp.path().join("profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let probe = HostCapabilityProbe::new();

        for provider in [
            AgentProvider::AGENT_PROVIDER_CURSOR,
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            AgentProvider::AGENT_PROVIDER_UNSPECIFIED,
        ] {
            let err = probe
                .probe(make_request(provider, &profile_dir, &data_dir, false))
                .await
                .unwrap_err();
            assert!(
                matches!(err, CapabilityProbeError::UnsupportedProvider(p) if p == provider),
                "unexpected error for {provider:?}: {err}"
            );
        }

        for runtime in [
            RuntimeKind::RUNTIME_KIND_PODMAN,
            RuntimeKind::RUNTIME_KIND_DOCKER,
            RuntimeKind::RUNTIME_KIND_WSL,
            RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER,
        ] {
            let mut req = make_request(
                AgentProvider::AGENT_PROVIDER_CODEX,
                &profile_dir,
                &data_dir,
                false,
            );
            req.runtime_kind = runtime;
            let err = probe.probe(req).await.unwrap_err();
            assert!(
                matches!(err, CapabilityProbeError::UnsupportedRuntime(r) if r == runtime),
                "unexpected error for {runtime:?}: {err}"
            );
        }
    }

    #[cfg(unix)]
    pub async fn codex_prefers_fresh_local_cache_without_spawning() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("codex-home");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        let marker = tmp.path().join("codex-spawned");
        write_executable(
            &bin_dir,
            "codex",
            &format!("#!/bin/sh\ntouch \"{}\"\nexit 99\n", marker.display()),
        );

        let now = jiff::Timestamp::now().to_string();
        let cache_json = format!(
            r#"{{
                "client_version": "0.172.0",
                "fetched_at": "{now}",
                "models": [
                    {{
                        "slug": "gpt-6-luna",
                        "display_name": "GPT-6-Luna",
                        "default_reasoning_level": "medium",
                        "supported_reasoning_levels": [{{"effort": "medium", "description": "Balanced"}}],
                        "visibility": "list"
                    }}
                ]
            }}"#
        );
        std::fs::write(profile_dir.join("models_cache.json"), cache_json).unwrap();

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "codex",
            vec![bin_dir.join("codex-acp").to_string_lossy().into_owned()],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        ));
        let outcome = probe.probe(req).await.unwrap();

        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE
        );
        assert_eq!(outcome.models.len(), 1);
        assert_eq!(outcome.models[0].id, "gpt-6-luna");
        assert_eq!(outcome.models[0].default_effort, "medium");
        assert!(!marker.exists(), "local cache hit must not spawn codex");
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn codex_falls_back_to_debug_models_on_stale_or_force_and_redacts_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("codex-home");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        let args_log = tmp.path().join("codex-args.txt");
        let fixture_path = tmp.path().join("codex_debug.json");
        std::fs::write(&fixture_path, CODEX_DEBUG_FIXTURE).unwrap();

        write_executable(
            &bin_dir,
            "codex",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"{}\"\nprintf 'CODEX_HOME=%s\\n' \"$CODEX_HOME\" >> \"{}\"\ncat \"{}\"\n",
                args_log.display(),
                args_log.display(),
                fixture_path.display()
            ),
        );

        // Write a stale models_cache.json (from 2020) so step 1 falls through to step 2.
        std::fs::write(
            profile_dir.join("models_cache.json"),
            r#"{"client_version":"0.1.0","fetched_at":"2020-01-01T00:00:00Z","models":[{"slug":"old","visibility":"list"}]}"#,
        )
        .unwrap();

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "codex",
            vec![bin_dir.join("codex-acp").to_string_lossy().into_owned()],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        ));
        let outcome = probe.probe(req).await.unwrap();

        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        assert_eq!(outcome.models.len(), 1);
        assert_eq!(outcome.models[0].id, "gpt-6.2-sol");
        let recorded = std::fs::read_to_string(&args_log).unwrap();
        assert!(recorded.starts_with("debug models\n"), "{recorded}");
        assert!(!recorded.contains("--bundled"), "{recorded}");
        assert!(
            recorded.contains(&format!("CODEX_HOME={}", profile_dir.display())),
            "{recorded}"
        );
        assert_probe_dir_clean(&data_dir);

        // Fresh cache is bypassed when `force = true`.
        let now = jiff::Timestamp::now().to_string();
        std::fs::write(
            profile_dir.join("models_cache.json"),
            format!(r#"{{"fetched_at":"{now}","models":[{{"slug":"cached-only","visibility":"list"}}]}}"#),
        )
        .unwrap();
        let forced = probe
            .probe(make_request(
                AgentProvider::AGENT_PROVIDER_CODEX,
                &profile_dir,
                &data_dir,
                true,
            ))
            .await
            .unwrap();
        assert_eq!(forced.source, CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE);
        assert_eq!(forced.models[0].id, "gpt-6.2-sol");

        // Failing `codex debug models` redacts `extra_env` secrets and `sk-*` tokens in stderr.
        write_executable(
            &bin_dir,
            "codex",
            "#!/bin/sh\necho \"boom custom=super-secret-profile-val key=sk-live-secret999\" >&2\nexit 1\n",
        );
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &profile_dir,
            &data_dir,
            true,
        );
        req.extra_env.insert(
            "OPENAI_API_KEY".to_owned(),
            "super-secret-profile-val".to_owned(),
        );
        let err = probe.probe(req).await.unwrap_err();
        match err {
            CapabilityProbeError::CommandFailed { stderr, .. } => {
                assert!(!stderr.contains("super-secret-profile-val"), "{stderr}");
                assert!(!stderr.contains("sk-live-secret999"), "{stderr}");
                assert!(stderr.contains("[REDACTED]"), "{stderr}");
            }
            other => panic!("expected CommandFailed, got {other:?}"),
        }
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn codex_falls_back_to_codex_acp_when_cli_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("codex-home");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        write_executable(&bin_dir, "codex", "#!/bin/sh\nexit 2\n");
        let acp_log = tmp.path().join("codex-acp.json");
        write_acp_wrapper(
            &bin_dir,
            "codex-acp",
            &acp_log,
            "--advertise-close --model-id gpt-5.3-codex",
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "codex",
            vec![bin_dir.join("codex-acp").to_string_lossy().into_owned()],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        ));
        let outcome = probe.probe(req).await.unwrap();

        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
        );
        assert_eq!(outcome.default_model_id, "gpt-5.3-codex");
        assert!(outcome.supports_live_model_switch);

        let obs: ObservedProbe =
            serde_json::from_str(&std::fs::read_to_string(&acp_log).unwrap()).unwrap();
        assert_eq!(obs.init_calls, 1);
        assert_eq!(obs.new_session_calls, 1);
        assert_eq!(obs.close_session_calls, 1);
        assert_eq!(obs.prompt_calls, 0);
        assert_eq!(obs.fs_read, Some(false));
        assert_eq!(obs.fs_write, Some(false));
        assert_eq!(obs.terminal, Some(false));
        assert_eq!(obs.mcp_servers_len, Some(0));
        assert!(!obs.has_session_token);
        assert_eq!(
            obs.codex_home.as_deref(),
            Some(profile_dir.to_string_lossy().as_ref())
        );
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn claude_absent_returns_none_and_never_invokes_claude_cli() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("claude-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        // Install `claude` CLI only (no `claude-agent-acp`); it must NEVER be invoked.
        let marker = tmp.path().join("claude-invoked");
        write_executable(
            &bin_dir,
            "claude",
            &format!("#!/bin/sh\ntouch \"{}\"\nexit 1\n", marker.display()),
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let outcome = probe
            .probe(make_request(
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                &profile_dir,
                &data_dir,
                false,
            ))
            .await
            .expect("missing claude-agent-acp must return Ok(NONE), not Err");

        assert_eq!(outcome.source, CapabilitySource::CAPABILITY_SOURCE_NONE);
        assert_eq!(outcome.models, Vec::new());
        assert!(!outcome.auth_required);
        assert_eq!(outcome.error_message, "");
        assert!(!marker.exists(), "claude CLI must never be executed");
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn claude_acp_probe_and_auth_required_redaction() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("claude-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        let acp_log = tmp.path().join("claude-acp.json");
        write_acp_wrapper(
            &bin_dir,
            "claude-agent-acp",
            &acp_log,
            "--model-id claude-sonnet-4",
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let claude_ep = make_entrypoint(
            "claude_code",
            vec![
                bin_dir
                    .join("claude-agent-acp")
                    .to_string_lossy()
                    .into_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        );
        let mut req_ok = make_request(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &profile_dir,
            &data_dir,
            false,
        );
        req_ok.acp_entrypoint = Some(claude_ep.clone());
        let outcome = probe.probe(req_ok).await.unwrap();

        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
        );
        assert_eq!(outcome.default_model_id, "claude-sonnet-4");
        assert!(!outcome.auth_required);

        let obs: ObservedProbe =
            serde_json::from_str(&std::fs::read_to_string(&acp_log).unwrap()).unwrap();
        assert_eq!(obs.init_calls, 1);
        assert_eq!(obs.new_session_calls, 1);
        assert_eq!(obs.close_session_calls, 0);
        assert_eq!(obs.prompt_calls, 0);
        assert_eq!(obs.fs_read, Some(false));
        assert_eq!(obs.fs_write, Some(false));
        assert_eq!(obs.terminal, Some(false));
        assert_eq!(obs.mcp_servers_len, Some(0));
        assert_eq!(
            obs.claude_config_dir.as_deref(),
            Some(profile_dir.to_string_lossy().as_ref())
        );
        assert_probe_dir_clean(&data_dir);

        // Auth-required ACP response sets `auth_required = true` and redacts tokens/extra_env.
        let auth_log = tmp.path().join("claude-auth.json");
        write_acp_wrapper(
            &bin_dir,
            "claude-agent-acp",
            &auth_log,
            "--auth-error 'expired Bearer my.secret.jwt and profile-secret-token'",
        );
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(claude_ep);
        req.extra_env.insert(
            "ANTHROPIC_API_KEY".to_owned(),
            "profile-secret-token".to_owned(),
        );
        let auth_outcome = probe.probe(req).await.unwrap();
        assert!(auth_outcome.auth_required);
        assert_eq!(
            auth_outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_NONE
        );
        assert!(
            !auth_outcome.error_message.contains("my.secret.jwt"),
            "{}",
            auth_outcome.error_message
        );
        assert!(
            !auth_outcome.error_message.contains("profile-secret-token"),
            "{}",
            auth_outcome.error_message
        );
        assert!(
            auth_outcome.error_message.contains("[REDACTED]"),
            "{}",
            auth_outcome.error_message
        );
        assert!(
            auth_outcome.error_message.contains("OAuth Login"),
            "{}",
            auth_outcome.error_message
        );
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn antigravity_acp_probe_passes_isolation_args() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("agy-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        let acp_log = tmp.path().join("agy-acp.json");
        write_acp_wrapper(
            &bin_dir,
            "agy",
            &acp_log,
            "--advertise-close --model-id gemini-3-pro",
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "antigravity",
            vec![
                bin_dir.join("agy").to_string_lossy().into_owned(),
                "acp".to_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        ));
        let outcome = probe.probe(req).await.unwrap();

        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
        );
        assert_eq!(outcome.default_model_id, "gemini-3-pro");

        let obs: ObservedProbe =
            serde_json::from_str(&std::fs::read_to_string(&acp_log).unwrap()).unwrap();
        assert_eq!(
            obs.forwarded_args,
            vec![
                "acp".to_owned(),
                "--gemini-dir".to_owned(),
                profile_dir.join(".gemini").to_string_lossy().into_owned(),
                "--app-data-dir".to_owned(),
                profile_dir
                    .join("antigravity-cli")
                    .to_string_lossy()
                    .into_owned(),
            ]
        );
        assert_eq!(obs.prompt_calls, 0);
        assert_eq!(obs.close_session_calls, 1);
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn antigravity_cli_probe_uses_home_isolation_and_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("agy-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        let args_log = tmp.path().join("agy-args.txt");
        let acp_marker = tmp.path().join("agy-acp-spawned");
        let fixture_path = tmp.path().join("agy_models.json");
        std::fs::write(&fixture_path, AGY_MODELS_FIXTURE).unwrap();
        write_executable(
            &bin_dir,
            "agy",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--output-format\" ]; then\n  printf '%s\\n' \"$*\" > \"{}\"\n  printf 'HOME=%s\\n' \"$HOME\" >> \"{}\"\n  cat \"{}\"\n  exit 0\nfi\ntouch \"{}\"\nexit 1\n",
                args_log.display(),
                args_log.display(),
                fixture_path.display(),
                acp_marker.display()
            ),
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "antigravity",
            vec![
                bin_dir.join("agy").to_string_lossy().into_owned(),
                "acp".to_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        ));
        let outcome = probe.probe(req).await.unwrap();

        // The CLI catalog already carries per-model efforts, so ACP is never spawned.
        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        assert_eq!(outcome.models.len(), 2);
        assert_eq!(outcome.models[0].id, "gemini-4-neon");
        assert_eq!(outcome.models[0].short_name, "4 Neon");
        assert_eq!(outcome.models[0].supported_efforts.len(), 3);
        assert!(
            !acp_marker.exists(),
            "ACP must be skipped when CLI has efforts"
        );

        let recorded = std::fs::read_to_string(&args_log).unwrap();
        assert!(
            recorded.starts_with("--output-format json models\n"),
            "{recorded}"
        );
        assert!(
            recorded.contains(&format!("HOME={}", profile_dir.display())),
            "HOME must be pinned to the profile dir: {recorded}"
        );
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn antigravity_cli_models_with_efforts_skip_acp_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("agy-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        let acp_log = tmp.path().join("agy-acp.json");
        let fixture_path = tmp.path().join("agy_models_no_efforts.json");
        std::fs::write(
            &fixture_path,
            r#"{"models":[{"id":"gemini-4-neon","name":"Gemini 4 Neon"},{"id":"gemini-4-pro","name":"Gemini 4 Pro"}]}"#,
        )
        .unwrap();
        write_executable(
            &bin_dir,
            "agy",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--output-format\" ]; then cat \"{}\"; exit 0; fi\nexec \"{}\" --mock-acp-agent --log-file \"{}\" --advertise-close --model-id gemini-4-neon -- \"$@\"\n",
                fixture_path.display(),
                std::env::current_exe().unwrap().display(),
                acp_log.display()
            ),
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "antigravity",
            vec![
                bin_dir.join("agy").to_string_lossy().into_owned(),
                "acp".to_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        ));
        let outcome = probe.probe(req).await.unwrap();

        // Models come from the CLI, efforts/default/live-switch are enriched from ACP.
        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        assert_eq!(outcome.models.len(), 2);
        assert_eq!(outcome.default_model_id, "gemini-4-neon");
        assert!(outcome.supports_live_model_switch);
        assert_eq!(
            outcome.models[0]
                .supported_efforts
                .iter()
                .map(|effort| effort.id.as_str())
                .collect::<Vec<_>>(),
            ["low", "high"]
        );
        assert_eq!(outcome.models[0].default_effort, "high");
        assert_eq!(outcome.models[1].supported_efforts, Vec::new());

        let obs: ObservedProbe =
            serde_json::from_str(&std::fs::read_to_string(&acp_log).unwrap()).unwrap();
        assert_eq!(obs.prompt_calls, 0);
        assert_eq!(obs.close_session_calls, 1);
        assert_eq!(
            obs.forwarded_args,
            vec![
                "acp".to_owned(),
                "--gemini-dir".to_owned(),
                profile_dir.join(".gemini").to_string_lossy().into_owned(),
                "--app-data-dir".to_owned(),
                profile_dir
                    .join("antigravity-cli")
                    .to_string_lossy()
                    .into_owned(),
            ]
        );
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn antigravity_cli_malformed_falls_back_to_acp() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("agy-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        let acp_log = tmp.path().join("agy-acp.json");
        write_executable(
            &bin_dir,
            "agy",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--output-format\" ]; then echo 'not json'; exit 0; fi\nexec \"{}\" --mock-acp-agent --log-file \"{}\" --advertise-close --model-id gemini-4-pro -- \"$@\"\n",
                std::env::current_exe().unwrap().display(),
                acp_log.display()
            ),
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "antigravity",
            vec![
                bin_dir.join("agy").to_string_lossy().into_owned(),
                "acp".to_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        ));
        let outcome = probe.probe(req).await.unwrap();

        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
        );
        assert_eq!(outcome.default_model_id, "gemini-4-pro");
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn antigravity_cli_auth_required_and_malformed_fall_back() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("agy-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        let acp_marker = tmp.path().join("agy-acp-spawned");
        let auth_fixture = tmp.path().join("agy_unauth.json");
        std::fs::write(&auth_fixture, AGY_UNAUTHENTICATED_FIXTURE).unwrap();
        write_executable(
            &bin_dir,
            "agy",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--output-format\" ]; then cat \"{}\"; exit 0; fi\ntouch \"{}\"\nexit 1\n",
                auth_fixture.display(),
                acp_marker.display()
            ),
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "antigravity",
            vec![
                bin_dir.join("agy").to_string_lossy().into_owned(),
                "acp".to_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        ));
        let outcome = probe.probe(req).await.unwrap();

        assert!(outcome.auth_required);
        assert_eq!(outcome.models, Vec::new());
        assert!(
            outcome.error_message.contains("sign in"),
            "{}",
            outcome.error_message
        );
        assert!(
            !acp_marker.exists(),
            "auth-required CLI output must not trigger an ACP probe"
        );
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn opencode_cli_force_refresh_and_acp_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("opencode-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        let args_log = tmp.path().join("opencode-args.txt");
        let fixture_path = tmp.path().join("opencode_models.txt");
        std::fs::write(&fixture_path, OPENCODE_MODELS_FIXTURE).unwrap();

        write_executable(
            &bin_dir,
            "opencode",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"{}\"\nprintf 'XDG_DATA_HOME=%s\\n' \"$XDG_DATA_HOME\" >> \"{}\"\ncat \"{}\"\n",
                args_log.display(),
                args_log.display(),
                fixture_path.display()
            ),
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let non_forced = probe
            .probe(make_request(
                AgentProvider::AGENT_PROVIDER_OPENCODE,
                &profile_dir,
                &data_dir,
                false,
            ))
            .await
            .unwrap();
        assert_eq!(
            non_forced.source,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        assert_eq!(non_forced.models.len(), 4);
        let log1 = std::fs::read_to_string(&args_log).unwrap();
        assert!(log1.starts_with("models\n"), "{log1}");
        assert!(
            log1.contains(&format!(
                "XDG_DATA_HOME={}",
                profile_dir.join("data").display()
            )),
            "{log1}"
        );

        let forced = probe
            .probe(make_request(
                AgentProvider::AGENT_PROVIDER_OPENCODE,
                &profile_dir,
                &data_dir,
                true,
            ))
            .await
            .unwrap();
        assert_eq!(forced.source, CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE);
        let log2 = std::fs::read_to_string(&args_log).unwrap();
        assert!(log2.starts_with("models --refresh\n"), "{log2}");

        // Now make `opencode models` fail and `opencode acp` serve the mock ACP agent.
        let acp_log = tmp.path().join("opencode-acp.json");
        let exe = std::env::current_exe().unwrap();
        write_executable(
            &bin_dir,
            "opencode",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"models\" ]; then echo 'models failed' >&2; exit 1; fi\nexec \"{}\" --mock-acp-agent --log-file \"{}\" --model-id opencode/acp-model -- \"$@\"\n",
                exe.display(),
                acp_log.display()
            ),
        );

        let mut fallback_req = make_request(
            AgentProvider::AGENT_PROVIDER_OPENCODE,
            &profile_dir,
            &data_dir,
            false,
        );
        fallback_req.acp_entrypoint = Some(make_entrypoint(
            "opencode",
            vec![
                bin_dir.join("opencode").to_string_lossy().into_owned(),
                "acp".to_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
        ));
        let fallback = probe.probe(fallback_req).await.unwrap();
        assert_eq!(
            fallback.source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
        );
        assert_eq!(fallback.default_model_id, "opencode/acp-model");
        let obs: ObservedProbe =
            serde_json::from_str(&std::fs::read_to_string(&acp_log).unwrap()).unwrap();
        assert_eq!(obs.forwarded_args, vec!["acp".to_owned()]);
        assert_eq!(
            obs.xdg_data_home.as_deref(),
            Some(profile_dir.join("data").to_string_lossy().as_ref())
        );
        assert_eq!(obs.prompt_calls, 0);
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn timeout_cleans_up_scratch_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("codex-home");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        write_executable(&bin_dir, "codex", "#!/bin/sh\nsleep 30\n");

        let probe = HostCapabilityProbe::new()
            .with_path(path_with_system(&bin_dir))
            .with_timeout(Duration::from_millis(200));

        let err = probe
            .probe(make_request(
                AgentProvider::AGENT_PROVIDER_CODEX,
                &profile_dir,
                &data_dir,
                true,
            ))
            .await
            .unwrap_err();
        assert!(matches!(err, CapabilityProbeError::Timeout(_)), "{err}");
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn probe_launches_resolved_entrypoint_outside_path_and_skips_when_none() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let custom_dir = tmp.path().join("outside-path");
        let profile_dir = tmp.path().join("claude-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&custom_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        // Put a decoy `claude-agent-acp` on PATH that would touch `decoy_marker` if spawned.
        let decoy_marker = tmp.path().join("decoy-spawned");
        write_executable(
            &bin_dir,
            "claude-agent-acp",
            &format!("#!/bin/sh\ntouch \"{}\"\nexit 1\n", decoy_marker.display()),
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));

        // 1. acp_entrypoint = None skips ACP even when `claude-agent-acp` is on PATH.
        let skipped = probe
            .probe(make_request(
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                &profile_dir,
                &data_dir,
                false,
            ))
            .await
            .unwrap();
        assert_eq!(skipped.source, CapabilitySource::CAPABILITY_SOURCE_NONE);
        assert!(!decoy_marker.exists(), "must not fall back to PATH lookup");

        // 2. Resolved entrypoint outside PATH is launched directly.
        let acp_log = tmp.path().join("override-acp.json");
        write_acp_wrapper(
            &custom_dir,
            "my-claude-adapter",
            &acp_log,
            "--model-id claude-override-4",
        );
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &profile_dir,
            &data_dir,
            false,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "claude_code",
            vec![
                custom_dir
                    .join("my-claude-adapter")
                    .to_string_lossy()
                    .into_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
        ));
        let outcome = probe.probe(req).await.unwrap();
        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
        );
        assert_eq!(outcome.default_model_id, "claude-override-4");
        assert!(!decoy_marker.exists());
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn probe_skips_tier4_runner_entrypoint_without_spawning() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let profile_dir = tmp.path().join("claude-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        let runner_marker = tmp.path().join("runner-spawned");
        write_executable(
            &bin_dir,
            "npx",
            &format!("#!/bin/sh\ntouch \"{}\"\nexit 1\n", runner_marker.display()),
        );

        let probe = HostCapabilityProbe::new().with_path(path_with_system(&bin_dir));
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &profile_dir,
            &data_dir,
            true,
        );
        req.acp_entrypoint = Some(make_entrypoint(
            "claude_code",
            vec![
                bin_dir.join("npx").to_string_lossy().into_owned(),
                "--yes".to_owned(),
                "--prefer-offline".to_owned(),
                "@agentclientprotocol/claude-agent-acp@0.114.0".to_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_RUNNER,
        ));

        let outcome = probe.probe(req).await.unwrap();
        assert_eq!(outcome.source, CapabilitySource::CAPABILITY_SOURCE_NONE);
        assert!(
            !runner_marker.exists(),
            "Tier 4 runner entrypoint must never be probed"
        );
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn missing_cli_is_not_fatal_when_acp_entrypoint_is_present() {
        let tmp = tempfile::tempdir().unwrap();
        let empty_bin = tmp.path().join("empty-bin");
        let adapter_dir = tmp.path().join("adapters");
        let profile_dir = tmp.path().join("profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&empty_bin).unwrap();
        std::fs::create_dir_all(&adapter_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        // PATH contains no `codex` or `opencode` CLI binaries.
        let probe = HostCapabilityProbe::new().with_path(path_with_system(&empty_bin));

        let codex_log = tmp.path().join("codex-only-acp.json");
        write_acp_wrapper(
            &adapter_dir,
            "codex-adapter",
            &codex_log,
            "--model-id codex-from-adapter",
        );
        let mut codex_req = make_request(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &profile_dir,
            &data_dir,
            false,
        );
        codex_req.acp_entrypoint = Some(make_entrypoint(
            "codex",
            vec![
                adapter_dir
                    .join("codex-adapter")
                    .to_string_lossy()
                    .into_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE,
        ));
        let codex_out = probe.probe(codex_req).await.unwrap();
        assert_eq!(
            codex_out.source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
        );
        assert_eq!(codex_out.default_model_id, "codex-from-adapter");

        let opencode_log = tmp.path().join("opencode-only-acp.json");
        write_acp_wrapper(
            &adapter_dir,
            "opencode-adapter",
            &opencode_log,
            "--model-id opencode-from-adapter",
        );
        let mut opencode_req = make_request(
            AgentProvider::AGENT_PROVIDER_OPENCODE,
            &profile_dir,
            &data_dir,
            false,
        );
        opencode_req.acp_entrypoint = Some(make_entrypoint(
            "opencode",
            vec![
                adapter_dir
                    .join("opencode-adapter")
                    .to_string_lossy()
                    .into_owned(),
            ],
            ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
        ));
        let opencode_out = probe.probe(opencode_req).await.unwrap();
        assert_eq!(
            opencode_out.source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
        );
        assert_eq!(opencode_out.default_model_id, "opencode-from-adapter");
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn custom_probe_isolates_xdg_config_dir_and_env_layers() {
        let tmp = tempfile::tempdir().unwrap();
        let adapter_dir = tmp.path().join("adapters");
        let nvm_bin = tmp.path().join("nvm-bin");
        let profile_dir = tmp.path().join("custom-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&adapter_dir).unwrap();
        std::fs::create_dir_all(&nvm_bin).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        let acp_log = tmp.path().join("custom-acp.json");
        write_acp_wrapper(
            &adapter_dir,
            "my-agent",
            &acp_log,
            "--model-id custom-model-1",
        );

        let mut ep = make_entrypoint(
            "custom:my-agent",
            vec![adapter_dir.join("my-agent").to_string_lossy().into_owned()],
            ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
        );
        ep.env
            .insert("RUNNER_ONLY".to_owned(), "from-runner-layer".to_owned());
        ep.env
            .insert("SHARED_VAR".to_owned(), "from-runner".to_owned());
        ep.override_env
            .insert("SHARED_VAR".to_owned(), "from-override".to_owned());
        ep.config_dir_env = Some("MY_AGENT_HOME".to_owned());
        ep.node_bin_dir = Some(nvm_bin.clone());

        let probe = HostCapabilityProbe::new().with_path("/usr/bin:/bin");
        let mut req = make_request(
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            &profile_dir,
            &data_dir,
            false,
        );
        "custom:my-agent".clone_into(&mut req.provider_id);
        req.acp_entrypoint = Some(ep);
        req.extra_env
            .insert("SHARED_VAR".to_owned(), "from-extra-layer".to_owned());

        let out = probe.probe(req).await.unwrap();
        assert_eq!(out.source, CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE);
        assert_eq!(out.default_model_id, "custom-model-1");

        let obs: ObservedProbe =
            serde_json::from_str(&std::fs::read_to_string(&acp_log).unwrap()).unwrap();
        let expected_root = profile_dir.join("agents/custom-my-agent");
        assert_eq!(
            obs.xdg_config_home.as_deref(),
            Some(expected_root.to_string_lossy().as_ref())
        );
        assert_eq!(
            obs.xdg_data_home.as_deref(),
            Some(expected_root.join("data").to_string_lossy().as_ref())
        );
        assert_eq!(
            obs.my_agent_home.as_deref(),
            Some(expected_root.join("home").to_string_lossy().as_ref())
        );
        assert!(
            obs.path_env
                .as_deref()
                .is_some_and(|p| p.starts_with(&nvm_bin.to_string_lossy().into_owned())),
            "node_bin_dir must be prepended to PATH: {:?}",
            obs.path_env
        );
        assert_eq!(obs.runner_only.as_deref(), Some("from-runner-layer"));
        assert_eq!(obs.shared_var.as_deref(), Some("from-extra-layer"));
        assert_probe_dir_clean(&data_dir);
    }

    #[cfg(unix)]
    pub async fn registry_probe_redacts_entrypoint_and_override_env() {
        let tmp = tempfile::tempdir().unwrap();
        let adapter_dir = tmp.path().join("adapters");
        let profile_dir = tmp.path().join("custom-profile");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&adapter_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();

        let auth_log = tmp.path().join("registry-auth.json");
        write_acp_wrapper(
            &adapter_dir,
            "goose-acp",
            &auth_log,
            "--auth-error 'bad runner=entry-env-secret-999 override=override-env-secret-888'",
        );
        let mut reg_ep = make_entrypoint(
            "registry:goose",
            vec![adapter_dir.join("goose-acp").to_string_lossy().into_owned()],
            ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE,
        );
        reg_ep.env.insert(
            "ADAPTER_TOKEN".to_owned(),
            "entry-env-secret-999".to_owned(),
        );
        reg_ep.override_env.insert(
            "CUSTOM_API_KEY".to_owned(),
            "override-env-secret-888".to_owned(),
        );
        let probe = HostCapabilityProbe::new().with_path("/usr/bin:/bin");
        let mut reg_req = make_request(
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            &profile_dir,
            &data_dir,
            false,
        );
        "registry:goose".clone_into(&mut reg_req.provider_id);
        reg_req.acp_entrypoint = Some(reg_ep);
        let auth_out = probe.probe(reg_req).await.unwrap();
        assert!(auth_out.auth_required);
        assert!(
            !auth_out.error_message.contains("entry-env-secret-999"),
            "{}",
            auth_out.error_message
        );
        assert!(
            !auth_out.error_message.contains("override-env-secret-888"),
            "{}",
            auth_out.error_message
        );
        assert!(auth_out.error_message.contains("[REDACTED]"));
        assert_probe_dir_clean(&data_dir);
    }
}
