package cli

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/spf13/cobra"
	"golang.org/x/term"

	"github.com/BrainerVirus/sonarless-mcp/internal/clients"
	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/docker"
	"github.com/BrainerVirus/sonarless-mcp/internal/idle"
	"github.com/BrainerVirus/sonarless-mcp/internal/mcp"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
	"github.com/BrainerVirus/sonarless-mcp/internal/update"
)

// Check outcomes: pass, warn (works, but worth a look) and fail (broken).
const (
	checkPass = "pass"
	checkWarn = "warn"
	checkFail = "fail"
)

// doctorSchema is the version of `doctor --json`'s shape: fields are only
// ever added; a removal or a change of meaning bumps it.
const doctorSchema = 1

// doctorCheck is one finding of `sonarless-mcp doctor`.
type doctorCheck struct {
	ID      string `json:"id"`     // stable: binary, docker, client.claude, remote.<name>, ...
	Status  string `json:"status"` // pass, warn or fail
	Summary string `json:"summary"`
	Fix     string `json:"fix,omitempty"` // the exact command (or step) that fixes it
	repair  *doctorRepair
}

// doctorRepair is a safe local repair `doctor --fix` may apply: it writes
// client entries, skill copies or the login service, or starts something;
// it never deletes containers, volumes or data.
type doctorRepair struct {
	What string
	Run  func(ctx context.Context) error
}

// doctorReport is `doctor --json` and the sonarless_doctor tool's answer.
type doctorReport struct {
	Schema  int           `json:"schema"`
	Version string        `json:"version"`
	OS      string        `json:"os"`
	Arch    string        `json:"arch"`
	Checks  []doctorCheck `json:"checks"`
	Overall string        `json:"overall"` // the worst status
}

// doctorEnv is what the checks look at; tests replace parts of it.
type doctorEnv struct {
	e       *env
	ce      clients.Env
	clients []clients.Client
	exe     string // the running binary, symlinks resolved
	path    string // PATH
	project *project.Project
	now     time.Time
	// latest asks GitHub for the newest release (--check-latest); nil
	// reads only the cached release check.
	latest func(ctx context.Context) (*update.Release, error)
	// listening reports whether something accepts connections on
	// 127.0.0.1:port.
	listening func(port int) bool
}

// doctorTimeout bounds a whole doctor run; each network probe has its own,
// shorter one.
const (
	doctorTimeout = 10 * time.Second
	probeTimeout  = 3 * time.Second
)

// newDoctorEnv is the real environment: this binary, PATH, the clients
// installed here and the project at dir.
var newDoctorEnv = func(e *env, checkLatest bool) *doctorEnv {
	exe, _ := os.Executable()
	if r, err := filepath.EvalSymlinks(exe); err == nil {
		exe = r
	}
	d := &doctorEnv{e: e, ce: clients.DefaultEnv(), clients: clients.All(), exe: exe, path: os.Getenv("PATH"),
		project: e.project, now: time.Now(), listening: portListening}
	if checkLatest {
		d.latest = func(ctx context.Context) (*update.Release, error) {
			c := &update.Client{HTTP: &http.Client{Timeout: probeTimeout}, APIURL: noticeAPIURL}
			return c.Latest(ctx)
		}
	}
	return d
}

// doctorJSON is the sonarless_doctor tool's answer: the report, no repairs.
func doctorJSON(ctx context.Context, e *env) string {
	b, _ := json.MarshalIndent(collectDoctor(ctx, newDoctorEnv(e, false)), "", "  ")
	return string(b)
}

func portListening(port int) bool {
	c, err := net.DialTimeout("tcp", net.JoinHostPort("127.0.0.1", strconv.Itoa(port)), 300*time.Millisecond)
	if err != nil {
		return false
	}
	_ = c.Close()
	return true
}

// stdinIsTTY says whether a person can answer a y/N prompt; tests replace it.
var stdinIsTTY = func() bool { return term.IsTerminal(int(os.Stdin.Fd())) }

func doctorCommand() *cobra.Command {
	var asJSON, fix, yes, checkLatest bool
	cmd := &cobra.Command{
		Use:   "doctor",
		Short: "Check the install, docker, containers, gateway, clients and skill; print the fix for each problem",
		Long: `Run every check sonarless-mcp knows and print each as pass, warn or fail,
with the exact command that fixes it: which binary runs and whether other
copies sit on PATH, the version against the cached latest release, the
background upgrade (and its log), docker, the server and MCP containers
(state, memory against the limit), the ports, the gateway and its login
service, stdio bridges still running an older binary, the local token, each
remote (offline is a warning), the engine, the agent skill copies, each
detected AI client's entry and the project in the current directory.

The checks run at once with short timeouts and reach only localhost and the
configured remotes; --check-latest also asks GitHub for the latest release.

--fix offers the safe local repairs it found (register a client again,
install or refresh skill copies, start the gateway or the server, install
the login service), asks y/N and applies them; --yes skips the question. It
never deletes containers, volumes or data.

An invalid port setting fails a config check of its own, and then no other
check runs (they would probe the wrong ports) and --fix repairs nothing.

Exit status: 0 when every check passes or warns, 1 when any check fails.`,
		Example: `  sonarless-mcp doctor
  sonarless-mcp doctor --json
  sonarless-mcp doctor --fix`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			e, problems, err := loadForRepair("", true)
			if err != nil {
				return err
			}
			if len(problems) > 0 {
				return reportConfigProblems(cmd.OutOrStdout(), problems, asJSON)
			}
			d := newDoctorEnv(e, checkLatest)
			return runDoctor(cmd.Context(), cmd.InOrStdin(), cmd.OutOrStdout(), cmd.ErrOrStderr(), d, doctorOptions{JSON: asJSON, Fix: fix, Yes: yes})
		},
	}
	cmd.Flags().BoolVar(&asJSON, "json", false, "print the checks as JSON: {schema, version, os, arch, checks: [{id, status, summary, fix}], overall}")
	cmd.Flags().BoolVar(&fix, "fix", false, "apply the safe local repairs found, after a y/N question")
	cmd.Flags().BoolVarP(&yes, "yes", "y", false, "with --fix: apply without asking")
	cmd.Flags().BoolVar(&checkLatest, "check-latest", false, "ask GitHub for the latest release instead of using the cached check")
	return cmd
}

