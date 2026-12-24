use super::Verb;
use crate::clients::tui::{self, Choice};
use crate::clients::{self, Client, Direct, SERVER_NAME, SetupOptions, autostart, shell_quote};
use crate::config::{self, Config};
use crate::docker;
use crate::mcp::gateway;
use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::PathBuf;

pub const VERB: Verb = Verb { command, run };

const LONG: &str = "\
Detect Claude Code, Grok Build (Cursor), opencode, VS Code and Codex, and register the
\"sonarqube\" MCP server in the ones you pick. Installed clients are preselected.
With --remove, unregister instead.

Clients that can reach the shared gateway (\"sonarless-mcp serve\") over HTTP are
pointed at it directly, so no per-client process runs: Claude Code always (its
headersHelper starts the gateway), opencode once the gateway starts at login,
and Grok Build, VS Code and Codex once it starts at login and SONARLESS_MCP_TOKEN
holds the gateway token in your shell. The login autostart, installed here when
a chosen client needs it, is a systemd user unit on Linux, a LaunchAgent on
macOS, and on Windows a per-user Run key (HKCU, no admin) that runs
gateway-autostart.vbs through wscript, so no console window shows. Where it
cannot be installed, and for every client with --stdio, setup registers the
stdio bridge \"sonarless-mcp mcp\" instead.

Non-interactive: --list shows what was found without changing anything; --yes
picks every detected client (or every configured one with --remove);
--clients picks an explicit list.";

fn command() -> Command {
    let flag = |name: &'static str, help: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue).help(help);
    Command::new("setup")
        .arg(super::ignored_args())
        .about("Register sonarless-mcp in your AI clients (detects what's installed)")
        .long_about(LONG)
        .arg(
            Arg::new("clients")
                .long("clients")
                .value_name("strings")
                .action(ArgAction::Append)
                .help("no picker: these clients (claude,cursor,opencode,vscode,codex; grok = cursor)"),
        )
        .arg(flag(
            "list",
            "only show which clients are detected/configured; change nothing",
        ))
        .arg(flag("remove", "unregister instead of register"))
        .arg(flag(
            "stdio",
            "register the stdio bridge (sonarless-mcp mcp) everywhere instead of direct HTTP",
        ))
        .arg(
            flag(
                "yes",
                "no picker: use every detected (or, with --remove, configured) client",
            )
            .short('y'),
        )
}

fn run(args: &ArgMatches) -> Result<()> {
    let exe = client_exe()?;
    let env = clients::Env::real();
    let remove = args.get_flag("remove");

    println!("Detecting AI clients...");
    let choices: Vec<_> = Client::ALL.iter().map(|c| choice(*c, &env, remove)).collect();
    if args.get_flag("list") {
        for (client, c) in Client::ALL.iter().zip(&choices) {
            println!("  {:<10} {:<20} {}", client.id(), c.label, c.tag);
        }
        return Ok(());
    }

    let named: Vec<&str> = args
        .get_many::<String>("clients")
        .into_iter()
        .flatten()
        .filter(|v| !v.is_empty())
        .flat_map(|v| v.split(','))
        .collect();
    let pick = |selected: Vec<bool>| {
        Client::ALL
            .into_iter()
            .zip(selected)
            .filter(|(_, s)| *s)
            .map(|(c, _)| c)
    };
    let chosen: Vec<Client> = if !named.is_empty() {
        by_name(&named)?
    } else if args.get_flag("yes") {
        pick(choices.iter().map(|c| c.available).collect()).collect()
    } else if !std::io::stdin().is_terminal() {
        bail!("no terminal for the picker; use --yes or --clients claude,cursor,...");
    } else {
        let heading = if remove {
            "Remove the SonarQube MCP server from:"
        } else {
            "Register the SonarQube MCP server in:"
        };
        let Some(selected) = tui::multi_select(heading, choices)? else {
            println!("Cancelled; nothing changed.");
            return Ok(());
        };
        pick(selected).collect()
    };
    if chosen.is_empty() {
        println!("Nothing selected; nothing changed.");
        return Ok(());
    }

    let failed = if remove {
        unregister(&env, &chosen)
    } else {
        register(&env, &chosen, &exe, args.get_flag("stdio"))?
    };
    if !failed.is_empty() {
        bail!("failed for: {}", failed.join(", "));
    }
    Ok(())
}

fn choice(client: Client, env: &clients::Env, remove: bool) -> Choice {
    let (detected, configured) = (client.detected(env), client.configured(env));
    let available = if remove { configured } else { detected };
    Choice {
        label: client.label(),
        tag: match (configured, detected) {
            (true, _) => "already configured",
            (_, true) => "detected",
            _ => "not installed",
        },
        available,
        selected: available,
    }
}

fn by_name(names: &[&str]) -> Result<Vec<Client>> {
    let mut chosen = vec![];
    for name in names {
        let id = if *name == "grok" { "cursor" } else { name }; // Grok Build, formerly Cursor
        let client = Client::ALL.into_iter().find(|c| c.id() == id).with_context(|| {
            let ids = Client::ALL.map(Client::id).join(", ");
            format!("unknown client {id:?} (want {ids})")
        })?;
        if !chosen.contains(&client) {
            chosen.push(client);
        }
    }
    Ok(chosen)
}

/// Returns the labels of the clients that failed.
fn unregister(env: &clients::Env, chosen: &[Client]) -> Vec<&'static str> {
    let mut failed = vec![];
    for c in chosen {
        if let Err(e) = c.remove(env) {
            println!("  ✗ {:<20} {e:#}", c.label());
            failed.push(c.label());
            continue;
        }
        let _ = c.remove_skill(env);
        println!("  ✓ {:<20} removed from {}", c.label(), c.location(env));
    }
    if !Client::ALL.iter().any(|c| c.configured(env)) {
        remove_gateway(env);
    }
    failed
}

