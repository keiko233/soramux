//! `cargo xtask <command>` — repository tooling.
//!
//! `cargo xtask check` runs every CI gate locally (fmt, clippy incl. `embed-web`, tests incl. the
//! `soramuxd` boot smoke test, ledger; `--frontend` adds pnpm).
//!
//! `cargo xtask ledger` enforces docs/standards/architecture-ledger.md:
//! 1. internal crate layering,
//! 2. `anyhow` only in binaries,
//! 3. `soramux-core` stays free of I/O / async / network crates (transitively),
//! 4. prohibited Rust crates and npm packages (docs/SPEC.md §4.2).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead as _, BufReader, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context as _;
use cargo_metadata::{DependencyKind, Metadata, MetadataCommand};
use clap::{Args, Parser, Subcommand};

/// Internal crates each workspace crate may depend on (any dependency kind).
const LAYERING: &[(&str, &[&str])] = &[
    ("soramux-proto", &[]),
    ("soramux-core", &["soramux-proto"]),
    ("soramux-storage", &["soramux-core", "soramux-proto"]),
    ("soramux-transport", &["soramux-core", "soramux-proto"]),
    ("soramux-runtime", &["soramux-core", "soramux-proto"]),
    (
        "soramux-sdk",
        &["soramux-core", "soramux-proto", "soramux-transport"],
    ),
    (
        "soramux-daemon",
        &[
            "soramux-core",
            "soramux-proto",
            "soramux-storage",
            "soramux-transport",
            "soramux-runtime",
        ],
    ),
    (
        "soramux-cli",
        &["soramux-core", "soramux-proto", "soramux-sdk"],
    ),
    ("xtask", &[]),
];

/// Crates allowed to depend on `anyhow` directly (binaries and tooling only).
const ANYHOW_ALLOWED: &[&str] = &["soramux-daemon", "soramux-cli", "xtask"];

/// Crates that must never appear in `soramux-core`'s normal dependency closure.
const CORE_FORBIDDEN: &[&str] = &[
    "tokio",
    "async-std",
    "smol",
    "mio",
    "socket2",
    "hyper",
    "hyper-util",
    "axum",
    "tower",
    "connectrpc",
    "reqwest",
    "sqlx",
    "redb",
    "bollard",
    "ractor",
    "agent-client-protocol",
    "pty-process",
    "conpty",
    "portable-pty",
    "windows",
];

/// Workspace-wide prohibited crates: (name, version prefix or "" for any, reason).
const PROHIBITED_CRATES: &[(&str, &str, &str)] = &[
    ("chrono", "", "use jiff"),
    (
        "gxhash",
        "",
        "requires +aes rustflags; drops non-AES ARM devices",
    ),
    ("portable-pty", "0.9", "headless Windows ConPTY DSR hang"),
    ("rspc", "", "unmaintained"),
];

/// Prohibited npm packages (exact names, or prefixes ending in `/`).
const PROHIBITED_NPM: &[&str] = &[
    "openapi-typescript",
    "openapi-fetch",
    "openapi-react-query",
    "rspc",
    "@rspc/",
];

#[derive(Debug, Parser)]
#[command(name = "xtask", about = "Repository tooling for soramux")]
struct Cli {
    #[command(subcommand)]
    command: CommandKind,
}

#[derive(Debug, Subcommand)]
enum CommandKind {
    /// Enforce architecture layering, core purity, and prohibited dependencies.
    Ledger,
    /// Run `soramuxd` (auto-rebuild/restart) and `@soramux/web-ui` with prefixed logs.
    Dev(DevArgs),
    /// Run CI gates locally and stop at the first failure.
    Check(CheckArgs),
}

#[derive(Debug, Args)]
struct DevArgs {
    /// Run only `soramuxd` with auto-rebuild/restart.
    #[arg(long, conflicts_with = "web_only")]
    daemon_only: bool,

    /// Run only `@soramux/web-ui` (`vite`).
    #[arg(long, conflicts_with = "daemon_only")]
    web_only: bool,

    /// Loopback port for `soramuxd --web`.
    #[arg(long, env = "SORAMUX_DEV_BACKEND_PORT", default_value_t = 17443)]
    backend_port: u16,

    /// Extra arguments forwarded to `vite` (e.g. `--host`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    vite_args: Vec<String>,
}

#[derive(Debug, Args)]
struct CheckArgs {
    /// Skip `cargo test --workspace`.
    #[arg(long)]
    no_test: bool,