type doctorOptions struct{ JSON, Fix, Yes bool }

// errChecksFailed is doctor's exit 1.
var errChecksFailed = errors.New("doctor found failing checks")

func runDoctor(ctx context.Context, in io.Reader, out, errOut io.Writer, d *doctorEnv, o doctorOptions) error {
	r := collectDoctor(ctx, d)
	if o.Fix {
		var repairs []doctorCheck
		for _, c := range r.Checks {
			if c.Status != checkPass && c.repair != nil {
				repairs = append(repairs, c)
			}
		}
		// The prompt and its outcome go to stderr with --json: stdout is the report.
		w := out
		if o.JSON {
			w = errOut
		}
		if len(repairs) == 0 {
			fmt.Fprintln(w, "Nothing --fix can repair; the fixes below are for you to run.")
		} else {
			fmt.Fprintln(w, "doctor --fix would:")
			for _, c := range repairs {
				fmt.Fprintf(w, "  - %s (%s)\n", c.repair.What, c.ID)
			}
			ok, err := confirm(in, w, "Apply these repairs?", o.Yes)
			if err != nil {
				return err
			}
			if ok {
				for _, c := range repairs {
					if err := c.repair.Run(ctx); err != nil {
						fmt.Fprintf(w, "  ✗ %s: %v\n", c.repair.What, err)
					} else {
						fmt.Fprintf(w, "  ✓ %s\n", c.repair.What)
					}
				}
				fmt.Fprintln(w)
				d.now = time.Now()
				r = collectDoctor(ctx, d)
			} else {
				fmt.Fprintln(w, "Nothing changed.")
			}
		}
	}
	if o.JSON {
		b, _ := json.MarshalIndent(r, "", "  ")
		fmt.Fprintln(out, string(b))
	} else {
		printDoctor(out, r)
	}
	if r.Overall == checkFail {
		return errChecksFailed
	}
	return nil
}

// confirm asks a y/N question on w and reads the answer from in. Without a
// terminal it needs yes, so a script never hangs on (or skips past) it.
func confirm(in io.Reader, w io.Writer, question string, yes bool) (bool, error) {
	if yes {
		return true, nil
	}
	if !stdinIsTTY() {
		return false, errors.New("no terminal to answer y/N; re-run with --yes")
	}
	fmt.Fprintf(w, "%s [y/N] ", question)
	line, _ := bufio.NewReader(in).ReadString('\n')
	switch strings.ToLower(strings.TrimSpace(line)) {
	case "y", "yes":
		return true, nil
	}
	return false, nil
}

func printDoctor(w io.Writer, r doctorReport) {
	fmt.Fprintf(w, "sonarless-mcp doctor %s (%s/%s)\n\n", r.Version, r.OS, r.Arch)
	label := map[string]string{checkPass: "PASS", checkWarn: "WARN", checkFail: "FAIL"}
	warns, fails := 0, 0
	for _, c := range r.Checks {
		fmt.Fprintf(w, "%s  %-18s %s\n", label[c.Status], c.ID, c.Summary)
		if c.Fix != "" && c.Status != checkPass {
			fmt.Fprintf(w, "      %-18s fix: %s\n", "", c.Fix)
		}
		switch c.Status {
		case checkWarn:
			warns++
		case checkFail:
			fails++
		}
	}
	fmt.Fprintf(w, "\n%d checks: %d warning(s), %d failure(s).\n", len(r.Checks), warns, fails)
	if fails+warns > 0 {
		fmt.Fprintln(w, "`sonarless-mcp doctor --fix` applies the safe local repairs; a bug? `sonarless-mcp feedback`.")
	}
}

