package cli

// The upgrade command's UX and wording follow ytrack's `ytrack upgrade`
// (github.com/BrainerVirus/youtrack-cli, pkg/cmd/upgrade).

import (
	"context"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"text/tabwriter"
	"time"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/sonarless-mcp/internal/clients"
	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/docker"
	"github.com/BrainerVirus/sonarless-mcp/internal/idle"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
	"github.com/BrainerVirus/sonarless-mcp/internal/update"
)

// The upgrade's side effects outside the binary; tests replace them.
var (
	newUpgrader = defaultUpgrader
	// refreshSkills brings the installed agent skill copies to this
	// version when a sync is due; it returns what it did per copy.
	refreshSkills = func() []clients.SyncResult { return clients.RefreshSkills(skillEnv()) }
	// newSkillSync runs `skill sync` with the binary an upgrade just
	// installed, so the skill copies take its version now.
	newSkillSync = func(ctx context.Context, exe string) ([]byte, error) {
		return update.RunBinary(ctx, exe, "skill", "sync")
	}
	// refreshImage pulls the configured MCP image.
	refreshImage = pullMCPImage
	// spawnBackground starts the detached background run.
	spawnBackground = func(cfg *config.Config) error {
		return idle.Spawn(cfg, "update.log", "upgrade", "--background")
	}
)

// refreshLog is the log in the cache dir of `upgrade --refresh`, the release
// check a command hands off when it finishes first (see notice.go).
const refreshLog = "release-check.log"

// refreshTimeout bounds `upgrade --refresh`, which nobody waits for.
const refreshTimeout = 30 * time.Second

func defaultUpgrader(cfg *config.Config, log io.Writer) *update.Upgrader {
	return &update.Upgrader{
		Current:    version,
		HTTP:       &http.Client{Timeout: 5 * time.Minute},
		Token:      releaseToken,
		TUFCache:   cfg.CacheDir,
		Executable: os.Executable,
		GOOS:       runtime.GOOS,
		GOARCH:     runtime.GOARCH,
		Run:        update.RunBinary,
		Now:        time.Now,
		StatePath:  update.StatePath(cfg.CacheDir),
		Lock:       func() (func(), error) { return sonar.LockFile(cfg.CacheDir, "update.lock") },
		Log:        log,
	}
}

// refreshSkillsBefore is the first-run fallback that keeps the skill copies
// current after an upgrade the new binary did not sync (one run by an older
// sonarless-mcp, a package manager or a manual copy): before any command it
// silently runs the refresh, which does nothing unless a sync is due. The
// skill commands manage the copies themselves; upgrade reports its own
// refresh; version is the upgrade's smoke test of a binary not yet in place.
func refreshSkillsBefore(cmd *cobra.Command) {
	for c := cmd; c != nil; c = c.Parent() {
		switch c.Name() {
		case "skill", "upgrade", "version", "doctor", "help", "completion", cobra.ShellCompRequestCmd, cobra.ShellCompNoDescRequestCmd:
			return
		}
	}
	refreshSkills()
}

// autoUpdate starts the background run when one is due: once a day (release
// check, MCP image refresh) and once a newer release has soaked a day. It
// never blocks or fails the command that triggered it.
func autoUpdate(cfg *config.Config) {
	// A new release may carry a new skill text: keep installed copies current.
	refreshSkills()
	if !update.Enabled(cfg, version) {
		return
	}
	path, now := update.StatePath(cfg.CacheDir), time.Now()
	if s := update.ReadState(path); !s.RunDue(version, now) {
		return
	}
	update.UpdateState(path, func(s *update.State) { s.Auto.StartedAt = now })
	_ = spawnBackground(cfg)
}

