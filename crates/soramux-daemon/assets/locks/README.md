# Bundled npm Lockfiles for Built-in Pinned ACP Adapters

Per ADR 0010 §3.1 and §4.2, built-in npm ACP adapters (`@agentclientprotocol/claude-agent-acp`
and `@agentclientprotocol/codex-acp`) use exact compiled-in version pins
(`soramux_core::agent::PINNED_CLAUDE_ADAPTER_VERSION` and `PINNED_CODEX_ADAPTER_VERSION`).

When bundled lockfiles are checked into this directory:

- `claude_code-<version>/package.json` + `package-lock.json`
- `codex-<version>/package.json` + `package-lock.json`

`AdapterInstaller` (`crates/soramux-daemon/src/adapter_installer.rs`) uses `npm ci` with the
bundled lockfile **only** when the requested version equals the compiled-in pin. When an operator
overrides `adapter_version` / `InstallAgentAdapterRequest.version`, or before real lockfiles are
generated in an online release environment, the installer falls back to
`npm install --prefix <dir> --save-exact <pkg>@<version>` (keeping the generated
`package-lock.json` in `<data_dir>/tools/<agent_id>/<version>/npm/`).

## Generating / Updating Lockfiles (Online Maintainer Workflow)

```sh
# Example for claude_code @ 0.114.0
mkdir -p crates/soramux-daemon/assets/locks/claude_code-0.114.0
cd crates/soramux-daemon/assets/locks/claude_code-0.114.0
printf '{"private":true,"dependencies":{"@agentclientprotocol/claude-agent-acp":"0.114.0"}}\n' > package.json
npm install --package-lock-only --ignore-scripts
```

Then wire the generated files into `bundled_lockfile()` in
`crates/soramux-daemon/src/adapter_installer.rs` using `include_str!`.