// collectDoctor runs every check: docker first (the container checks need
// it), then the rest at once. The order of the result is fixed.
func collectDoctor(ctx context.Context, d *doctorEnv) doctorReport {
	ctx, cancel := context.WithTimeout(ctx, doctorTimeout)
	defer cancel()
	dctx, dcancel := context.WithTimeout(ctx, probeTimeout+2*time.Second)
	dockerCheck, dockerOK := checkDocker(dctx, d)
	dcancel()

	groups := []func(context.Context) []doctorCheck{
		func(context.Context) []doctorCheck { return []doctorCheck{checkBinary(d)} },
		func(ctx context.Context) []doctorCheck { return checkVersion(ctx, d) },
		func(context.Context) []doctorCheck { return []doctorCheck{dockerCheck} },
		func(ctx context.Context) []doctorCheck { return checkContainers(ctx, d, dockerOK) },
		func(ctx context.Context) []doctorCheck { return checkPorts(ctx, d, dockerOK) },
		func(ctx context.Context) []doctorCheck { return checkGateway(ctx, d) },
		func(context.Context) []doctorCheck { return []doctorCheck{checkBridges(d)} },
		func(ctx context.Context) []doctorCheck { return []doctorCheck{checkToken(ctx, d, dockerOK)} },
		func(ctx context.Context) []doctorCheck { return checkRemotes(ctx, d) },
		func(ctx context.Context) []doctorCheck { return []doctorCheck{checkEngine(ctx, d, dockerOK)} },
		func(context.Context) []doctorCheck { return []doctorCheck{checkSkill(d)} },
		func(context.Context) []doctorCheck { return checkClients(d) },
		func(context.Context) []doctorCheck {
			return append([]doctorCheck{checkProject(d)}, checkProjectConfig(d)...)
		},
	}
	results := make([][]doctorCheck, len(groups))
	var wg sync.WaitGroup
	for i, g := range groups {
		wg.Add(1)
		go func() {
			defer wg.Done()
			results[i] = g(ctx)
		}()
	}
	wg.Wait()
	r := doctorReport{Schema: doctorSchema, Version: version, OS: runtime.GOOS, Arch: runtime.GOARCH, Overall: checkPass}
	for _, cs := range results {
		r.Checks = append(r.Checks, cs...)
	}
	for _, c := range r.Checks {
		if c.Status == checkFail || (c.Status == checkWarn && r.Overall == checkPass) {
			r.Overall = c.Status
		}
	}
	return r
}

// reportConfigProblems is doctor's report when a port setting is invalid:
// one failing check per bad port with its fix, and no other check, since
// they would probe (and --fix start) the wrong ports.
func reportConfigProblems(w io.Writer, problems []error, asJSON bool) error {
	r := doctorReport{Schema: doctorSchema, Version: version, OS: runtime.GOOS, Arch: runtime.GOARCH, Overall: checkFail}
	for _, p := range problems {
		var pe *config.PortError
		if !errors.As(p, &pe) {
			r.Checks = append(r.Checks, problem("config", checkFail, p.Error(), ""))
			continue
		}
		fix := "sonarless-mcp config set " + pe.Name + " <port 1-65535>"
		switch {
		case pe.Source == "env":
			fix = "unset " + pe.Name + " in your environment or set it to a port 1-65535"
		case pe.Source != "" && filepath.Base(pe.Source) == ".sonarless.env":
			fix = "remove " + pe.Name + " from " + pe.Source + " (a machine-wide setting; set it in config.env)"
		}
		r.Checks = append(r.Checks, problem("config."+pe.Name, checkFail,
			pe.Error()+"; the other checks run once it is fixed", fix))
	}
	if asJSON {
		b, _ := json.MarshalIndent(r, "", "  ")
		fmt.Fprintln(w, string(b))
	} else {
		printDoctor(w, r)
	}
	return errChecksFailed
}

func pass(id, summary string) doctorCheck {
	return doctorCheck{ID: id, Status: checkPass, Summary: summary}
}

func problem(id, status, summary, fix string) doctorCheck {
	return doctorCheck{ID: id, Status: status, Summary: summary, Fix: fix}
}

// --- binary and version ---

// binaryNames are the names sonarless-mcp has on PATH.
func binaryNames(goos string) []string {
	if goos == "windows" {
		return []string{"sonarless-mcp.exe"}
	}
	return []string{"sonarless-mcp"}
}

// copiesOnPath is every sonarless-mcp binary on path, symlinks resolved,
// in the order a shell finds them.
func copiesOnPath(path, goos string) []string {
	var out []string
	for _, dir := range filepath.SplitList(path) {
		if dir == "" {
			continue
		}
		for _, n := range binaryNames(goos) {
			p := filepath.Join(dir, n)
			fi, err := os.Stat(p)
			if err != nil || fi.IsDir() {
				continue
			}
			if r, err := filepath.EvalSymlinks(p); err == nil {
				p = r
			}
			if !slices.Contains(out, p) {
				out = append(out, p)
			}
		}
	}
	return out
}

func checkBinary(d *doctorEnv) doctorCheck {
	copies := copiesOnPath(d.path, d.ce.GOOS)
	switch {
	case len(copies) == 0:
		return problem("binary", checkWarn, fmt.Sprintf("running %s; no sonarless-mcp on PATH", d.exe),
			fmt.Sprintf("add %s to PATH (docs/install.md#path), then open a new terminal", filepath.Dir(d.exe)))
	case copies[0] != d.exe:
		return problem("binary", checkWarn, fmt.Sprintf("this is %s, but PATH runs %s", d.exe, copies[0]),
			"keep one install: delete the copies you don't use ("+strings.Join(copies, ", ")+")")
	case len(copies) > 1:
		return problem("binary", checkWarn, fmt.Sprintf("%d installs on PATH; %s runs", len(copies), d.exe),
			"delete the other copies: "+strings.Join(copies[1:], ", "))
	}
	return pass("binary", d.exe+" (the only copy on PATH)")
}