    /// Also run frontend pnpm gates.
    #[arg(long)]
    frontend: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        CommandKind::Ledger => run_ledger(),
        CommandKind::Dev(args) => run_dev(&args),
        CommandKind::Check(args) => run_check(&args),
    }
}

fn run_ledger() -> ExitCode {
    match ledger() {
        Ok(v) if v.is_empty() => {
            println!("architecture ledger: OK");
            ExitCode::SUCCESS
        }
        Ok(v) => {
            eprintln!("architecture ledger: {} violation(s)", v.len());
            for line in v {
                eprintln!("  - {line}");
            }
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("xtask ledger failed: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// One verification gate: a label plus the program and arguments that implement it.
struct Gate {
    label: &'static str,
    program: &'static str,
    args: &'static [&'static str],
}

/// The Rust gates, in the same order and with the same arguments as `.github/workflows/ci.yml`.
/// Keep both in sync: a green `cargo xtask check` must mean the CI Rust job is green.
const RUST_GATES: &[Gate] = &[
    Gate {
        label: "rustfmt",
        program: "cargo",
        args: &["fmt", "--all", "--check"],
    },
    Gate {
        label: "clippy (workspace, all targets)",
        program: "cargo",
        args: &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
    },
    // `embed-web` is off by default, so the plain clippy run above never compiles its code.
    Gate {
        label: "clippy (soramux-daemon, embed-web)",
        program: "cargo",
        args: &[
            "clippy",
            "-p",
            "soramux-daemon",
            "--features",
            "embed-web",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
    },
    Gate {
        label: "soramux-core builds on its own",
        program: "cargo",
        args: &["check", "-p", "soramux-core", "--locked"],
    },
];

/// Runs `cargo test --workspace`, which includes the `soramuxd` binary boot smoke test.
const TEST_GATE: Gate = Gate {
    label: "tests (workspace, includes the soramuxd boot smoke test)",
    program: "cargo",
    args: &["test", "--workspace", "--locked"],
};

const FRONTEND_GATES: &[Gate] = &[
    Gate {
        label: "pnpm build",
        program: "pnpm",
        args: &["build"],
    },
    Gate {
        label: "pnpm typecheck",
        program: "pnpm",
        args: &["typecheck"],
    },
    Gate {
        label: "pnpm lint",
        program: "pnpm",
        args: &["lint"],
    },
    Gate {
        label: "pnpm knip",
        program: "pnpm",
        args: &["knip"],
    },
    Gate {
        label: "pnpm test",
        program: "pnpm",
        args: &["test"],
    },
    Gate {
        label: "pnpm format:check",
        program: "pnpm",
        args: &["format:check"],
    },
];

/// `cargo xtask check [--no-test] [--frontend]`: runs every CI gate locally and stops at the
/// first failure. `--no-test` skips `cargo test`; `--frontend` also runs the pnpm gates.
fn run_check(args: &CheckArgs) -> ExitCode {
    let mut gates: Vec<&Gate> = RUST_GATES.iter().collect();
    if !args.no_test {
        gates.push(&TEST_GATE);
    }
    if args.frontend {
        gates.extend(FRONTEND_GATES);
    }
    for gate in gates {
        eprintln!(
            "==> {}: {} {}",
            gate.label,
            gate.program,
            gate.args.join(" ")
        );
        match Command::new(gate.program).args(gate.args).status() {
            Ok(status) if status.success() => {}
            Ok(status) => {
                eprintln!("xtask check: `{}` failed ({status})", gate.label);
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("xtask check: cannot run `{}`: {e}", gate.program);
                return ExitCode::FAILURE;
            }
        }
    }
    eprintln!("==> architecture ledger");
    let ledger = run_ledger();
    if ledger == ExitCode::SUCCESS {
        eprintln!("xtask check: all gates passed");
    }
    ledger
}

#[derive(Clone)]
struct LogPrinter {
    lock: Arc<Mutex<()>>,
    color: bool,
}

impl LogPrinter {
    fn new() -> Self {
        let color = std::env::var_os("NO_COLOR").is_none()
            && (std::io::stdout().is_terminal() || std::env::var_os("FORCE_COLOR").is_some());
        Self {
            lock: Arc::new(Mutex::new(())),
            color,
        }
    }

    fn log(&self, label: &str, ansi_color: &str, is_stderr: bool, line: &str) {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if is_stderr {
            let mut out = std::io::stderr().lock();
            if self.color {
                let _ = writeln!(out, "{ansi_color}{label:<6} |\x1b[0m {line}");
            } else {
                let _ = writeln!(out, "{label:<6} | {line}");
            }
            let _ = out.flush();
        } else {
            let mut out = std::io::stdout().lock();
            if self.color {
                let _ = writeln!(out, "{ansi_color}{label:<6} |\x1b[0m {line}");
            } else {
                let _ = writeln!(out, "{label:<6} | {line}");
            }
            let _ = out.flush();
        }
    }

    fn info(&self, msg: &str) {
        self.log("xtask", "\x1b[33m", true, msg);
    }
}

struct ManagedChild {
    child: Child,
    exited: bool,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
}

impl ManagedChild {
    fn spawn(
        cmd: &mut Command,
        label: &'static str,
        ansi_color: &'static str,
        printer: &LogPrinter,
    ) -> anyhow::Result<Self> {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        if printer.color {
            cmd.env("CARGO_TERM_COLOR", "always")
                .env("FORCE_COLOR", "1");
        }
        let mut child = cmd.spawn().with_context(|| format!("spawning {label}"))?;
        let stdout_thread = child.stdout.take().map(|stream| {
            let p = printer.clone();
            std::thread::spawn(move || forward_lines(stream, label, ansi_color, false, &p))
        });
        let stderr_thread = child.stderr.take().map(|stream| {
            let p = printer.clone();
            std::thread::spawn(move || forward_lines(stream, label, ansi_color, true, &p))
        });
        Ok(Self {
            child,
            exited: false,
            stdout_thread,
            stderr_thread,
        })
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.exited = true;
        }
        Ok(status)
    }

    fn wait_and_join(mut self) -> std::io::Result<std::process::ExitStatus> {
        let status = self.child.wait();
        self.exited = true;
        self.join_readers();
        status
    }

    fn kill_and_wait(mut self) {
        if !self.exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.exited = true;
        }
        self.join_readers();
    }

    fn join_readers(&mut self) {
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if !self.exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.exited = true;
        }
        self.join_readers();
    }
}

fn forward_lines<R: std::io::Read>(
    stream: R,
    label: &str,
    ansi_color: &str,
    is_stderr: bool,
    printer: &LogPrinter,
) {
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                while matches!(buf.last(), Some(b'\n' | b'\r')) {
                    buf.pop();
                }
                let line = String::from_utf8_lossy(&buf);
                printer.log(label, ansi_color, is_stderr, &line);
            }
        }
    }
}

