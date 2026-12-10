package cli

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/scan"
	"github.com/spf13/cobra"
)

// Exit statuses of the binary, listed in the root --help.
const (
	exitError      = 1 // any error, a usage error included
	exitGateFailed = 2 // scan --fail-on-gate: the quality gate failed
)

// exitCodeError carries a non-default exit status out of a command.
type exitCodeError struct {
	code int
	err  error
}

func (e *exitCodeError) Error() string { return e.err.Error() }
func (e *exitCodeError) Unwrap() error { return e.err }

// exitCode is the process exit status for a command's error.
func exitCode(err error) int {
	if err == nil {
		return 0
	}
	var ce *exitCodeError
	if errors.As(err, &ce) {
		return ce.code
	}
	return exitError
}

// runScan runs the scan; a variable so tests can fake it.
var runScan = scan.RunGate

func scanCommand(ctx context.Context) *cobra.Command {
	var opt scan.Options
	var failOnGate bool
	cmd := &cobra.Command{
		Use:   "scan [dir]",
		Short: "Scan a project (auto-detects key and maven/gradle/dotnet/cli scanner)",
		Long: "Scan a project (auto-detects key and maven/gradle/dotnet/cli scanner) and print\n" +
			"a summary: its quality gate, key metrics and where the full scanner log is\n" +
			"saved (--verbose streams it). SCM is turned off when the scanner could not\n" +
			"read it (no git repository, a shallow clone, ...) unless -D sonar.scm.disabled\n" +
			"is given. A failing gate exits 0 unless --fail-on-gate (or\n" +
			config.FailOnGate + "=true) is set; then it exits 2.",
		Args: cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			e, err := load(dirArg(args), true)
			if err != nil {
				return err
			}
			autoUpdate(e.cfg)
			if opt.Scanner == "" {
				opt.Scanner = e.cfg.Get(config.Scanner)
			}
			if !cmd.Flags().Changed("tests") {
				opt.Tests = e.cfg.Bool(config.ScanTests)
			}
			if !cmd.Flags().Changed("fail-on-gate") {
				failOnGate = e.cfg.Bool(config.FailOnGate)
			}
			res, err := runScan(ctx, e.cfg, e.server, e.project, opt)
			if err != nil {
				return err
			}
			if res.Gate == scan.GateFailed {
				if us := unsyncedRemotes(e.cfg, e.project.Key, time.Now()); len(us) > 0 {
					fmt.Fprintf(cmd.ErrOrStderr(), "hint: CI may judge this project with another gate or rule sets. "+
						"`sonarless-mcp remote sync %s` copies them from %s (%s), so local scans fail on what CI fails on.%s\n",
						us[0].name, us[0].name, us[0].why, alsoUnsynced(us))
				}
			}
			return gateVerdict(res, failOnGate)
		},
	}
	cmd.Flags().StringVar(&opt.Scanner, "scanner", "", "force scanner: cli, maven, gradle or dotnet")
	cmd.Flags().BoolVar(&opt.Tests, "tests", false, "run tests during build-based scans (for coverage)")
	cmd.Flags().StringArrayVarP(&opt.ExtraArgs, "define", "D", nil, "extra analysis property, e.g. -D sonar.exclusions=**/gen/**")
	cmd.Flags().BoolVar(&opt.Verbose, "verbose", false, "stream the scanner's full output (it is always saved to the scan log)")
	cmd.Flags().BoolVar(&failOnGate, "fail-on-gate", false, "exit 2 when the quality gate fails (for CI and scripts)")
	return cmd
}

// syncStale is when an earlier `remote sync` is old enough that a failing
// gate suggests syncing again (the remote's gate or rules may have changed).
const syncStale = 30 * 24 * time.Hour

// unsynced is a remote a project was not synced from recently, and why.
type unsynced struct{ name, why string }

// unsyncedRemotes lists the remotes the project localKey was never synced
// from, then those not synced for syncStale; empty when there is no remote
// or every remote was synced recently, so a scan stays quiet without remotes.
func unsyncedRemotes(cfg *config.Config, localKey string, now time.Time) []unsynced {
	rs, _ := remote.Load(cfg)
	var never, stale []unsynced // never synced first: the likelier cause
	for _, r := range rs {
		last := remote.LastSynced(cfg, r.Name, localKey)
		switch age := now.Sub(last); {
		case last.IsZero():
			never = append(never, unsynced{r.Name, "never synced for this project"})
		case age > syncStale:
			stale = append(stale, unsynced{r.Name, fmt.Sprintf("last synced %d days ago", int(age.Hours()/24))})
		}
	}
	return append(never, stale...)
}

// maxUnsyncedNamed is how many unsynced remotes a hint names.
const maxUnsyncedNamed = 3

// alsoUnsynced names the unsynced remotes after the first (the one the hint
// suggests), up to maxUnsyncedNamed in all, then counts the rest; "" when
// there is only one.
func alsoUnsynced(us []unsynced) string {
	if len(us) < 2 {
		return ""
	}
	var parts []string
	for _, u := range us[1:min(len(us), maxUnsyncedNamed)] {
		parts = append(parts, fmt.Sprintf("%s (%s)", u.name, u.why))
	}
	if n := len(us) - maxUnsyncedNamed; n > 0 {
		parts = append(parts, fmt.Sprintf("+%d more", n))
	}
	return " Also unsynced: " + strings.Join(parts, ", ") + "."
}

// gateVerdict turns a finished scan's gate into the command's result: a
// failing gate is reported, not an error, unless failOnGate. With failOnGate
// an unreadable gate is an error too, so CI never passes without a verdict.
func gateVerdict(res scan.Result, failOnGate bool) error {
	if !failOnGate {
		return nil
	}
	if res.GateErr != nil {
		return fmt.Errorf("could not read the quality gate: %w", res.GateErr)
	}
	if res.Gate == scan.GateFailed {
		return &exitCodeError{code: exitGateFailed, err: errors.New("quality gate failed (--fail-on-gate)")}
	}
	return nil
}
