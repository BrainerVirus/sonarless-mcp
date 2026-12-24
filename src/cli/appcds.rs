//! `appcds`: shows and rebuilds the MCP server's class-data archive.
use super::{Env, Verb};
use crate::config::{ENGINE_NATIVE, MCP_APPCDS, MCP_ENGINE};
use crate::mcp::cds;
use crate::{docker, idle};
use anyhow::{Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};

pub const VERB: Verb = Verb {
    command,
    run: |args| match args.subcommand() {
        Some((_, args)) => rebuild(args),
        None => {
            let e = Env::machine()?;
            docker::available()?;
            println!("{}", cds::status(&e.cfg));
            Ok(())
        }
    },
};

fn command() -> Command {
    Command::new("appcds")
        .about("Show the MCP server's class-data archive (AppCDS); rebuild it")
        .long_about(format!(
            "The shared MCP server starts from a class-data archive built in the\n\
             background for its image and JVM options ({MCP_APPCDS}). Without\n\
             a subcommand, print its state: none, building, ready, used, failed or disabled.\n\n\
             \"appcds rebuild\" builds it again now, instead of after a day for a failed\n\
             build or a rejected archive."
        ))
        .subcommand(
            Command::new("rebuild")
                .about("Build the MCP class-data archive again now (starts SonarQube if needed)")
                .long_about(
                    "Drop the archive's record and build it again for the current MCP image and\n\
                     JVM options. The build is a training start of the MCP server, so it starts\n\
                     the SonarQube server first if it is not running. It waits for the build\n\
                     (about 10 s) unless --no-wait; the MCP server uses the new archive from its\n\
                     next start (sonarless-mcp stop, or the idle stop).",
                )
                .arg(
                    Arg::new("no-wait")
                        .long("no-wait")
                        .action(ArgAction::SetTrue)
                        .help("start the build and return without waiting for it"),
                ),
        )
}

fn rebuild(args: &ArgMatches) -> Result<()> {
    let e = Env::machine()?;
    if !e.cfg.bool(MCP_APPCDS) {
        bail!("the MCP class-data archive is off ({MCP_APPCDS}=false)");
    }
    if e.cfg.native() {
        bail!("the native MCP engine ({MCP_ENGINE}={ENGINE_NATIVE}) runs no JVM and needs no class-data archive");
    }
    e.server.ensure()?;
    idle::touch(&e.cfg);
    let _ = idle::ensure_watcher(&e.cfg);
    let status = cds::rebuild(&e.mcp, !args.get_flag("no-wait"))?;
    println!("{status}");
    if status.state == cds::FAILED {
        bail!("the archive build failed");
    }
    Ok(())
}