func checkVersion(ctx context.Context, d *doctorEnv) []doctorCheck {
	cfg := d.e.cfg
	if !update.IsRelease(version) || strings.Contains(version, "SNAPSHOT") {
		return []doctorCheck{pass("version", "development build "+version+"; not compared with releases"),
			pass("auto-upgrade", "off for development builds")}
	}
	path := update.StatePath(cfg.CacheDir)
	var checks []doctorCheck
	if d.latest != nil {
		pctx, cancel := context.WithTimeout(ctx, probeTimeout)
		rel, err := d.latest(pctx)
		cancel()
		if err != nil {
			checks = append(checks, problem("version", checkWarn, fmt.Sprintf("%s; the release check failed: %v", version, err),
				"check the network and run `sonarless-mcp upgrade --check`"))
		} else {
			update.UpdateState(path, func(s *update.State) {
				s.CheckedAt = d.now
				if rel.Stable() {
					s.SetLatest(rel)
				}
			})
		}
	}
	s := update.ReadState(path)
	if len(checks) == 0 {
		switch {
		case s.LatestVersion == "":
			checks = append(checks, pass("version", version+"; no release check cached yet (`sonarless-mcp doctor --check-latest` asks GitHub)"))
		case update.Newer(s.LatestVersion, version):
			checks = append(checks, problem("version", checkWarn,
				fmt.Sprintf("%s; %s is out (checked %s)", version, s.LatestVersion, s.CheckedAt.Format(time.DateOnly)), "sonarless-mcp upgrade"))
		default:
			checks = append(checks, pass("version", fmt.Sprintf("%s is the latest release (checked %s)", version, s.CheckedAt.Format(time.DateOnly))))
		}
	}
	log := filepath.Join(cfg.CacheDir, "update.log")
	a := s.Auto
	switch {
	case !cfg.Bool(config.AutoUpdate):
		checks = append(checks, pass("auto-upgrade", "off ("+config.AutoUpdate+"=false)"))
	case a.Error != "":
		checks = append(checks, problem("auto-upgrade", checkWarn,
			fmt.Sprintf("the background upgrade to %s failed %d time(s), last on %s: %s (log %s)",
				a.FailedVersion, a.Failures, a.FailedAt.Format(time.DateOnly), a.Error, log),
			"sonarless-mcp upgrade (prints why it fails)"))
	case a.To != "":
		checks = append(checks, pass("auto-upgrade", fmt.Sprintf("on; last upgraded %s → %s on %s (log %s)", a.From, a.To, a.UpgradedAt.Format(time.DateOnly), log)))
	default:
		checks = append(checks, pass("auto-upgrade", "on (log "+log+")"))
	}
	return checks
}

// --- docker and containers ---

func checkDocker(ctx context.Context, d *doctorEnv) (doctorCheck, bool) {
	if _, err := exec.LookPath("docker"); err != nil {
		return problem("docker", checkFail, "docker CLI not found on PATH",
			"install Docker Desktop (macOS, Windows) or Docker Engine (Linux): https://docs.docker.com/get-docker/"), false
	}
	v, err := docker.Run(ctx, "version", "--format", "{{.Server.Version}}")
	switch {
	case err != nil && strings.Contains(strings.ToLower(err.Error()), "permission denied"):
		fix := "give your user access to the docker socket"
		if d.ce.GOOS == "linux" {
			fix = `sudo usermod -aG docker "$USER", then log out and back in`
		}
		return problem("docker", checkFail, "docker daemon: permission denied", fix), false
	case err != nil:
		fix := "start Docker Desktop"
		if d.ce.GOOS == "linux" {
			fix = "sudo systemctl start docker (or start Docker Desktop)"
		}
		return problem("docker", checkFail, "docker daemon not reachable: "+err.Error(), fix), false
	}
	return pass("docker", "daemon "+v+" reachable"), true
}

// memNearLimit is the share of a container's memory limit that warns.
const memNearLimit = 90.0