fn run_dev(args: &DevArgs) -> ExitCode {
    match dev_runner(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("xtask dev failed: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Runs `soramuxd --web --web-port <port> --web-no-auth` (rebuilding and restarting on Rust
/// changes) alongside `@soramux/web-ui` (`vite`), streaming prefixed interleaved logs.
fn dev_runner(args: &DevArgs) -> anyhow::Result<ExitCode> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let pnpm = std::env::var("PNPM").unwrap_or_else(|_| {
        if cfg!(windows) {
            "pnpm.cmd".to_owned()
        } else {
            "pnpm".to_owned()
        }
    });
    let port = args.backend_port.to_string();
    let meta = MetadataCommand::new()
        .no_deps()
        .exec()
        .context("cargo metadata")?;
    let root = meta.workspace_root.into_std_path_buf();
    let bin = meta
        .target_directory
        .into_std_path_buf()
        .join("debug")
        .join(if cfg!(windows) {
            "soramuxd.exe"
        } else {
            "soramuxd"
        });

    let printer = LogPrinter::new();
    let stop = Arc::new(AtomicBool::new(false));

    let daemon_handle = if args.web_only {
        None
    } else {
        let root_d = root.clone();
        let port_d = port.clone();
        let printer_d = printer.clone();
        let stop_d = Arc::clone(&stop);
        Some(std::thread::spawn(move || {
            daemon_loop(&root_d, &cargo, &bin, &port_d, &printer_d, &stop_d)
        }))
    };

    let exit_code = if args.daemon_only {
        ExitCode::SUCCESS
    } else {
        let mut cmd = Command::new(&pnpm);
        cmd.args(["--filter", "@soramux/web-ui", "dev"])
            .args(&args.vite_args)
            .current_dir(&root);
        if std::env::var_os("SORAMUX_DEV_API_TARGET").is_none() {
            cmd.env("SORAMUX_DEV_API_TARGET", format!("http://127.0.0.1:{port}"));
        }
        printer.info(&format!(
            "starting web-ui (proxy -> http://127.0.0.1:{port})"
        ));
        let web = ManagedChild::spawn(&mut cmd, "web", "\x1b[35m", &printer)?;
        let status = web.wait_and_join().context("waiting for web-ui")?;
        stop.store(true, Ordering::Release);
        if status.success() {
            ExitCode::SUCCESS
        } else {
            printer.info(&format!("web-ui exited ({status})"));
            ExitCode::FAILURE
        }
    };

    if let Some(handle) = daemon_handle {
        match handle.join() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                printer.info(&format!("daemon runner failed: {e:#}"));
                return Ok(ExitCode::FAILURE);
            }
            Err(_) => {
                printer.info("daemon runner thread panicked");
                return Ok(ExitCode::FAILURE);
            }
        }
    }

    Ok(exit_code)
}

