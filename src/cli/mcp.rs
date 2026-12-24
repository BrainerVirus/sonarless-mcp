//! `sonarless-mcp mcp`: the stdio bridge, and the SonarQube servers it reaches.
use super::{Env, Verb, agent_tools, dir_arg, text, upgrade};
use crate::config::{self, Config};
use crate::idle::procs::{self, Proc};
use crate::mcp::Container;
use crate::mcp::shim::{Backend, Endpoint, Shim};
use crate::remote::{self, Remote};
use crate::sonar::Client;
use crate::{docker, native};
use anyhow::{Context, Result, bail};
use clap::{ArgMatches, Command};
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

pub const VERB: Verb = Verb {
    command: || {
        Command::new("mcp")
            .about("MCP stdio server for AI clients (shares one SonarQube MCP for all of them)")
            .long_about(
                "Speak MCP on stdin/stdout, proxying to the shared SonarQube MCP server.\n\n\
                 Starts the shared SonarQube server on demand (and, with the java engine, the\n\
                 MCP container), resuming the existing ones, keeps the token valid, and defaults every tool's projectKey to\n\
                 the workspace's project. Clients that speak Streamable HTTP can skip this\n\
                 process and connect to the gateway (\"sonarless-mcp serve\") instead; setup\n\
                 picks per client. See \"sonarless-mcp mcp-config <client>\" for both snippets.",
            )
            .arg(dir_arg("workspace"))
    },
    run,
};

fn run(args: &ArgMatches) -> Result<()> {
    let env = Env::project(text(args, "workspace"))?;
    upgrade::auto_update(&env.cfg);
    let backends = backends(&env)?;
    // `status` lists running bridges.
    let _record = procs::register(
        &env.cfg,
        Proc {
            kind: procs::KIND_SHIM.into(),
            workspace: env.project.root.display().to_string(),
            ..Proc::default()
        },
    );
    let mut shim = Shim::new(
        env.cfg.clone(),
        backends,
        Some(env.project.clone()),
        env.server.log.clone(),
    );
    let e = env.clone();
    shim.local = Box::new(move || agent_tools::agent_tools(&e));
    shim.reload = Some(Box::new(move || self::backends(&env)));
    shim.run(std::io::stdin().lock(), std::io::stdout())
}

/// The local backend plus one per configured remote.
pub fn backends(env: &Env) -> Result<Vec<Backend>> {
    let cfg = &env.cfg;
    let (server, mcp) = (env.server.clone(), env.mcp.clone());
    let tokens = env.server.clone();
    let url = cfg.server_url();
    let (endpoint, ensure): (_, Box<dyn Fn() -> _ + Send + Sync>) = if cfg.native() {
        // No MCP container: the tools are answered here, from the Web API.
        let status_url = url.clone();
        let ensure = move || {
            if Client::with_token(&status_url, "").status().is_ok_and(|s| s == "UP") {
                return Ok(());
            }
            server.ensure()
        };
        (native_engine(cfg, &url), Box::new(ensure))
    } else {
        let url = mcp.url();
        let ensure = move || {
            if mcp.alive() && server.running() {
                return Ok(());
            }
            server.ensure()?;
            mcp.ensure()
        };
        (Endpoint::Http(url), Box::new(ensure))
    };
    let mut backends = vec![Backend {
        name: remote::LOCAL.into(),
        about: "the local SonarQube, scanned from your working copy (`sonarless-mcp scan`)".into(),
        api_url: url,
        endpoint,
        ensure,
        token: Box::new(move |_| tokens.token()),
        branch: String::new(),
        remote: false,
        key_map: BTreeMap::new(),
        state: Default::default(),
    }];
    match remote::load(cfg) {
        Ok(remotes) => backends.extend(remotes.into_iter().map(|r| remote_backend(env, r))),
        // A broken remotes file must not take the local server down with it.
        Err(e) => eprintln!("sonarless-mcp: ignoring remotes: {e:#}"),
    }
    Ok(backends)
}