func checkContainers(ctx context.Context, d *doctorEnv, dockerOK bool) []doctorCheck {
	if !dockerOK {
		return nil // the docker check says why
	}
	cfg := d.e.cfg
	type role struct{ id, name, label string }
	roles := []role{{"container.server", cfg.ServerContainer(), "SonarQube server"}}
	if _, err := docker.Inspect(ctx, cfg.MCPContainer()); !cfg.Native() || err == nil {
		roles = append(roles, role{"container.mcp", cfg.MCPContainer(), "MCP server"})
	}
	var running []string
	cts := map[string]*docker.Container{}
	for _, r := range roles {
		if ct, err := docker.Inspect(ctx, r.name); err == nil {
			cts[r.name] = ct
			if ct.Running() {
				running = append(running, r.name)
			}
		}
	}
	mem := memoryUse(ctx, running)
	var out []doctorCheck
	for _, r := range roles {
		ct := cts[r.name]
		switch {
		case ct == nil:
			out = append(out, pass(r.id, r.name+" not created yet (created on first use)"))
		case ct.Running():
			m, ok := mem[r.name]
			s := fmt.Sprintf("%s running (%s)", r.name, ct.Image)
			if ok {
				s += fmt.Sprintf("; memory %s of %s (%.0f%%)", m.used, m.limit, m.percent)
			}
			if ok && m.percent >= memNearLimit {
				out = append(out, problem(r.id, checkWarn, s+": near its limit",
					"give Docker more memory (Docker Desktop: Settings → Resources), or lower SONARLESS_WEB_HEAP / SONARLESS_CE_HEAP / SONARLESS_SEARCH_HEAP"))
			} else {
				out = append(out, pass(r.id, s))
			}
		case ct.Status == "exited" || ct.Status == "created":
			out = append(out, pass(r.id, fmt.Sprintf("%s stopped (%s); starts on next use", r.name, ct.Image)))
		default:
			c := problem(r.id, checkFail, fmt.Sprintf("%s is %s (%s)", r.name, ct.Status, ct.Image),
				"sonarless-mcp stop, then sonarless-mcp start")
			if r.id == "container.server" {
				c.repair = &doctorRepair{What: "start the SonarQube server", Run: d.e.server.Ensure}
			}
			out = append(out, c)
		}
	}
	return out
}

type memUse struct {
	used, limit string
	percent     float64
}

// memoryUse is each running container's memory, its limit and the share of
// it in use.
func memoryUse(ctx context.Context, names []string) map[string]memUse {
	out := map[string]memUse{}
	if len(names) == 0 {
		return out
	}
	args := append([]string{"stats", "--no-stream", "--format", "{{.Name}}\t{{.MemUsage}}\t{{.MemPerc}}"}, names...)
	s, err := docker.Run(ctx, args...)
	if err != nil {
		return out
	}
	for _, line := range strings.Split(s, "\n") {
		f := strings.Split(strings.TrimSpace(line), "\t")
		if len(f) < 2 {
			continue
		}
		used, limit, _ := strings.Cut(f[1], "/")
		m := memUse{used: strings.TrimSpace(used), limit: strings.TrimSpace(limit)}
		if len(f) > 2 {
			m.percent, _ = strconv.ParseFloat(strings.TrimSuffix(strings.TrimSpace(f[2]), "%"), 64)
		}
		out[f[0]] = m
	}
	return out
}

func checkPorts(ctx context.Context, d *doctorEnv, dockerOK bool) []doctorCheck {
	cfg := d.e.cfg
	runs := func(name string) bool {
		if !dockerOK {
			return false
		}
		ct, err := docker.Inspect(ctx, name)
		return err == nil && ct.Running()
	}
	type port struct {
		id, key, owner string
		owned          func() bool
	}
	ports := []port{{"port.server", config.ServerPort, "the SonarQube server", func() bool { return runs(cfg.ServerContainer()) }}}
	if !cfg.Native() {
		ports = append(ports, port{"port.mcp", config.MCPPort, "the MCP server", func() bool { return runs(cfg.MCPContainer()) }})
	}
	ports = append(ports, port{"port.gateway", config.GatewayPort, "the gateway", func() bool { return mcp.GatewayStatus(ctx, cfg).Running }})
	var out []doctorCheck
	for _, p := range ports {
		n := cfg.Int(p.key)
		switch {
		case !d.listening(n):
			out = append(out, pass(p.id, fmt.Sprintf("127.0.0.1:%d free for %s", n, p.owner)))
		case p.owned():
			out = append(out, pass(p.id, fmt.Sprintf("127.0.0.1:%d used by %s", n, p.owner)))
		default:
			out = append(out, problem(p.id, checkFail, fmt.Sprintf("127.0.0.1:%d (%s) is taken by another program", n, p.key),
				fmt.Sprintf("sonarless-mcp config set %s <free port>", p.key)))
		}
	}
	return out
}

// --- gateway, login service and bridges ---

// directClients are the configured clients whose entry connects to the
// gateway over HTTP (not the stdio bridge).
func directClients(d *doctorEnv) []clients.Client {
	var out []clients.Client
	url := d.e.cfg.GatewayURL()
	for _, c := range d.clients {
		if c.Entry == nil {
			continue
		}
		if entry, ok := c.Entry(d.ce); ok && strings.Contains(entry, url) {
			out = append(out, c)
		}
	}
	return out
}

// verb agrees with a subject of n clients.
func verb(n int, one, many string) string {
	if n == 1 {
		return one
	}
	return many
}

func labels(cs []clients.Client) string {
	l := make([]string, len(cs))
	for i, c := range cs {
		l[i] = c.Label
	}
	return strings.Join(l, ", ")
}

