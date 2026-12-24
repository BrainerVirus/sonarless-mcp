use super::Verb;
use anyhow::{Result, bail};
use clap::builder::Resettable;
use clap::{Arg, ArgAction, ArgMatches, Command};
use clap_complete::Shell;
use std::ffi::OsString;
use std::io::Write;

pub const VERB: Verb = Verb { command, run };

const SHELLS: [(&str, &str, &str); 4] = [
    (
        "bash",
        "Generate the autocompletion script for bash",
        "Generate the autocompletion script for the bash shell.

This script depends on the 'bash-completion' package.
If it is not installed already, you can install it via your OS's package manager.

To load completions in your current shell session:

  source <(sonarless-mcp completion bash)

To load completions for every new session, execute once:

#### Linux:

  sonarless-mcp completion bash > /etc/bash_completion.d/sonarless-mcp

#### macOS:

  sonarless-mcp completion bash > $(brew --prefix)/etc/bash_completion.d/sonarless-mcp

You will need to start a new shell for this setup to take effect.",
    ),
    (
        "fish",
        "Generate the autocompletion script for fish",
        "Generate the autocompletion script for the fish shell.

To load completions in your current shell session:

  sonarless-mcp completion fish | source

To load completions for every new session, execute once:

  sonarless-mcp completion fish > ~/.config/fish/completions/sonarless-mcp.fish

You will need to start a new shell for this setup to take effect.",
    ),
    (
        "powershell",
        "Generate the autocompletion script for powershell",
        "Generate the autocompletion script for powershell.

To load completions in your current shell session:

  sonarless-mcp completion powershell | Out-String | Invoke-Expression

To load completions for every new session, add the output of the above command
to your powershell profile.",
    ),
    (
        "zsh",
        "Generate the autocompletion script for zsh",
        "Generate the autocompletion script for the zsh shell.

If shell completion is not already enabled in your environment you will need
to enable it.  You can execute the following once:

  echo \"autoload -U compinit; compinit\" >> ~/.zshrc

To load completions in your current shell session:

  source <(sonarless-mcp completion zsh)

To load completions for every new session, execute once:

#### Linux:

  sonarless-mcp completion zsh > \"${fpath[1]}/_sonarless-mcp\"

#### macOS:

  sonarless-mcp completion zsh > $(brew --prefix)/share/zsh/site-functions/_sonarless-mcp

You will need to start a new shell for this setup to take effect.",
    ),
];

fn command() -> Command {
    let shell = |(name, about, long): (&'static str, &'static str, &'static str)| {
        Command::new(name).about(about).long_about(long).arg(
            Arg::new("no-descriptions")
                .long("no-descriptions")
                .action(ArgAction::SetTrue)
                .help("disable completion descriptions"),
        )
    };
    Command::new("completion")
        .about("Generate the autocompletion script for the specified shell")
        .long_about(
            "Generate the autocompletion script for sonarless-mcp for the specified shell.\n\
             See each sub-command's help for details on how to use the generated script.",
        )
        .subcommands(SHELLS.map(shell))
}

fn run(args: &ArgMatches) -> Result<()> {
    let Some((name, args)) = args.subcommand() else {
        return super::skill::print_help(command());
    };
    let Ok(shell) = name.parse::<Shell>() else {
        bail!("no completion for {name}");
    };
    let mut root = super::root();
    if args.get_flag("no-descriptions") {
        root = without_descriptions(root);
    }
    let mut script = vec![];
    clap_complete::generate(shell, &mut root, "sonarless-mcp", &mut script);
    Ok(std::io::stdout().write_all(&script)?)
}

fn without_descriptions(command: Command) -> Command {
    command
        .about(Resettable::Reset)
        .long_about(Resettable::Reset)
        .mut_args(|a| a.help(Resettable::Reset).long_help(Resettable::Reset))
        .mut_subcommands(without_descriptions)
}