fn remote_backend(env: &Env, r: Remote) -> Backend {
    let cfg = &env.cfg;
    let mut about = format!("remote SonarQube {}", r.url);
    if !r.branch.is_empty() {
        about += &format!(" (branch {} by default)", r.branch);
    }
    let (endpoint, ensure): (_, Box<dyn Fn() -> _ + Send + Sync>) = if cfg.native() {
        // Reachability is probed by the shim; nothing to start.
        (native_engine(cfg, &r.url), Box::new(|| Ok(())))
    } else {
        let c = Container::remote(cfg.clone(), env.server.log.clone(), &r.name, &r.url, r.port);
        let (cfg, local) = (cfg.clone(), env.mcp.clone());
        let url = c.url();
        let container = Mutex::new(c);
        let ensure = move || {
            // Run exactly the MCP server version the local container runs: agents
            // see one tool list, so every server must share its schemas.
            let image = local.running_image_id();
            let c = {
                let mut c = container.lock().unwrap_or_else(PoisonError::into_inner);
                c.image = image.unwrap_or_else(|| std::mem::take(&mut c.image));
                c.clone()
            };
            let current = || c.image == cfg.get(config::MCP_IMAGE) || c.running_image_id().as_ref() == Some(&c.image);
            if c.alive() && current() {
                return Ok(());
            }
            docker::available()?;
            docker::ensure_network(cfg.network())?;
            c.ensure()
        };
        (Endpoint::Http(url), Box::new(ensure))
    };
    let (cfg, name, url) = (cfg.clone(), r.name.clone(), r.url.clone());
    let token = move |rejected| {
        let token = remote::token(&cfg, &name)?;
        if rejected {
            let valid = Client::with_token(&url, &token).check_auth();
            if !valid.with_context(|| format!("couldn't verify the token with {url} (network/VPN?)"))? {
                bail!("token rejected by {url}; update it with `sonarless-mcp remote update {name} --token`");
            }
        }
        Ok(token)
    };
    Backend {
        name: r.name,
        about,
        api_url: r.url,
        endpoint,
        ensure,
        token: Box::new(token),
        branch: r.branch,
        remote: true,
        key_map: r.projects,
        state: Default::default(),
    }
}

/// Answers the SonarQube MCP tools for the server at `url` in this process
/// (SONARLESS_MCP_ENGINE=native).
fn native_engine(cfg: &Config, url: &str) -> Endpoint {
    let toolsets = cfg.get(config::MCP_TOOLSETS);
    let missing = native::unsupported(toolsets);
    if !missing.is_empty() {
        eprintln!(
            "sonarless-mcp: the native MCP engine has no tools for {} (set {}={} for them)",
            missing.join(", "),
            config::MCP_ENGINE,
            config::ENGINE_JAVA
        );
    }
    let read_only = cfg.bool(config::MCP_READ_ONLY);
    Endpoint::Native(Box::new(native::Engine::new(url, toolsets, read_only)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::stderr_log;
    use crate::project::Project;
    use crate::sonar::Server;
    use std::sync::Arc;

    /// SONARLESS_MCP_ENGINE picks what answers the tools for every backend: the MCP
    /// containers (java) or the in-process engine (native), never both.
    #[test]
    fn every_backend_uses_the_configured_engine() {
        for engine in [config::ENGINE_JAVA, config::ENGINE_NATIVE] {
            let dir = tempfile::tempdir().unwrap();
            let mut cfg = Config::for_test(dir.path());
            cfg.set_for_test(config::MCP_ENGINE, engine);
            let cfg = Arc::new(cfg);
            let work = Remote {
                name: "work".into(),
                url: "https://sonar.example.com".into(),
                branch: "develop".into(),
                port: 42300,
                ..Remote::default()
            };
            remote::add(&cfg, work, "tok").unwrap();
            let env = Env {
                cfg: cfg.clone(),
                project: Project::default(),
                server: Server {
                    cfg: cfg.clone(),
                    log: stderr_log(),
                },
                mcp: Container::local(cfg.clone(), stderr_log()),
            };
            let backends = backends(&env).unwrap();
            assert_eq!(backends.len(), 2);
            for b in &backends {
                let native = matches!(b.endpoint, Endpoint::Native(_));
                assert_eq!(native, engine == config::ENGINE_NATIVE, "{} with {engine}", b.name);
            }
            assert_eq!((&*backends[1].branch, backends[1].remote), ("develop", true));
            assert_eq!((backends[1].token)(false).unwrap(), "tok");
        }
    }
}