func checkGateway(ctx context.Context, d *doctorEnv) []doctorCheck {
	cfg := d.e.cfg
	st := mcp.GatewayStatus(ctx, cfg)
	direct := directClients(d)
	var gw doctorCheck
	switch {
	case st.Running && st.Version != "" && st.Version != version:
		gw = problem("gateway", checkWarn, fmt.Sprintf("running on port %d but it is sonarless-mcp %s, this is %s", st.Port, st.Version, version),
			"sonarless-mcp stop --all, then sonarless-mcp ensure (a login service restarts it by itself)")
	case st.Running:
		gw = pass("gateway", fmt.Sprintf("running on port %d (pid %d, %s)", st.Port, st.PID, orDash(st.Version)))
	case len(direct) > 0:
		gw = problem("gateway", checkWarn, fmt.Sprintf("not running; %s %s to it", labels(direct), verb(len(direct), "connects", "connect")), "sonarless-mcp ensure")
		gw.repair = &doctorRepair{What: "start the gateway", Run: func(ctx context.Context) error {
			return mcp.EnsureGateway(ctx, cfg, 5*time.Second)
		}}
	default:
		gw = pass("gateway", "not running (no client connects to it directly)")
	}
	return []doctorCheck{gw, checkAutostart(d, direct)}
}

func checkAutostart(d *doctorEnv, direct []clients.Client) doctorCheck {
	const id = "gateway.autostart"
	ce := d.ce
	if !clients.AutostartSupported(ce) {
		return pass(id, "no login service on this system")
	}
	install := &doctorRepair{What: "install the gateway's login service", Run: func(context.Context) error {
		_, err := clients.InstallAutostart(ce, d.exe, gatewayLog(d.e.cfg), gatewayEnv())
		return err
	}}
	file := clients.AutostartFile(ce)
	if clients.AutostartInstalled(ce) {
		b, _ := os.ReadFile(file)
		switch {
		case otherConfig(ce.GOOS, string(b)) != "":
			return pass(id, file+" runs another sonarless-mcp config; left alone")
		case !strings.Contains(string(b), d.exe):
			c := problem(id, checkWarn, file+" starts another sonarless-mcp binary", "sonarless-mcp setup (installs it again for this binary)")
			c.repair = install
			return c
		}
		return pass(id, "installed: "+file)
	}
	var needs []clients.Client
	for _, c := range direct {
		if c.Direct == clients.DirectAutostart || c.Direct == clients.DirectAutostartEnv {
			needs = append(needs, c)
		}
	}
	if len(needs) == 0 {
		return pass(id, "not installed (no client needs it)")
	}
	c := problem(id, checkWarn, "not installed; "+labels(needs)+" "+verb(len(needs), "needs", "need")+" the gateway running at login", "sonarless-mcp setup")
	c.repair = install
	return c
}

func checkBridges(d *doctorEnv) doctorCheck {
	procs := idle.Running(d.e.cfg, idle.KindShim)
	if len(procs) == 0 {
		return pass("bridges", "no stdio bridges running")
	}
	fi, _ := os.Stat(d.exe)
	var stale []string
	for _, p := range procs {
		exe, err := filepath.EvalSymlinks(p.Exe)
		if err != nil || exe != d.exe || (fi != nil && fi.ModTime().After(p.Started)) {
			stale = append(stale, "pid "+strconv.Itoa(p.PID))
		}
	}
	if len(stale) > 0 {
		return problem("bridges", checkWarn,
			fmt.Sprintf("%d of %d stdio bridge(s) run an older sonarless-mcp binary (%s)", len(stale), len(procs), strings.Join(capList(stale), ", ")),
			"restart the AI clients that use the stdio bridge")
	}
	return pass("bridges", fmt.Sprintf("%d stdio bridge(s), all on this binary", len(procs)))
}

// --- tokens and remotes ---

func checkToken(ctx context.Context, d *doctorEnv, dockerOK bool) doctorCheck {
	e := d.e
	if !dockerOK {
		return pass("token", "not checked: docker is not available")
	}
	if ct, err := docker.Inspect(ctx, e.cfg.ServerContainer()); err != nil || !ct.Running() {
		return pass("token", "server not running; the token is checked when it starts")
	}
	renew := &doctorRepair{What: "create a new local SonarQube token", Run: func(ctx context.Context) error {
		_, err := e.server.Token(ctx)
		return err
	}}
	tok := e.server.ReadToken()
	if tok == "" {
		c := problem("token", checkWarn, "no local token yet", "sonarless-mcp doctor --fix (or any tool call creates one)")
		c.repair = renew
		return c
	}
	pctx, cancel := context.WithTimeout(ctx, probeTimeout)
	defer cancel()
	ok, err := sonar.NewToken(e.cfg.ServerURL(), tok).CheckAuth(pctx)
	switch {
	case err != nil:
		return problem("token", checkWarn, "server running but not answering on "+e.cfg.ServerURL()+": "+err.Error(),
			"wait for it to finish starting; sonarless-mcp status")
	case !ok:
		c := problem("token", checkWarn, "the local server rejects the stored token", "sonarless-mcp doctor --fix (or any tool call makes a new one)")
		c.repair = renew
		return c
	}
	return pass("token", "the local server accepts the stored token")
}