/// Answers the completion scripts the Go version generated, which people keep in
/// their shell's completion directory: they ask `__complete <words>` for the
/// candidates of the last word, one per line, and cobra's directive (0: complete
/// file names, 4: do not).
pub fn answer(root: &Command, args: &[OsString]) -> Option<String> {
    let (ask, words) = args.split_first()?;
    let described = match ask.to_str()? {
        "__complete" => true,
        "__completeNoDesc" => false,
        _ => return None,
    };
    let words: Vec<_> = words.iter().map(|w| w.to_string_lossy()).collect();
    let (last, before) = words.split_last()?;
    let option = |command: &Command, word: &str| {
        let long = word.strip_prefix("--");
        let is = |a: &&Arg| {
            a.get_long().is_some_and(|l| long == Some(l)) || a.get_short().is_some_and(|s| word == format!("-{s}"))
        };
        command.get_arguments().find(is).is_some_and(super::takes_value)
    };
    let mut command = root;
    let mut before = before.iter();
    let mut value = false;
    while let Some(word) = before.next() {
        if let Some(sub) = command.find_subcommand(&**word) {
            command = sub;
        } else if option(command, word) {
            value = before.next().is_none();
        }
    }
    let mut found: Vec<(String, String)> = vec![];
    if value {
        // An option's value: only the shell can help, with file names.
    } else if last.starts_with('-') {
        for a in command.get_arguments().filter(|a| !a.is_hide_set()) {
            let help = a.get_help().map(ToString::to_string).unwrap_or_default();
            found.extend(a.get_long().map(|long| (format!("--{long}"), help)));
        }
    } else {
        for c in command.get_subcommands().filter(|c| !c.is_hide_set()) {
            let about = c.get_about().map(ToString::to_string).unwrap_or_default();
            found.push((c.get_name().into(), about));
        }
        for a in command.get_positionals() {
            found.extend(
                a.get_possible_values()
                    .iter()
                    .map(|v| (v.get_name().into(), String::new())),
            );
        }
    }
    found.retain(|(name, _)| name.starts_with(&**last));
    let directive = if found.is_empty() { 0 } else { 4 };
    let line = |(name, about): (String, String)| match about.lines().next() {
        Some(about) if described => format!("{name}\t{about}\n"),
        _ => name + "\n",
    };
    Some(found.into_iter().map(line).collect::<String>() + &format!(":{directive}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_the_go_version_wrote_still_complete() {
        let root = super::super::root();
        let ask = |line: &str| {
            let words: Vec<OsString> = line.split(' ').map(Into::into).collect();
            answer(&root, &words)
        };
        assert_eq!(ask("status --json"), None);
        assert_eq!(ask("__completeNoDesc re").unwrap(), "remote\nreset\nresults\n:4\n");
        assert!(
            ask("__complete remote s")
                .unwrap()
                .starts_with("sync\tMake local scans")
        );
        assert!(ask("__complete scan --sc").unwrap().starts_with("--scanner\t"));
        assert_eq!(ask("__complete scan --scanner ").unwrap(), ":0\n");
        assert_eq!(
            ask("__completeNoDesc mcp-config c").unwrap(),
            "claude\ncursor\ncodex\n:4\n"
        );
        assert!(!ask("__complete ").unwrap().contains("daemon"));
    }

    #[test]
    fn every_shell_has_a_script_that_knows_the_commands() {
        for (name, ..) in SHELLS {
            let mut script = vec![];
            let shell: Shell = name.parse().unwrap();
            clap_complete::generate(shell, &mut super::super::root(), "sonarless-mcp", &mut script);
            let script = String::from_utf8(script).unwrap();
            for word in ["mcp-config", "uninstall", "opencode"] {
                assert!(script.contains(word), "{name}: no {word}");
            }
        }
    }

    #[test]
    fn descriptions_can_be_left_out() {
        let mut script = vec![];
        let mut root = without_descriptions(super::super::root());
        clap_complete::generate(Shell::Fish, &mut root, "sonarless-mcp", &mut script);
        let script = String::from_utf8(script).unwrap();
        assert!(script.contains("mcp-config") && !script.contains("Register the MCP") && !script.contains("no picker"));
    }
}
