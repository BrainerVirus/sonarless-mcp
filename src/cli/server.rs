//! The commands around the shared server that need no module of their own.
use super::{Env, Verb, dir_arg, text};
use crate::{idle, mcp, remote};
use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde_json::Value;

pub const START: Verb = Verb {
    command: || Command::new("start").about("Start (or create) the shared SonarQube server"),
    run: |_| {
        let e = Env::machine()?;
        super::upgrade::auto_update(&e.cfg);
        e.server.ensure()?;
        idle::touch(&e.cfg);
        let _ = idle::ensure_watcher(&e.cfg);
        let (user, pass) = (
            e.cfg.get(crate::config::ADMIN_USER),
            e.cfg.get(crate::config::ADMIN_PASS),
        );
        println!("SonarQube is up: {} ({user}/{pass})", e.cfg.server_url());
        Ok(())
    },
};

pub const RESET: Verb = Verb {
    command: || {
        Command::new("reset")
            .about("Delete the current SonarQube version's scan history and start fresh")
            .arg(
                Arg::new("yes")
                    .long("yes")
                    .action(ArgAction::SetTrue)
                    .help("confirm deleting this version's scan history"),
            )
    },
    run: |args| {
        if !args.get_flag("yes") {
            bail!("this deletes the scan history of the current SonarQube version; re-run with --yes");
        }
        let e = Env::machine()?;
        let _ = e.mcp.stop();
        e.server.reset()?;
        println!("Fresh SonarQube is up: {}", e.cfg.server_url());
        Ok(())
    },
};

pub const PROJECT: Verb = Verb {
    command: || {
        Command::new("project")
            .about("Show the detected project key, name, scanner and where they came from")
            .arg(dir_arg("dir"))
    },
    run: |args| {
        let p = Env::project(text(args, "dir"))?.project;
        println!(
            "root:    {}\nkey:     {}  ({})\nname:    {}  ({})\nscanner: {}",
            p.root.display(),
            p.key,
            p.key_source,
            p.name,
            p.name_source,
            p.build.name()
        );
        if !p.props.is_empty() {
            println!("properties:");
            for (k, v) in &p.props {
                println!("  {k}={v}");
            }
        }
        Ok(())
    },
};

pub const RESULTS: Verb = Verb {
    command: || {
        Command::new("results")
            .about("Print the project's key metrics and save them as JSON")
            .arg(dir_arg("dir"))
            .arg(
                Arg::new("output")
                    .short('o')
                    .long("output")
                    .value_name("file")
                    .help("JSON output file (default: SONARLESS_METRICS_FILE in the project root)"),
            )
    },
    run: results,
};

fn results(args: &ArgMatches) -> Result<()> {
    const METRICS: [&str; 13] = [
        "alert_status",
        "bugs",
        "vulnerabilities",
        "code_smells",
        "security_hotspots",
        "coverage",
        "duplicated_lines_density",
        "ncloc",
        "reliability_rating",
        "security_rating",
        "sqale_rating",
        "security_review_rating",
        "open_issues",
    ];
    let e = Env::project(text(args, "dir"))?;
    let raw = match e.server.admin().measures(&e.project.key, &METRICS) {
        Ok(raw) => raw,
        Err(err) => bail!("{err} (is the server running and was {} scanned?)", e.project.key),
    };
    let measures: Value = serde_json::from_str(raw.get())?;
    let file = match text(args, "output") {
        Some(file) => file.into(),
        None => e.project.root.join(e.cfg.get(crate::config::METRICS_FILE)),
    };
    std::fs::write(&file, serde_json::to_string_pretty(&measures)? + "\n")
        .with_context(|| file.display().to_string())?;
    for m in measures["component"]["measures"].as_array().into_iter().flatten() {
        let show = |v: &Value| v.as_str().map_or_else(|| v.to_string(), Into::into);
        println!("  {:<26} {}", show(&m["metric"]), show(&m["value"]));
    }
    println!("\nSaved to {}", file.display());
    Ok(())
}

pub const DAEMON: Verb = Verb {
    command: || {
        Command::new("daemon")
            .about("Idle watcher (started automatically)")
            .hide(true)
    },
    run: |_| {
        let e = Env::machine()?;
        let mut names = vec![e.cfg.server_container(), e.cfg.mcp_container()];
        names.extend(remote_containers(&e).iter().map(mcp::Container::name));
        idle::watch(&e.cfg, &names, || stop_containers(&e), |line| eprintln!("{line}"))
    },
};

/// The MCP containers of the configured remotes (java engine).
pub fn remote_containers(e: &Env) -> Vec<mcp::Container> {
    let remotes = remote::load(&e.cfg).unwrap_or_default();
    remotes
        .iter()
        .map(|r| mcp::Container::remote(e.cfg.clone(), e.mcp.log.clone(), &r.name, &r.url, r.port))
        .collect()
}

/// Stops the MCP containers, then the server.
pub fn stop_containers(e: &Env) -> Result<()> {
    let mut first = e.mcp.stop();
    for c in remote_containers(e) {
        first = first.and(c.stop());
    }
    e.server.stop().and(first)
}