func upgradeCommand() *cobra.Command {
	var check, background, refresh, allowUnsigned bool
	var tag string
	cmd := &cobra.Command{
		Use:     "upgrade",
		Aliases: []string{"update"},
		Short:   "Upgrade sonarless-mcp to the latest release and refresh the MCP image",
		Long: `Upgrade sonarless-mcp to the latest release, or to the release named by --version,
then, with the java engine, pull the latest SonarQube MCP image (the shared
container picks it up the next time it starts from stopped).

The release's checksums file must carry a Sigstore (cosign keyless) signature
made by this repository's release workflow on GitHub Actions, and the archive
must match its SHA-256 in that file. The new binary must then run
` + "`sonarless-mcp version`" + `; only then is the running binary replaced, atomically.
Any failed check refuses the upgrade and changes nothing; the next start runs
the new binary. A binary built from source (` + "`go install`" + `, ` + "`go build`" + `)
carries no signature verifier; upgrade prints the ` + "`go install`" + ` command instead
and exits 1.

Releases published before signing existed (v0.8.1 and older) carry no
signature. To go back to one of them, name it and pass --allow-unsigned: it is
then installed on its checksum alone. A later release without a signature, or
any release whose signature fails, is always refused.

sonarless-mcp also upgrades itself in the background, once a newer release is
a day old (checked daily); SONARLESS_AUTO_UPDATE=false turns that off. In a
terminal, a one-line notice on stderr names a newer release at most once a day;
SONARLESS_UPDATE_NOTICE=false turns it off.

GitHub's API allows 60 requests an hour per IP address without a token: set
GH_TOKEN (or GITHUB_TOKEN), or log in with gh, to raise that. When the API is
rate-limited anyway, releases are read from the github.com releases page.`,
		Example: `  sonarless-mcp upgrade
  sonarless-mcp upgrade --check
  sonarless-mcp upgrade --version v0.9.0
  sonarless-mcp upgrade --version v0.8.1 --allow-unsigned`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			e, err := load("", false)
			if err != nil {
				return err
			}
			ctx, cancel := context.WithTimeout(cmd.Context(), 10*time.Minute)
			defer cancel()
			out, errOut := cmd.OutOrStdout(), cmd.ErrOrStderr()
			switch {
			case background:
				runBackground(ctx, e.cfg, out, errOut)
				return nil
			case refresh:
				return runRefresh(cmd.Context(), e.cfg)
			case check:
				return runCheck(ctx, newUpgrader(e.cfg, errOut), out, tag)
			}
			res, err := runUpgrade(ctx, newUpgrader(e.cfg, errOut), out, errOut, tag, allowUnsigned)
			refreshSkillsAfter(ctx, res, out, "")
			refreshImage(ctx, e.cfg, out, errOut, "")
			return err
		},
	}
	cmd.Flags().BoolVar(&check, "check", false, "only report whether a newer release exists; change nothing")
	cmd.Flags().StringVar(&tag, "version", "", "install this release `tag` (e.g. v0.9.0) instead of the latest")
	cmd.Flags().BoolVar(&allowUnsigned, "allow-unsigned", false, "with --version: install an older release published before signing, on its checksum alone")
	cmd.Flags().BoolVar(&background, "background", false, "the daily background run: quiet, log-friendly, waits a day after a release")
	_ = cmd.Flags().MarkHidden("background")
	cmd.Flags().BoolVar(&refresh, "refresh", false, "refresh the cached latest release (the notice's handed-off check)")
	_ = cmd.Flags().MarkHidden("refresh")
	for _, f := range []string{"background", "check", "version", "allow-unsigned"} {
		cmd.MarkFlagsMutuallyExclusive("refresh", f)
	}
	cmd.MarkFlagsMutuallyExclusive("check", "allow-unsigned")
	cmd.MarkFlagsMutuallyExclusive("background", "check")
	cmd.MarkFlagsMutuallyExclusive("background", "version")
	cmd.MarkFlagsMutuallyExclusive("background", "allow-unsigned")
	return cmd
}

// runRefresh is `upgrade --refresh`: it asks for the latest release and
// records it in the state file, as the notice's daily check does, whatever
// the last check's age (the command that started it recorded the attempt).
// It installs nothing.
func runRefresh(ctx context.Context, cfg *config.Config) error {
	ctx, cancel := context.WithTimeout(ctx, refreshTimeout)
	defer cancel()
	if err := update.Refresh(ctx, releaseClient(noticeHTTP), update.StatePath(cfg.CacheDir), noticeNow()); err != nil {
		return fmt.Errorf("release check: %w", err)
	}
	return nil
}

