//! The commands around the shared server that need no module of their own.
use super::{Env, Verb, dir_arg, ignored_args, text};
use crate::{docker, idle, mcp, remote};
use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde_json::Value;

pub const START: Verb = Verb {
    command: || {
        Command::new("start")
            .about("Start (or create) the shared SonarQube server")
            .arg(ignored_args())
    },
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
            .arg(ignored_args())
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
    let file = match text(args, "output").filter(|f| !f.is_empty()) {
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
            .arg(ignored_args())
            .hide(true)
    },
    run: |_| {
        let e = Env::machine()?;
        let mut names = vec![e.cfg.server_container(), e.cfg.mcp_container()];
        names.extend(remote_container_names(&e));
        idle::watch(&e.cfg, &names, || stop_containers(&e), |line| eprintln!("{line}"))
    },
};

/// Every remote MCP container of this instance: those of configured remotes plus
/// any left from a removed remote, found by this instance's label (never by name:
/// instance "x" and an instance named "x-mcp" share a name prefix). A leftover
/// created before the label existed is not found; `remote remove` deletes the
/// container anyway.
pub fn remote_container_names(e: &Env) -> Vec<String> {
    let own = [e.cfg.mcp_container(), e.cfg.server_container()];
    let mut names: Vec<String> = vec![];
    let configured = remote::load(&e.cfg).unwrap_or_default();
    let configured = configured
        .iter()
        .map(|r| mcp::Container::remote(e.cfg.clone(), e.mcp.log.clone(), &r.name, &r.url, r.port).name());
    for name in configured.chain(docker::names(&mcp::instance_label(&e.cfg)).unwrap_or_default()) {
        if !own.contains(&name) && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Stops the local MCP, the server and every remote MCP container (what `stop` and
/// the idle watcher do).
pub fn stop_containers(e: &Env) -> Result<()> {
    let mut results = vec![e.mcp.stop(), e.server.stop()];
    results.extend(remote_container_names(e).iter().map(|name| docker::stop(name)));
    let errors: Vec<_> = results
        .into_iter()
        .filter_map(|r| Some(format!("{:#}", r.err()?)))
        .collect();
    if errors.is_empty() {
        return Ok(());
    }
    bail!(errors.join("\n"))
}
