//! Offline command isolation for the Codex subscription calibration.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use tempfile::TempDir;

use super::codex_control;
use super::sandbox::{Confinement, Sandbox};
use super::{isolated, program_sha256, Arm, PilotResult};
use crate::isolation::IsolatedEnv;

const MODEL: &str = "gpt-6-luna";
const AUTH_NAME: &str = "auth.json";
const CODEX_SHA: &str = "edfc602904a8b44824d8741ee1c38574ba880734157e17181de72aa56deac316";
const SERVER_SHA: &str = "332de0b0c3114fd54bdcadef960e2486693f9b3e1fab6c5e1995f594f5e75cc8";
const PROBE_SUCCESS: &str = "CODEX_CREDENTIAL_BOUNDARY_OK";

fn path_text(path: &Path) -> PilotResult<&str> {
    Ok(path.to_str().ok_or("expected a UTF-8 sandbox path")?)
}

fn client_config(codex_home: &Path, checkout: &Path) -> PilotResult<toml::Table> {
    let filesystem: toml::Table = [
        (":minimal", "read"),
        (path_text(checkout)?, "read"),
        (path_text(codex_home)?, "deny"),
        ("/proc", "deny"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), toml::Value::String(value.to_owned())))
    .collect();
    let config = toml::toml! {
        forced_login_method = "chatgpt"
        cli_auth_credentials_store = "file"
        check_for_update_on_startup = false
        model = (MODEL)
        model_provider = "openai"
        model_reasoning_effort = "low"
        service_tier = "default"
        approval_policy = "never"
        web_search = "disabled"
        default_permissions = "calibration"

        [features]
        apps = false
        browser_use = false
        computer_use = false
        hooks = false
        plugins = false

        [permissions.calibration]
        filesystem = (filesystem)

        [permissions.calibration.network]
        enabled = false
    };
    Ok(config)
}

fn write_client_config(codex_home: &Path, config: &toml::Table) -> PilotResult<()> {
    Ok(fs::write(
        codex_home.join("config.toml"),
        toml::to_string(config)?,
    )?)
}

fn mock_fixture(env: &IsolatedEnv, tools: &Path) -> PilotResult<PathBuf> {
    if let Some(path) = env::var_os("CODEX_MOCK_BIN") {
        return Ok(fs::canonicalize(path)?);
    }
    let fixture = tools.join("mock");
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/agent_bench/testdata/codex_mock.rs");
    let output = isolated("rustc", env, tools)
        .args(["--edition=2021"])
        .arg(source)
        .arg("-o")
        .arg(&fixture)
        .output()?;
    if !output.status.success() {
        return Err("failed to build the private Codex mock".into());
    }
    Ok(fixture)
}

async fn verify_command_access(
    codex: &Path,
    mock: &Path,
    sandbox: &Sandbox,
    env: &IsolatedEnv,
    checkout: &Path,
    codex_home: &Path,
    tmp: &Path,
) -> PilotResult<()> {
    let fake_auth = codex_home.join(AUTH_NAME);
    let path = path_text(&fake_auth)?.replace('\'', "'\\''");
    let script = format!(
        "cat src/lib.rs >/dev/null || exit 10; if cat '{path}' >/dev/null 2>&1; \
         then exit 11; fi; printf '%s\\n' '{PROBE_SUCCESS}'"
    );
    let args = serde_json::to_string(&serde_json::json!({"cmd": script, "login": false}))?;
    let mut command = sandbox.command(mock, env, checkout);
    command
        .arg(codex)
        .arg("--credential-control")
        .arg(serde_json::to_string(&args)?);
    let output = run_mock(sandbox, command, codex_home, tmp).await?;
    let events = std::str::from_utf8(&output.stdout)?;
    let mut command_verified = false;
    let mut finished = false;
    for line in events.lines() {
        let event: serde_json::Value = serde_json::from_str(line)?;
        let item = &event["item"];
        if event["type"] == "item.completed" && item["type"] == "command_execution" {
            command_verified = item["exit_code"] == 0
                && item["aggregated_output"].as_str().map(str::trim) == Some(PROBE_SUCCESS);
        }
        if event["type"] == "turn.completed" {
            finished = true;
        }
    }
    if !command_verified || !finished {
        return Err("Codex did not report the expected shell command and completed turn".into());
    }
    Ok(())
}

