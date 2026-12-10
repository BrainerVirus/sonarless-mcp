package cli

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
)

// configTarget is the file a `config set` or `config unset` edits: the user
// config.env, or with --project the project's .sonarless.env.
func configTarget(projectFile bool) (file string, cfg *config.Config, err error) {
	root := ""
	if projectFile {
		wd, err := os.Getwd()
		if err != nil {
			return "", nil, err
		}
		root = project.FindRoot(wd)
	}
	cfg, _, err = config.Load(root)
	if err != nil {
		// An invalid value already in a file must stay fixable from here.
		var dirErr error
		cfg, dirErr = configForEditing()
		if dirErr != nil {
			return "", nil, errors.Join(err, dirErr)
		}
	}
	if projectFile {
		return filepath.Join(root, ".sonarless.env"), cfg, nil
	}
	return cfg.UserConfigFile(), cfg, nil
}

// configForEditing is a configuration with only the dirs set, for editing a
// file whose current content does not load.
func configForEditing() (*config.Config, error) {
	dir, cache, err := config.UserDirs()
	if err != nil {
		return nil, err
	}
	return &config.Config{ConfigDir: dir, CacheDir: cache}, nil
}

// warnEnvOverride says when an environment variable hides the file's value.
func warnEnvOverride(w io.Writer, name string) {
	if v, ok := os.LookupEnv(name); ok && v != "" {
		fmt.Fprintf(w, "note: %s is also set in your environment (%q), which overrides the file\n", name, v)
	}
}

func configSetCommand() *cobra.Command {
	var projectFile bool
	cmd := &cobra.Command{
		Use:   "set <KEY> <VALUE>",
		Short: "Set a setting in config.env (or the project's .sonarless.env)",
		Long: `Set a setting in the user config.env, or with --project in the .sonarless.env
of the project in the current directory (only settings marked [project] in
--help). The key's line is replaced in place and the rest of the file is kept.
The value is checked as sonarless-mcp checks it on every start, and a bad one
is refused without changing the file. Running servers pick a change up the next
time they start; ` + "`sonarless-mcp config`" + ` shows the effective values.

Flags go before the key; everything after it is the value, as it is (quote a
value with spaces).`,
		Example: `  sonarless-mcp config set SONARLESS_MCP_ENGINE native
  sonarless-mcp config set SONARLESS_SONARQUBE_VERSION 26.12.0.136340-community
  sonarless-mcp config set SONARLESS_MCP_JAVA_OPTS "-Xmx64m -XX:+UseSerialGC"
  sonarless-mcp config set --project SONARLESS_PROJECT_KEY acme_web`,
		Args: cobra.ExactArgs(2),
		RunE: func(cmd *cobra.Command, args []string) error {
			name, value := args[0], args[1]
			file, cfg, err := configTarget(projectFile)
			if err != nil {
				return err
			}
			if err := cfg.CheckValue(name, value, projectFile); err != nil {
				return err
			}
			if err := config.SetInFile(file, name, value); err != nil {
				return err
			}
			fmt.Fprintf(cmd.OutOrStdout(), "%s=%s in %s\n", name, value, file)
			warnEnvOverride(cmd.ErrOrStderr(), name)
			return nil
		},
	}
	cmd.Flags().BoolVar(&projectFile, "project", false, "write the project's .sonarless.env instead of config.env")
	// Flags end at the key, so a value such as "-Xmx64m -XX:+UseSerialGC" is
	// taken as it is.
	cmd.Flags().SetInterspersed(false)
	return cmd
}

func configUnsetCommand() *cobra.Command {
	var projectFile bool
	cmd := &cobra.Command{
		Use:   "unset <KEY>",
		Short: "Remove a setting from config.env (or the project's .sonarless.env)",
		Long: `Remove a setting's line from the user config.env, or with --project from the
project's .sonarless.env, so its default (or a lower layer) applies again.`,
		Example: `  sonarless-mcp config unset SONARLESS_MCP_ENGINE`,
		Args:    cobra.ExactArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			name := args[0]
			file, cfg, err := configTarget(projectFile)
			if err != nil {
				return err
			}
			if err := cfg.CheckValue(name, "", projectFile); err != nil {
				return err
			}
			removed, err := config.UnsetInFile(file, name)
			if err != nil {
				return err
			}
			if removed {
				fmt.Fprintf(cmd.OutOrStdout(), "removed %s from %s\n", name, file)
			} else {
				fmt.Fprintf(cmd.OutOrStdout(), "%s is not set in %s\n", name, file)
			}
			warnEnvOverride(cmd.ErrOrStderr(), name)
			return nil
		},
	}
	cmd.Flags().BoolVar(&projectFile, "project", false, "edit the project's .sonarless.env instead of config.env")
	return cmd
}

func configGetCommand() *cobra.Command {
	return &cobra.Command{
		Use:   "get <KEY>",
		Short: "Print a setting's effective value",
		Long: `Print a setting's effective value for the current directory, after defaults,
config.env, the project's .sonarless.env and the environment. ` + "`sonarless-mcp config`" + `
shows every setting and where each value comes from.`,
		Example: `  sonarless-mcp config get SONARLESS_MCP_ENGINE`,
		Args:    cobra.ExactArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			// An invalid port is printed as it is, then fails the command.
			e, problems, err := loadForRepair("", true)
			if err != nil {
				return err
			}
			if err := e.cfg.CheckValue(args[0], "", false); err != nil {
				return err
			}
			fmt.Fprintln(cmd.OutOrStdout(), e.cfg.Get(args[0]))
			return errors.Join(problems...)
		},
	}
}