/// Returns the labels of the clients that failed.
fn register(env: &clients::Env, chosen: &[Client], exe: &str, stdio: bool) -> Result<Vec<&'static str>> {
    let (cfg, _) = Config::load(None)?;
    let token = cfg.gateway_token()?;
    let (outcomes, autostart) = clients::setup(
        env,
        chosen,
        &SetupOptions {
            exe,
            direct: &gateway_direct(&cfg, exe),
            env_token: config::env_var(config::GATEWAY_TOKEN_ENV).as_deref() == Some(&token),
            stdio,
            gateway_env: &gateway_env(),
            log_file: &gateway_log(&cfg),
        },
    );
    let (mut failed, mut env_missing, mut skills) = (vec![], false, false);
    for o in outcomes {
        let label = o.client.label();
        let name = match o.name {
            Ok(name) => name,
            Err(e) => {
                println!("  ✗ {label:<20} {e:#}");
                failed.push(label);
                continue;
            }
        };
        let how = if o.direct {
            "direct HTTP to the gateway"
        } else {
            "stdio bridge (`sonarless-mcp mcp`)"
        };
        let note = if name == SERVER_NAME {
            String::new()
        } else {
            format!(" (your existing {SERVER_NAME:?} server was left as is)")
        };
        println!(
            "  ✓ {label:<20} registered as {name:?} in {}: {how}{note}",
            o.client.location(env)
        );
        if let Some(why) = o.why {
            println!("    (kept the stdio bridge: {why})");
            env_missing |= o.needs_env;
        }
        match o.client.install_skill(env, crate::version()) {
            Err(e) => println!("    (skill not installed: {e:#})"),
            Ok(Some(file)) => {
                println!("    + skill {}", file.display());
                skills = true;
            }
            Ok(None) => {}
        }
    }
    if skills {
        println!("\nThe agent skill copies update with sonarless-mcp; `sonarless-mcp skill list` shows them.");
    }
    if let Some(file) = autostart {
        println!(
            "\nThe gateway ({}) starts at login: {}",
            cfg.gateway_url(),
            file.display()
        );
    }
    if env_missing && autostart::supported(env) {
        println!(
            "\nTo connect Grok Build/Codex directly too, export the gateway token in your shell profile\n\
             (~/.bashrc, ~/.zshrc, ...), open a new terminal and re-run `sonarless-mcp setup`:\n  \
             export {}=\"$(cat {})\"",
            config::GATEWAY_TOKEN_ENV,
            shell_quote(&cfg.gateway_token_file().to_string_lossy())
        );
    }
    println!("\nRestart the clients to load it. The first tool call pulls the SonarQube images (a few GB);");
    println!("run `sonarless-mcp start` now to get that out of the way.");
    if let Err(e) = docker::available() {
        println!("\nwarning: {e:#}");
    }
    Ok(failed)
}

/// The path client configs name.
pub fn client_exe() -> Result<String> {
    let exe = super::installed_exe()?.to_string_lossy().into_owned();
    // Windows resolves links to a verbatim path, which a client may not run.
    Ok(exe.strip_prefix(r"\\?\").map(Into::into).unwrap_or(exe))
}

/// Where direct client entries point.
pub fn gateway_direct(cfg: &Config, exe: &str) -> Direct {
    Direct {
        exe: exe.into(),
        url: cfg.gateway_url(),
        token_file: cfg.gateway_token_file(),
        token_env: config::GATEWAY_TOKEN_ENV,
    }
}

/// What the autostarted gateway needs from setup's environment to read the same
/// config as everything else.
pub fn gateway_env() -> BTreeMap<String, String> {
    let general = [
        config::HOME_ENV,
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "DOCKER_HOST",
        "PATH",
    ];
    let settings = config::KEYS.iter().filter(|k| !k.project).map(|k| k.name);
    general
        .into_iter()
        .chain(settings)
        .filter_map(|k| Some((k.to_owned(), config::env_var(k)?)))
        .collect()
}

pub fn gateway_log(cfg: &Config) -> PathBuf {
    cfg.cache_dir.join("gateway.log")
}

/// Undoes what setup did for the gateway once no client uses it: the login autostart,
/// and a gateway still running without a service manager (Windows, or one Claude
/// Code's helper started).
fn remove_gateway(env: &clients::Env) {
    if autostart::installed(env).is_some() {
        match autostart::remove(env) {
            Ok(()) => println!("  ✓ gateway autostart removed"),
            Err(e) => println!("  ✗ gateway autostart not removed: {e:#}"),
        }
    }
    let Ok((cfg, _)) = Config::load(None) else { return };
    match gateway::stop(&cfg) {
        Ok(true) => println!("  ✓ gateway stopped"),
        Ok(false) => {}
        Err(e) => println!("  ✗ gateway not stopped: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_are_named_once_and_grok_is_cursor() {
        assert_eq!(
            by_name(&["grok", "claude", "cursor"]).unwrap(),
            [Client::Cursor, Client::Claude]
        );
        assert_eq!(
            by_name(&["zed"]).unwrap_err().to_string(),
            "unknown client \"zed\" (want claude, cursor, opencode, vscode, codex)"
        );
    }
}