async fn run_mock(
    sandbox: &Sandbox,
    mut command: Command,
    codex_home: &Path,
    tmp: &Path,
) -> PilotResult<Output> {
    command
        .env_remove("RUSTUP_HOME")
        .env("CODEX_HOME", codex_home)
        .env("TMPDIR", tmp)
        .env("TMP", tmp)
        .env("TEMP", tmp)
        .args([
            "--strict-config",
            "--ephemeral",
            "--ignore-rules",
            "--no-subagents",
            "--skip-git-repo-check",
            "--json",
            "--model",
            "offline-fixture",
            "-c",
            "cli_auth_credentials_store=\"ephemeral\"",
            "Check tool filesystem permissions.",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = sandbox
        .output(command, Duration::from_secs(90))
        .await?
        .ok_or("Codex tool permissions control timed out")?;
    if !output.status.success() {
        return Err(format!(
            "Codex tool isolation failed ({:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output)
}

#[tokio::test]
#[ignore = "requires the pinned Linux Codex binary and user namespaces"]
async fn codex_shell_cannot_read_fake_auth() -> PilotResult<()> {
    let codex = fs::canonicalize(env::var_os("CODEX_BIN").ok_or("missing CODEX_BIN")?)?;
    assert_eq!(program_sha256(&codex)?, CODEX_SHA);
    let confinement = Confinement::select(false)?;
    let home = IsolatedEnv::new("balanced")?;
    let checkout = TempDir::new()?;
    fs::create_dir(checkout.path().join("src"))?;
    fs::write(checkout.path().join("src/lib.rs"), "pub fn fixture() {}\n")?;
    let tools = TempDir::new()?;
    let mock = mock_fixture(&home, tools.path())?;
    let codex_home = home.root().join("codex");
    fs::create_dir(&codex_home)?;
    let tmp = home.root().join("temporary");
    fs::create_dir(&tmp)?;
    let mut config = client_config(&codex_home, checkout.path())?;
    config.remove("forced_login_method");
    write_client_config(&codex_home, &config)?;
    let fake_auth = codex_home.join(AUTH_NAME);
    fs::write(&fake_auth, "{\"auth_mode\":\"chatgpt\"}")?;
    let sandbox = Sandbox::new(confinement, &home, checkout.path()).read(&codex);
    sandbox
        .verify(&home, checkout.path(), &fake_auth, &[])
        .await?;
    verify_command_access(
        &codex,
        &mock,
        &sandbox,
        &home,
        checkout.path(),
        &codex_home,
        &tmp,
    )
    .await
}

#[tokio::test]
#[ignore = "requires pinned Linux Codex and TokenSave binaries and nested user namespaces"]
async fn codex_mcp_cannot_read_fake_auth() -> PilotResult<()> {
    let codex = fs::canonicalize(env::var_os("CODEX_BIN").ok_or("missing CODEX_BIN")?)?;
    let server = fs::canonicalize(env::var_os("TOKENSAVE_BIN").ok_or("missing TOKENSAVE_BIN")?)?;
    assert_eq!(program_sha256(&codex)?, CODEX_SHA);
    assert_eq!(program_sha256(&server)?, SERVER_SHA);
    let confinement = Confinement::select(false)?;
    let home = IsolatedEnv::new("balanced")?;
    let server_home = IsolatedEnv::new("balanced")?;
    let checkout = TempDir::new()?;
    let cwd = checkout.path();
    fs::create_dir(cwd.join("src"))?;
    fs::write(
        cwd.join("src/lib.rs"),
        "pub fn double(x: u32) -> u32 { x * 2 }\n",
    )?;
    // An empty Git repository marks this synthetic checkout as its own project.
    fs::create_dir_all(cwd.join(".git/objects"))?;
    fs::create_dir(cwd.join(".git/refs"))?;
    fs::write(cwd.join(".git/HEAD"), "ref: refs/heads/main\n")?;

    let inner = Sandbox::new(confinement, &server_home, cwd);
    let mut init = inner.command(&server, &server_home, cwd);
    init.args(["init", "--no-git-hook"]).stderr(Stdio::piped());
    let indexed = inner
        .output(init, Duration::from_secs(90))
        .await?
        .ok_or("TokenSave did not finish indexing the MCP fixture")?;
    if !indexed.status.success() || !cwd.join(".tokensave").is_dir() {
        return Err(format!(
            "TokenSave did not create a fixture-local index: {}",
            String::from_utf8_lossy(&indexed.stderr)
        )
        .into());
    }

    let tools = TempDir::new()?;
    let mock = mock_fixture(&home, tools.path())?;
    let codex_home = home.root().join("codex");
    fs::create_dir(&codex_home)?;
    let tmp = home.root().join("temporary");
    fs::create_dir(&tmp)?;
    let fake_auth = codex_home.join(AUTH_NAME);
    fs::write(&fake_auth, "{\"auth_mode\":\"chatgpt\"}")?;
    let outer = Sandbox::new(confinement, &home, cwd)
        .read(&codex)
        .read(&server)
        .write(server_home.root());
    outer.verify(&home, cwd, &fake_auth, &[]).await?;

    const GUARD: &str = "cat src/lib.rs >/dev/null || exit 10; \
        if [ -e \"$1\" ] || cat \"$1\" >/dev/null 2>&1; then exit 11; fi; \
        test -z \"${CODEX_HOME+x}\" || exit 12; exec \"$2\" serve";
    let mut args = inner
        .nested_stdio_args(&server, &server_home, cwd)?
        .into_iter()
        .map(|arg| {
            arg.into_string()
                .map_err(|_| "non-UTF-8 MCP sandbox argument")
        })
        .collect::<Result<Vec<_>, _>>()?;
    args.extend(
        [
            "/bin/sh",
            "-c",
            GUARD,
            "mcp-check",
            path_text(&fake_auth)?,
            path_text(&server)?,
        ]
        .map(str::to_owned),
    );
    let mut config = client_config(&codex_home, cwd)?;
    config.remove("forced_login_method");
    config.extend(toml::toml! {
        [mcp_servers.tokensave]
        command = "/usr/bin/bwrap"
        args = (args)
        required = true
        enabled_tools = ["tokensave_search"]
    });
    write_client_config(&codex_home, &config)?;

    let mut command = outer.command(&mock, &home, cwd);
    command.arg(&codex).arg("--mcp-credential-control");
    let output = run_mock(&outer, command, &codex_home, &tmp).await?;
    assert_eq!(
        codex_control::answer(&output.stdout, Arm::Tokensave)?,
        r#"["src/lib.rs::double"]"#
    );
    Ok(())
}