// runCheck is `upgrade --check`: it reports and changes nothing.
func runCheck(ctx context.Context, u *update.Upgrader, out io.Writer, tag string) error {
	res, err := u.Check(ctx, tag)
	if err != nil {
		return err
	}
	switch {
	case res.Newer:
		fmt.Fprintf(out, "sonarless-mcp %s is available (installed: %s)\n%s\nRun `sonarless-mcp upgrade` to install it.\n", res.Latest, res.Current, res.URL)
	case !update.IsRelease(res.Current):
		fmt.Fprintf(out, "the latest release is %s (installed: %s, a development build)\n", res.Latest, res.Current)
	case tag != "" && res.Latest != res.Current:
		fmt.Fprintf(out, "sonarless-mcp %s is older than the installed %s\n", res.Latest, res.Current)
	default:
		fmt.Fprintf(out, "sonarless-mcp %s is up to date\n", res.Current)
	}
	return nil
}

func runUpgrade(ctx context.Context, u *update.Upgrader, out, errOut io.Writer, tag string, allowUnsigned bool) (*update.Result, error) {
	if !canVerify(u) && !allowUnsigned {
		// The command alone goes to stdout, for a script to run; the refusal
		// is the error (stderr, exit 1), so nobody mistakes it for an upgrade.
		fmt.Fprintln(out, goInstallCommand(tag))
		return nil, fmt.Errorf("%w, so it cannot install a signed release: "+
			"reinstall it with the installer (docs/install.md), or build it from source with the `go install` command above", update.ErrNoVerifier)
	}
	if !update.IsRelease(u.Current) && tag == "" {
		fmt.Fprintln(out, "development build; not self-updating (install a release, or name one with --version)")
		return nil, nil
	}
	res, err := u.Upgrade(ctx, tag, allowUnsigned)
	if err != nil {
		return nil, err
	}
	switch {
	case res.Updated:
		if res.Unsigned {
			fmt.Fprintf(errOut, "warning: %s has no signature; it was installed on its checksum alone (--allow-unsigned)\n", res.Latest)
		}
		verb := "Upgraded"
		if !res.Newer {
			verb = "Installed" // an older release, named with --version
		}
		fmt.Fprintf(out, "%s sonarless-mcp %s to %s (%s); restart your AI clients to use it\n", verb, res.Current, res.Latest, res.Path)
	case tag != "":
		fmt.Fprintf(out, "sonarless-mcp %s is already installed\n", res.Current)
	default:
		fmt.Fprintf(out, "sonarless-mcp %s is up to date\n", res.Current)
	}
	return res, nil
}

// canVerify reports whether u can verify release signatures: release builds
// embed the verifier helper; `go install` and plain `go build` binaries do
// not (tests set a Verifier).
func canVerify(u *update.Upgrader) bool { return u.Verifier != nil || update.HasVerifier() }

// goInstallCommand installs release tag (or the latest) from source: the Go
// module proxy and checksum database vouch for the source instead of a
// release signature.
func goInstallCommand(tag string) string {
	if tag == "" {
		tag = "latest"
	}
	return "go install github.com/" + update.Repo + "/cmd/sonarless-mcp@" + tag
}

// refreshSkillsAfter brings the agent skill copies in line after an upgrade
// run and prints one line per copy, like `ytrack upgrade`. When a newer
// binary was installed, the running (old) one would stamp its own version,
// so the new binary's `skill sync` rewrites them instead; a release without
// that command (0.9.0 and older) refreshes them on its first run. A
// downgrade leaves the copies alone (they are newer; the older binary keeps
// them). Without an install, this binary's own refresh runs.
func refreshSkillsAfter(ctx context.Context, res *update.Result, out io.Writer, stamp string) {
	switch {
	case res == nil || !res.Updated:
		var rows [][3]string
		for _, r := range refreshSkills() {
			rows = append(rows, [3]string{r.Action, r.Path, r.Version})
		}
		printSkillRows(out, stamp, rows)
	case !res.Newer:
		// A downgrade: never rewrite copies with an older skill.
	default:
		b, err := newSkillSync(ctx, res.Path)
		rows := parseSkillSync(b)
		printSkillRows(out, stamp, rows)
		switch {
		case err != nil && len(rows) == 0:
			fmt.Fprintf(out, "%sthe agent skill copies take sonarless-mcp %s the next time it runs\n", stamp, res.Latest)
		case err != nil:
			fmt.Fprintf(out, "%ssome agent skill copies were not updated; `sonarless-mcp skill list` shows them\n", stamp)
		}
	}
}