func checkRemotes(ctx context.Context, d *doctorEnv) []doctorCheck {
	rs, err := remote.Load(d.e.cfg)
	if err != nil {
		return []doctorCheck{problem("remotes", checkFail, "remotes.json unreadable: "+err.Error(), "sonarless-mcp remote list")}
	}
	if len(rs) == 0 {
		return []doctorCheck{pass("remotes", "none configured")}
	}
	out := make([]doctorCheck, len(rs))
	var wg sync.WaitGroup
	for i, r := range rs {
		wg.Add(1)
		go func() {
			defer wg.Done()
			id := "remote." + r.Name
			retoken := "sonarless-mcp remote update " + r.Name + " --token"
			tok, err := remote.Token(d.e.cfg, r.Name)
			if err != nil || tok == "" {
				out[i] = problem(id, checkFail, r.Name+": no token stored", retoken)
				return
			}
			pctx, cancel := context.WithTimeout(ctx, probeTimeout)
			defer cancel()
			ok, err := sonar.NewToken(r.URL, tok).CheckAuth(pctx)
			switch {
			case err != nil:
				var apiErr *sonar.APIError
				if errors.As(err, &apiErr) {
					out[i] = problem(id, checkWarn, fmt.Sprintf("%s (%s) answered %v", r.Name, r.URL, err), "sonarless-mcp remote list")
				} else {
					out[i] = problem(id, checkWarn, fmt.Sprintf("%s (%s) unreachable right now (VPN or network down?)", r.Name, r.URL),
						"connect to the VPN or network; the local server keeps working")
				}
			case !ok:
				out[i] = problem(id, checkFail, fmt.Sprintf("%s (%s) rejects the stored token", r.Name, r.URL), retoken)
			default:
				out[i] = pass(id, fmt.Sprintf("%s (%s) reachable; token accepted", r.Name, r.URL))
			}
		}()
	}
	wg.Wait()
	return out
}

// --- engine, skill, clients, project ---

func checkEngine(ctx context.Context, d *doctorEnv, dockerOK bool) doctorCheck {
	cfg := d.e.cfg
	if cfg.Native() {
		return pass("engine", "native: sonarless-mcp answers the SonarQube tools, no MCP container")
	}
	java := "java (the sonarqube-mcp container)"
	if why := cfg.EngineReason(); why != "" {
		java = "java (" + why + "; the sonarqube-mcp container)"
	}
	if !dockerOK {
		return pass("engine", java)
	}
	cds := mcp.ArchiveStatus(ctx, cfg)
	if cds.State == mcp.CDSFailed {
		return problem("engine", checkWarn, "java; the MCP class-data archive failed: "+cds.Detail+" (the MCP server starts slower)",
			"sonarless-mcp appcds rebuild")
	}
	return pass("engine", java+"; class-data archive "+cdsLine(&cds))
}

func checkSkill(d *doctorEnv) doctorCheck {
	const id = "skill"
	if !update.IsRelease(version) {
		return pass(id, "development build: skill copies not compared")
	}
	reg, err := clients.OpenSkillRegistry(d.ce)
	if err != nil {
		return problem(id, checkWarn, "skill registry unreadable: "+err.Error(), "sonarless-mcp skill list")
	}
	var stale, repo, problems []string
	for _, c := range reg.Copies(version) {
		if c.State != clients.StateStale {
			continue
		}
		if c.Managed {
			stale = append(stale, c.Path)
		} else {
			repo = append(repo, c.Dir)
		}
	}
	var missing []string // skills directories of detected clients without a copy
	for _, c := range d.clients {
		dir := c.SkillDir(d.ce)
		if dir == "" || c.Detected == nil || !c.Detected(d.ce) || slices.Contains(missing, dir) {
			continue
		}
		if clients.InspectSkill(d.ce, dir, version).State == clients.StateMissing {
			missing = append(missing, dir)
		}
	}
	var fixes []string
	var repairs []doctorRepair
	if len(stale) > 0 {
		problems = append(problems, fmt.Sprintf("%d stale cop(ies): %s", len(stale), strings.Join(stale, ", ")))
		fixes = append(fixes, "sonarless-mcp skill sync")
		repairs = append(repairs, doctorRepair{What: "update the stale skill copies", Run: func(context.Context) error {
			if unlock, ok := clients.LockSkills(3 * time.Second); ok {
				defer unlock()
			}
			reg, err := clients.OpenSkillRegistry(d.ce)
			if err != nil {
				return err
			}
			if _, ok := reg.Sync(version); !ok {
				_ = reg.Save()
				return errors.New("some copies could not be rewritten; see sonarless-mcp skill list")
			}
			return reg.Save()
		}})
	}
	if len(missing) > 0 {
		problems = append(problems, "no copy in "+strings.Join(missing, ", "))
		fixes = append(fixes, "sonarless-mcp skill install")
		repairs = append(repairs, doctorRepair{What: "install the skill into " + strings.Join(missing, ", "), Run: func(context.Context) error {
			var errs []error
			for _, dir := range missing {
				if _, err := clients.InstallSkillDir(dir, version); err != nil {
					errs = append(errs, err)
				}
			}
			clients.RecordSkills(d.ce, missing, version)
			return errors.Join(errs...)
		}})
	}
	for _, dir := range repo {
		problems = append(problems, "stale repository copy in "+dir)
		fixes = append(fixes, "sonarless-mcp skill install --dir "+dir)
	}
	if len(problems) == 0 {
		return pass(id, fmt.Sprintf("every copy is at %s (sonarless-mcp skill list shows them)", version))
	}
	c := problem(id, checkWarn, strings.Join(problems, "; "), strings.Join(fixes, "; "))
	if len(repairs) > 0 {
		whats := make([]string, len(repairs))
		for i, r := range repairs {
			whats[i] = r.What
		}
		c.repair = &doctorRepair{What: strings.Join(whats, "; "), Run: func(ctx context.Context) error {
			var errs []error
			for _, r := range repairs {
				errs = append(errs, r.Run(ctx))
			}
			return errors.Join(errs...)
		}}
	}
	return c
}

