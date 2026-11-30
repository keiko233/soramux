//! `cargo xtask <command>` — repository tooling.
//!
//! `cargo xtask ledger` enforces docs/standards/architecture-ledger.md:
//! 1. internal crate layering,
//! 2. `anyhow` only in binaries,
//! 3. `soramux-core` stays free of I/O / async / network crates (transitively),
//! 4. prohibited Rust crates and npm packages (docs/SPEC.md §4.2).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;

use anyhow::Context as _;
use cargo_metadata::{DependencyKind, Metadata, MetadataCommand};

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

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() != Some("ledger") {
        eprintln!("usage: cargo xtask ledger");
        return ExitCode::FAILURE;
    }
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
    let output = std::process::Command::new(cargo)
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
