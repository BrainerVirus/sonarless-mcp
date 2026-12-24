//! Local SonarQube for any project, plus a shared MCP server for AI agents.
#![cfg_attr(feature = "parse-only", allow(dead_code))] // it parses commands and runs none

/// The standard macros panic when the write fails, and a panic ends the gateway
/// for every client: a full disk under its log must not. Output nobody can read
/// is dropped, and a reader that went away (`| head`) ends the command quietly.
#[cfg(not(test))]
#[macro_use]
mod output {
    macro_rules! eprintln {
        ($($text:tt)*) => {{
            let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{}\n", format_args!($($text)*)));
        }};
    }
    macro_rules! eprint {
        ($($text:tt)*) => {{
            let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!($($text)*));
        }};
    }
    macro_rules! println {
        ($($text:tt)*) => {
            crate::output::printed(std::io::Write::write_fmt(
                &mut std::io::stdout(),
                format_args!("{}\n", format_args!($($text)*)),
            ))
        };
    }
    macro_rules! print {
        ($($text:tt)*) => {
            crate::output::printed(std::io::Write::write_fmt(&mut std::io::stdout(), format_args!($($text)*)))
        };
    }

    pub fn printed(result: std::io::Result<()>) {
        if result.is_err_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe) {
            std::process::exit(141); // as a shell reports SIGPIPE
        }
    }
}

mod cli;
mod clients;
mod config;
mod docker;
mod files;
mod gofmt;
mod http;
mod idle;
mod mcp;
mod native;
mod process;
mod project;
mod remote;
mod scan;
mod sonar;
mod update;

/// The running version: a release's, or "dev".
pub fn version() -> &'static str {
    env!("SONARLESS_BUILD_VERSION")
}

#[cfg(not(feature = "parse-only"))]
fn main() {
    cli::main();
}

#[cfg(feature = "parse-only")]
fn main() -> anyhow::Result<()> {
    cli::parse_only::main()
}