// binaryPath finds sonarless-mcp binary paths in a client entry (JSON or
// TOML).
var binaryPath = regexp.MustCompile(`((?:[A-Za-z]:)?(?:\\\\|\\|/)[^"'\n,\[\]=]*?sonarless-mcp(?:\.exe)?)(?:["'\s,\]]|$)`)

// urlInEntry is a URL in a client entry: its path (the gateway's is
// /sonarless-mcp) is not a binary.
var urlInEntry = regexp.MustCompile(`[A-Za-z][A-Za-z0-9+.-]*://[^\s"']*`)

// entryBinaries are the sonarless-mcp binaries an entry launches.
func entryBinaries(entry string) []string {
	var out []string
	for _, m := range binaryPath.FindAllStringSubmatch(urlInEntry.ReplaceAllString(entry, ""), -1) {
		p := strings.ReplaceAll(m[1], `\\`, `\`)
		if !slices.Contains(out, p) {
			out = append(out, p)
		}
	}
	return out
}

func sameBinary(p, exe string) bool {
	if r, err := filepath.EvalSymlinks(p); err == nil {
		p = r
	}
	return p == exe
}

func checkClients(d *doctorEnv) []doctorCheck {
	cfg := d.e.cfg
	out := make([]doctorCheck, 0, len(d.clients))
	for _, c := range d.clients {
		detected := c.Detected != nil && c.Detected(d.ce)
		entry, configured := "", false
		if c.Entry != nil {
			entry, configured = c.Entry(d.ce)
		}
		if !detected && !configured {
			continue
		}
		id := "client." + c.ID
		setup := "sonarless-mcp setup --clients " + c.ID
		// A registered client keeps its transport: a stdio entry is rewritten
		// as a stdio entry, never switched to direct HTTP behind the user's back.
		stdio := configured && !strings.Contains(entry, cfg.GatewayURL())
		if stdio {
			setup += " --stdio"
		}
		register := &doctorRepair{What: "register sonarless-mcp in " + c.Label, Run: func(context.Context) error {
			token, err := cfg.GatewayToken()
			if err != nil {
				return err
			}
			results, _ := clients.Setup(d.ce, []clients.Client{c}, clients.SetupOptions{
				Exe: d.exe, Direct: gatewayDirect(cfg, d.exe), Stdio: stdio,
				EnvToken:   os.Getenv(config.GatewayTokenEnv) == token,
				GatewayEnv: gatewayEnv(), LogFile: gatewayLog(cfg),
			})
			for _, r := range results {
				if r.Err != nil {
					return r.Err
				}
			}
			return nil
		}}
		if !configured {
			ch := problem(id, checkWarn, c.Label+" is installed but sonarless-mcp is not registered in it", setup+", then restart "+c.Label)
			ch.repair = register
			out = append(out, ch)
			continue
		}
		how := "stdio bridge"
		if strings.Contains(entry, cfg.GatewayURL()) {
			how = "direct HTTP to the gateway"
		}
		bins := entryBinaries(entry)
		if len(bins) > 0 && !slices.ContainsFunc(bins, func(p string) bool { return sameBinary(p, d.exe) }) {
			ch := problem(id, checkWarn, fmt.Sprintf("%s's entry runs %s, not %s", c.Label, bins[0], d.exe), setup+", then restart "+c.Label)
			ch.repair = register
			out = append(out, ch)
			continue
		}
		out = append(out, pass(id, fmt.Sprintf("%s: registered (%s) in %s", c.Label, how, c.Where(d.ce))))
	}
	return out
}

// checkProjectConfig warns about machine-wide settings (ports above all) in
// the project's .sonarless.env, which every command ignores; nothing when
// there are none.
func checkProjectConfig(d *doctorEnv) []doctorCheck {
	if d.project == nil {
		return nil
	}
	mw, err := config.ProjectMachineWide(d.project.Root)
	if err != nil {
		return []doctorCheck{problem("config.project", checkWarn, err.Error(), "")}
	}
	if len(mw) == 0 {
		return nil
	}
	var summary, fix []string
	for _, m := range mw {
		summary = append(summary, m.Warning())
		fix = append(fix, "remove "+m.Name+" from "+m.File+", then "+m.SetCommand())
	}
	return []doctorCheck{problem("config.project", checkWarn, strings.Join(summary, "; "), strings.Join(fix, "; "))}
}

func checkProject(d *doctorEnv) doctorCheck {
	p := d.project
	if p == nil {
		return pass("project", "no workspace")
	}
	s := fmt.Sprintf("%s: key %s (from %s), scanner %s", p.Root, p.Key, p.KeySource, p.Build)
	if home := d.ce.Home; home != "" && filepath.Clean(p.Root) == filepath.Clean(home) {
		return problem("project", checkWarn, s+"; this is your home directory, not a project", "cd into the project, then sonarless-mcp project")
	}
	return pass("project", s)
}