// parseSkillSync reads `skill sync` output: action, skill directory and
// version per line, tab-separated. Other lines are skipped.
func parseSkillSync(b []byte) [][3]string {
	var rows [][3]string
	for _, l := range strings.Split(string(b), "\n") {
		if f := strings.Split(strings.TrimRight(l, "\r"), "\t"); len(f) == 3 {
			rows = append(rows, [3]string{f[0], f[1], f[2]})
		}
	}
	return rows
}

// printSkillRows prints skill sync rows aligned, the home directory as ~:
//
//	updated    ~/.claude/skills/sonarless-mcp    0.17.0
func printSkillRows(out io.Writer, stamp string, rows [][3]string) {
	if len(rows) == 0 {
		return
	}
	home := skillEnv().Home
	tw := tabwriter.NewWriter(out, 0, 4, 4, ' ', 0)
	for _, r := range rows {
		fmt.Fprintf(tw, "%s%s\t%s\t%s\n", stamp, r[0], tildePath(home, r[1]), r[2])
	}
	_ = tw.Flush()
}

// tildePath writes a path under home as ~/rest.
func tildePath(home, p string) string {
	if home == "" {
		return p
	}
	if rel, err := filepath.Rel(home, p); err == nil && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator)) && !filepath.IsAbs(rel) {
		return filepath.Join("~", rel)
	}
	return p
}

// runBackground is `upgrade --background`, which autoUpdate starts: its
// output goes to update.log, one timestamped line per event.
func runBackground(ctx context.Context, cfg *config.Config, out, errOut io.Writer) {
	stamp := time.Now().Format(time.RFC3339) + " "
	_ = os.Remove(filepath.Join(cfg.CacheDir, "last-update-check")) // the state file replaced it
	var res *update.Result
	if u := newUpgrader(cfg, errOut); update.IsRelease(version) && canVerify(u) {
		var err error
		res, err = u.Background(ctx)
		switch {
		case err != nil:
			fmt.Fprintf(errOut, "%supgrade failed: %v\n", stamp, err)
		case res.Updated:
			fmt.Fprintf(out, "%supgraded sonarless-mcp %s -> %s (%s); restart your AI clients to use it\n", stamp, res.Current, res.Latest, res.Path)
		case res.Waiting:
			fmt.Fprintf(out, "%ssonarless-mcp %s was published at %s; waiting %s before installing it\n",
				stamp, res.Latest, res.PublishedAt.Format(time.RFC3339), update.SoakPeriod)
		case res.BackingOff:
			fmt.Fprintf(out, "%sthe last background upgrade failed; next attempt after %s\n", stamp, res.RetryAt.Format(time.RFC3339))
		}
	}
	refreshSkillsAfter(ctx, res, out, stamp)
	refreshImage(ctx, cfg, out, errOut, stamp)
}

// pullMCPImage pulls the configured MCP image when Docker is available and
// the java engine is in use.
func pullMCPImage(ctx context.Context, cfg *config.Config, out, errOut io.Writer, stamp string) {
	if cfg.Native() || docker.Available(ctx) != nil { // the native engine runs no MCP image
		return
	}
	img := cfg.Get(config.MCPImage)
	before := docker.ImageID(ctx, img)
	if _, err := docker.Run(ctx, "pull", "-q", img); err != nil {
		fmt.Fprintf(errOut, "%spull %s: %v\n", stamp, img, err)
	} else if after := docker.ImageID(ctx, img); after != before {
		fmt.Fprintf(out, "%spulled a newer %s; used from the next MCP start\n", stamp, img)
	}
}