fn daemon_loop(
    root: &Path,
    cargo: &str,
    bin: &Path,
    port: &str,
    printer: &LogPrinter,
    stop: &AtomicBool,
) -> anyhow::Result<()> {
    let mut child: Option<ManagedChild> = None;
    let mut exit_reported = false;
    let mut last_stamp = latest_source_mtime(root);

    let rebuild_and_restart = |child: &mut Option<ManagedChild>,
                               exit_reported: &mut bool|
     -> anyhow::Result<()> {
        printer.info("building soramuxd...");
        let mut build_cmd = Command::new(cargo);
        build_cmd
            .args(["build", "-p", "soramux-daemon"])
            .current_dir(root);
        let mut build_child = ManagedChild::spawn(&mut build_cmd, "daemon", "\x1b[36m", printer)?;
        let status = loop {
            if stop.load(Ordering::Acquire) {
                build_child.kill_and_wait();
                return Ok(());
            }
            if let Some(status) = build_child.try_wait().context("polling cargo build")? {
                build_child.join_readers();
                break status;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        if !status.success() {
            printer.info("build failed, waiting for changes...");
            return Ok(());
        }
        if let Some(running) = child.take() {
            running.kill_and_wait();
        }
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        printer.info(&format!("starting soramuxd on 127.0.0.1:{port}"));
        let mut daemon_cmd = Command::new(bin);
        daemon_cmd
            .args(["--web", "--web-port", port, "--web-no-auth"])
            .current_dir(root);
        let spawned = ManagedChild::spawn(&mut daemon_cmd, "daemon", "\x1b[36m", printer)
            .with_context(|| format!("spawning {}", bin.display()))?;
        *child = Some(spawned);
        *exit_reported = false;
        Ok(())
    };

    rebuild_and_restart(&mut child, &mut exit_reported)?;
    while !stop.load(Ordering::Acquire) {
        for _ in 0..10 {
            if stop.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        if !exit_reported
            && let Some(running) = child.as_mut()
            && let Ok(Some(status)) = running.try_wait()
        {
            printer.info(&format!(
                "soramuxd exited ({status}), waiting for changes..."
            ));
            exit_reported = true;
        }
        let stamp = latest_source_mtime(root);
        if stamp > last_stamp {
            last_stamp = stamp;
            printer.info("change detected, rebuilding soramuxd...");
            rebuild_and_restart(&mut child, &mut exit_reported)?;
        }
    }
    if let Some(running) = child.take() {
        running.kill_and_wait();
    }
    Ok(())
}

#[expect(
    clippy::disallowed_types,
    reason = "std::fs::Metadata::modified returns SystemTime for mtime comparison only"
)]
fn latest_source_mtime(root: &Path) -> std::time::SystemTime {
    let mut latest = std::time::SystemTime::UNIX_EPOCH;
    let mut stack: Vec<PathBuf> = vec![root.join("Cargo.toml"), root.join("crates")];
    while let Some(path) = stack.pop() {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.flatten() {
                stack.push(entry.path());
            }
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("rs" | "toml" | "sql")
        ) && let Ok(modified) = meta.modified()
            && modified > latest
        {
            latest = modified;
        }
    }
    latest
}

fn ledger() -> anyhow::Result<Vec<String>> {
    let meta = MetadataCommand::new().exec().context("cargo metadata")?;
    let mut violations = Vec::new();
    check_layering(&meta, &mut violations);
    check_core_purity(&mut violations)?;
    check_prohibited_crates(&meta, &mut violations)?;
    check_npm(meta.workspace_root.as_std_path(), &mut violations)?;
    Ok(violations)
}

