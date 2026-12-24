use super::{Env, Verb, setup, text};
use crate::clients::{Client, Direct, json, shell_quote};
use anyhow::{Context, Result};
use clap::builder::{PossibleValue, StringValueParser, TypedValueParser};
use clap::{Arg, ArgMatches, Command};
use serde_json::Value;

pub const VERB: Verb = Verb { command, run };

fn command() -> Command {
    Command::new("mcp-config")
        .about("Print how to register sonarless-mcp in an AI client (direct HTTP or the stdio bridge)")
        .arg(
            Arg::new("client")
                .value_name("claude|opencode|cursor|vscode|codex")
                .required(true)
                .hide_possible_values(true)
                .value_parser(ClientName),
        )
}

/// Any text, with the clients as completions: an unknown client is this command's
/// own error.
#[derive(Clone)]
struct ClientName;

impl TypedValueParser for ClientName {
    type Value = String;

    fn parse_ref(&self, cmd: &Command, arg: Option<&Arg>, value: &std::ffi::OsStr) -> Result<String, clap::Error> {
        StringValueParser::new().parse_ref(cmd, arg, value)
    }

    fn possible_values(&self) -> Option<Box<dyn Iterator<Item = PossibleValue> + '_>> {
        Some(Box::new(Client::ALL.iter().map(|c| PossibleValue::new(c.id()))))
    }
}

fn run(args: &ArgMatches) -> Result<()> {
    let exe = setup::client_exe()?;
    let e = Env::machine()?;
    let direct = setup::gateway_direct(&e.cfg, &exe);
    println!("{}", snippet(text(args, "client").unwrap_or_default(), &exe, &direct)?);
    Ok(())
}

fn snippet(client: &str, exe: &str, d: &Direct) -> Result<String> {
    let client = Client::ALL
        .into_iter()
        .find(|c| c.id() == client)
        .with_context(|| format!("unknown client {client:?}"))?;
    let q = json::to_string(&exe);
    let env = d.token_env;
    // Indented as a member of the object it goes into.
    let member = |v: Value| format!("  \"sonarqube\": {}", json::to_string_pretty(&v).replace('\n', "\n  "));
    let (http, stdio) = match client {
        Client::Claude => (
            format!(
                "claude mcp add-json -s user sonarqube {}",
                shell_quote(&json::to_string(&d.claude()))
            ),
            format!("claude mcp add -s user sonarqube -- {} mcp", shell_quote(exe)),
        ),
        Client::Opencode => (
            format!(
                "Add to ~/.config/opencode/opencode.json under \"mcp\" → \"servers\" (opencode 2.x; 1.x: directly under \"mcp\", plus \"enabled\": true). The gateway must be running (see `sonarless-mcp serve`):\n{}",
                member(d.opencode(true))
            ),
            format!(
                "Add to ~/.config/opencode/opencode.json under \"mcp\":\n  \"sonarqube\": {{ \"type\": \"local\", \"enabled\": true, \"command\": [{q}, \"mcp\"] }}"
            ),
        ),
        Client::Cursor => (
            format!(
                "Add to ~/.cursor/mcp.json under \"mcpServers\" (needs {env} in Cursor's environment and the gateway running):\n{}",
                member(d.cursor())
            ),
            format!(
                "Add to ~/.cursor/mcp.json:\n{{ \"mcpServers\": {{ \"sonarqube\": {{ \"command\": {q}, \"args\": [\"mcp\", \"${{workspaceFolder}}\"] }} }} }}"
            ),
        ),
        Client::Vscode => (
            format!(
                "Add to ~/.copilot/mcp-config.json ($COPILOT_HOME/mcp-config.json) under \"mcpServers\" (needs {env} in VS Code's environment and the gateway running; agents pass the project directory in the `workspace` tool argument):\n{}",
                member(d.copilot())
            ),
            format!(
                "Add to ~/.copilot/mcp-config.json ($COPILOT_HOME/mcp-config.json):\n{{ \"mcpServers\": {{ \"sonarqube\": {{ \"type\": \"stdio\", \"command\": {q}, \"args\": [\"mcp\"], \"tools\": [\"*\"] }} }} }}"
            ),
        ),
        Client::Codex => (
            format!(
                "Add to ~/.codex/config.toml (needs {env} in Codex's environment and the gateway running):\n{}",
                d.codex("sonarqube")
            ),
            format!("Add to ~/.codex/config.toml:\n[mcp_servers.sonarqube]\ncommand = {q}\nargs = [\"mcp\"]"),
        ),
    };
    Ok(format!(
        "Direct HTTP (no per-client process):\n{http}\n\nOr the stdio bridge (one process per client session):\n{stdio}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stdio snippets embed the binary's path as a JSON string, so a path with
    /// quotes, backslashes, $ or spaces cannot break out of it.
    #[test]
    fn stdio_snippets_quote_the_binary_path() {
        let d = Direct {
            exe: "x".into(),
            url: "http://127.0.0.1:9233/mcp".into(),
            token_file: "/t".into(),
            token_env: "SONARLESS_MCP_TOKEN",
        };
        for exe in [
            "/home/a b/bin/sonarless-mcp",
            r#"C:\Users\x"y\sonarless-mcp.exe"#,
            r#"/opt/it's $(rm -rf ~)/"sonarless" & <mcp>"#,
        ] {
            for client in ["opencode", "cursor", "vscode", "codex"] {
                let s = snippet(client, exe, &d).unwrap();
                let stdio = s.split_once("Or the stdio bridge").unwrap().1;
                let body = stdio.splitn(3, '\n').nth(2).unwrap();
                let parse = |text: &str| serde_json::from_str::<Value>(text).unwrap();
                let got = match client {
                    "opencode" => parse(&format!("{{{body}}}"))["sonarqube"]["command"][0].clone(),
                    "codex" => {
                        let line = body.lines().find_map(|l| l.strip_prefix("command = "));
                        parse(line.unwrap()) // TOML basic strings share JSON's escaping
                    }
                    _ => parse(body)["mcpServers"]["sonarqube"]["command"].clone(),
                };
                assert_eq!(got, exe, "{client}");
            }
        }
        assert_eq!(
            snippet("zed", "x", &d).unwrap_err().to_string(),
            "unknown client \"zed\""
        );
    }
}
