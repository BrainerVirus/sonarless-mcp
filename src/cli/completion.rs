use super::Verb;
use anyhow::{Result, bail};
use clap::builder::Resettable;
use clap::{Arg, ArgAction, ArgMatches, Command};
use clap_complete::Shell;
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

#[cfg(test)]
mod tests {
    use super::*;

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