fn check_layering(meta: &Metadata, out: &mut Vec<String>) {
    let rules: BTreeMap<_, _> = LAYERING.iter().copied().collect();
    for pkg in meta.workspace_packages() {
        let name = pkg.name.as_str();
        let Some(allowed) = rules.get(name) else {
            out.push(format!(
                "{name}: not listed in the ledger (add it to xtask LAYERING and the docs)"
            ));
            continue;
        };
        for dep in &pkg.dependencies {
            if dep.path.is_some()
                && dep.name.starts_with("soramux-")
                && !allowed.contains(&dep.name.as_str())
            {
                out.push(format!(
                    "{name} -> {}: forbidden internal dependency",
                    dep.name
                ));
            }
            if dep.name == "anyhow"
                && dep.kind != DependencyKind::Development
                && !ANYHOW_ALLOWED.contains(&name)
            {
                out.push(format!(
                    "{name}: library crates must use thiserror, not anyhow"
                ));
            }
        }
    }
}

/// Uses `cargo tree -p soramux-core` rather than the metadata resolve graph: the latter
/// unifies features across the whole workspace (e.g. `soramux-proto/connect` enabled by the
/// SDK), whereas `cargo tree -p` resolves exactly what building `soramux-core` alone pulls in.
fn check_core_purity(out: &mut Vec<String>) -> anyhow::Result<()> {
    let names: BTreeSet<String> = cargo_tree(&["-p", "soramux-core", "-e", "normal"])?
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    for name in names
        .iter()
        .filter(|n| CORE_FORBIDDEN.contains(&n.as_str()))
    {
        out.push(format!(
            "soramux-core transitively depends on I/O crate `{name}`"
        ));
    }
    Ok(())
}

/// Runs `cargo tree <args> --prefix none --format {p}` and returns `(name, version)` pairs.
///
/// Unlike `cargo metadata`, `cargo tree` follows feature activation precisely, so optional
/// dependencies that only appear in `Cargo.lock` via weak `dep?/feature` edges (and are never
/// compiled) are not reported.
fn cargo_tree(args: &[&str]) -> anyhow::Result<BTreeSet<(String, String)>> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(cargo)
        .arg("tree")
        .args(args)
        .args(["--prefix", "none", "--format", "{p}"])
        .output()
        .context("running cargo tree")?;
    anyhow::ensure!(
        output.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let name = parts.next()?;
            let version = parts.next()?.trim_start_matches('v');
            Some((name.to_owned(), version.to_owned()))
        })
        .collect())
}

fn check_prohibited_crates(meta: &Metadata, out: &mut Vec<String>) -> anyhow::Result<()> {
    // Every crate that can actually be compiled: all workspace members, all features, every
    // target platform, including build and dev dependencies.
    let activated = cargo_tree(&[
        "--workspace",
        "--all-features",
        "--target",
        "all",
        "-e",
        "normal,build,dev",
    ])?;
    for (pkg, pkg_version) in &activated {
        for (name, version, reason) in PROHIBITED_CRATES {
            if pkg == name && pkg_version.starts_with(version) {
                out.push(format!("prohibited crate {pkg} {pkg_version}: {reason}"));
            }
        }
    }
    if let Some(resolve) = &meta.resolve {
        for node in &resolve.nodes {
            let name = meta[&node.id].name.as_str();
            if matches!(name, "mimalloc" | "libmimalloc-sys")
                && node.features.iter().any(|f| f.as_str() == "v3")
            {
                out.push(format!(
                    "{name} with feature `v3` is prohibited (>4 GiB upstream memory bug)"
                ));
            }
        }
    }
    Ok(())
}

fn check_npm(root: &Path, out: &mut Vec<String>) -> anyhow::Result<()> {
    let mut manifests = vec![root.join("package.json")];
    if let Ok(entries) = std::fs::read_dir(root.join("packages")) {
        manifests.extend(
            entries
                .filter_map(Result::ok)
                .map(|e| e.path().join("package.json")),
        );
    }
    for path in manifests.into_iter().filter(|p| p.is_file()) {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let json: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        for section in [
            "dependencies",
            "devDependencies",
            "peerDependencies",
            "optionalDependencies",
        ] {
            let Some(deps) = json.get(section).and_then(|v| v.as_object()) else {
                continue;
            };
            for dep in deps.keys() {
                let banned = PROHIBITED_NPM.iter().any(|p| {
                    if p.ends_with('/') {
                        dep.starts_with(p)
                    } else {
                        dep == p
                    }
                });
                if banned {
                    out.push(format!(
                        "{}: prohibited npm package `{dep}`",
                        path.display()
                    ));
                }
            }
        }
    }
    Ok(())
}
