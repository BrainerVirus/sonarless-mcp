// Command upstream keeps sonarless-mcp's upstream pins current: it checks
// SonarQube, the scanner image, Rust, the SonarQube MCP server and
// cosign, bumps the compatible ones on the deps/upstream branch once a live
// smoke test passes, and opens issues for everything a human must look at.
// docs/automation.md describes the decision table and the workflows.
//
//	go run ./scripts/upstream check [--dry-run] [--apply] [--plan FILE]
//	go run ./scripts/upstream smoke --binary PATH [--report FILE] [--drift FILE]
//	go run ./scripts/upstream publish --plan FILE --smoke FILE [--drift FILE] [--dry-run]
//	go run ./scripts/upstream ci-result --workflow W --branch B --conclusion C --run-url U
package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"strings"
	"time"
)

func main() {
	if err := run(os.Args[1:], os.Stdout, os.Stderr); err != nil {
		fmt.Fprintln(os.Stderr, "upstream:", err)
		os.Exit(1)
	}
}

// Plan is what check decided; publish acts on it.
type Plan struct {
	Current   Pins       `json:"current"`
	Candidate Pins       `json:"candidate"`
	Decisions []Decision `json:"decisions"`
	Bumps     []Bump     `json:"bumps,omitempty"`
	Reviews   []Review   `json:"reviews,omitempty"`
	Files     []string   `json:"files,omitempty"`
	Errors    []string   `json:"errors,omitempty"`
}

// buildPlan decides every source. Pure.
func buildPlan(cur Pins, srcs []source, fetchErrs []error) Plan {
	p := Plan{Current: cur}
	for _, s := range srcs {
		d := decide(s)
		p.Decisions = append(p.Decisions, d)
		if d.Bump != nil {
			p.Bumps = append(p.Bumps, *d.Bump)
		}
		p.Reviews = append(p.Reviews, d.Reviews...)
	}
	for _, e := range fetchErrs {
		p.Errors = append(p.Errors, e.Error())
	}
	p.Candidate = candidatePins(cur, p.Bumps)
	p.Files = filesFor(p.Bumps)
	return p
}

func (p Plan) print(w io.Writer) {
	fmt.Fprintln(w, "Upstream plan")
	for _, d := range p.Decisions {
		latest := d.Latest
		if latest == "" {
			latest = "-"
		}
		cur := d.Current
		if cur == "" {
			cur = "(unpinned)"
		}
		fmt.Fprintf(w, "  %-22s %-26s latest %-26s %s\n", d.Item, cur, latest, d.Summary)
	}
	for _, e := range p.Errors {
		fmt.Fprintf(w, "  error: %s\n", e)
	}
	if len(p.Bumps) > 0 {
		fmt.Fprintf(w, "Auto-bumps on %s (after the smoke test passes): %s\n", upstreamPR, commitSubject(p.Bumps))
		fmt.Fprintf(w, "  files: %s\n", strings.Join(p.Files, ", "))
		fmt.Fprintf(w, "  smoke with SONARLESS_SONARQUBE_VERSION=%s SONARLESS_SCANNER_IMAGE=%s\n",
			p.Candidate.SonarQube, p.Candidate.ScannerImage())
		fmt.Fprintf(w, "  then force-push %s, create or update its PR, and enable auto-merge (squash)\n", upstreamPR)
	} else {
		fmt.Fprintln(w, "No compatible bumps; the daily smoke test runs on the current pins.")
	}
	if len(p.Reviews) > 0 {
		fmt.Fprintln(w, "Review issues (opened once per item and version):")
		for _, r := range p.Reviews {
			fmt.Fprintf(w, "  - %s\n", r.Title)
		}
	}
}

func isCI() bool { return os.Getenv("CI") == "true" }

func run(args []string, stdout, stderr io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: upstream <check|smoke|publish|ci-result> [flags]")
	}
	cmd, args := args[0], args[1:]
	fs := flag.NewFlagSet(cmd, flag.ContinueOnError)
	fs.SetOutput(stderr)
	root := fs.String("root", ".", "repository root")
	dryRun := fs.Bool("dry-run", !isCI(), "print what would happen and change nothing (default outside CI)")
	logf := func(format string, a ...any) { fmt.Fprintf(stdout, format+"\n", a...) }
	gh := func() *github {
		return &github{
			issues: execRunner{dir: *root, env: issuesTokenEnv()},
			prs:    execRunner{dir: *root},
			repo:   os.Getenv("GITHUB_REPOSITORY"),
			dryRun: *dryRun,
			log:    logf,
		}
	}

	switch cmd {
	case "check":
		apply := fs.Bool("apply", false, "edit the pinned files for the compatible bumps")
		planFile := fs.String("plan", "", "write the plan as JSON to this file")
		if err := fs.Parse(args); err != nil {
			return err
		}
		cur, err := readPins(*root)
		if err != nil {
			return err
		}
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
		defer cancel()
		srcs, errs := defaultEndpoints(os.Getenv("GITHUB_TOKEN")).sources(ctx, cur)
		p := buildPlan(cur, srcs, errs)
		p.print(stdout)
		if *dryRun {
			g := gh()
			if all, err := g.issues.run("", "gh", issueListArgs(g.repoPath())...); err == nil {
				if issues, err := parseIssues(all); err == nil {
					for _, r := range p.Reviews {
						if is := findIssue(issues, key{"review", r.Item, r.Version}, ""); is != nil {
							logf("  (%s %s: already noticed in #%d)", r.Item, r.Version, is.Number)
						}
					}
				}
			} else {
				logf("  (could not list existing issues, so every review above is listed: %v)", err)
			}
			logf("Dry run: no file, branch, PR or issue changed.")
		} else if *apply && len(p.Bumps) > 0 {
			if p.Files, err = applyBumps(*root, p.Bumps); err != nil {
				return err
			}
		}
		if *planFile != "" {
			if err := writeJSON(*planFile, p); err != nil {
				return err
			}
		}
		if out := os.Getenv("GITHUB_OUTPUT"); out != "" && isCI() {
			// The smoke step reads the candidate pins as SONARLESS_* settings.
			return appendFile(out, fmt.Sprintf("bumps=%d\nsonarqube_version=%s\nscanner_image=%s\n",
				len(p.Bumps), p.Candidate.SonarQube, p.Candidate.ScannerImage()))
		}
		return nil

	case "smoke":
		binary := fs.String("binary", "", "the sonarless-mcp binary to test (required)")
		report := fs.String("report", "", "write the result as JSON to this file")
		timeout := fs.Duration("timeout", 25*time.Minute, "give up after this long")
		serverPort := fs.Int("server-port", 19234, "SONARLESS_SERVER_PORT of the smoke instance")
		mcpPort := fs.Int("mcp-port", 19235, "SONARLESS_MCP_PORT of the smoke instance")
		gatewayPort := fs.Int("gateway-port", 19233, "SONARLESS_GATEWAY_PORT of the smoke instance")
		driftFile := fs.String("drift", "", "also capture the upstream MCP image's tools/list and write it as JSON to this file")
		driftPort := fs.Int("drift-port", 19236, "host port of the tools/list capture container")
		if err := fs.Parse(args); err != nil {
			return err
		}
		if *binary == "" {
			return errors.New("smoke: --binary is required")
		}
		o := smokeOptions{
			Binary: *binary, Ports: [3]int{*serverPort, *mcpPort, *gatewayPort},
			Timeout: *timeout, Log: stderr, DriftPort: *driftPort,
		}
		drift := DriftReport{Skipped: "the smoke test did not pass, so no SonarQube to list tools against"}
		if *driftFile != "" {
			var err error
			if drift.native, err = readNative(*root); err != nil {
				drift = DriftReport{Error: err.Error()} // the smoke test still runs
			} else {
				o.Drift = &drift
			}
		}
		res := runSmoke(context.Background(), o)
		if *report != "" {
			if err := writeJSON(*report, res); err != nil {
				return err
			}
		}
		if *driftFile != "" {
			if err := writeJSON(*driftFile, drift); err != nil {
				return err
			}
		}
		if !res.Passed {
			return fmt.Errorf("smoke failed: %s", res.Error)
		}
		return nil

	case "publish":
		planFile := fs.String("plan", "", "the plan check wrote (required)")
		smokeFile := fs.String("smoke", "", "the report smoke wrote; missing means the smoke did not run")
		driftFile := fs.String("drift", "", "the tools/list capture smoke --drift wrote; missing skips the drift issue")
		if err := fs.Parse(args); err != nil {
			return err
		}
		var p Plan
		if err := readJSON(*planFile, &p); err != nil {
			return err
		}
		var s SmokeResult
		if err := readJSON(*smokeFile, &s); err != nil {
			s = SmokeResult{Error: "the smoke test did not report: " + err.Error()}
		}
		var drift *DriftReport
		if *driftFile != "" {
			var d DriftReport
			if err := readJSON(*driftFile, &d); err != nil {
				d = DriftReport{Skipped: "no drift report: " + err.Error()}
			}
			var err error
			if d.native, err = readNative(*root); err != nil && d.Skipped == "" {
				d.Error = err.Error() // still publish the rest
			}
			drift = &d
		}
		g := gh()
		git := gitOps{r: execRunner{dir: *root}, dryRun: *dryRun, log: logf}
		return publish(g, git, p, s, drift, runURL())

	case "ci-result":
		workflow := fs.String("workflow", "ci", "name of the workflow that ran")
		branch := fs.String("branch", "", "head branch of the run")
		conclusion := fs.String("conclusion", "", "conclusion of the run")
		url := fs.String("run-url", "", "URL of the run")
		if err := fs.Parse(args); err != nil {
			return err
		}
		return ciResult(gh(), *workflow, *branch, *conclusion, *url)
	}
	return fmt.Errorf("unknown command %q", cmd)
}

// issuesTokenEnv lets issue writes use UPSTREAM_ISSUES_TOKEN (the workflow's
// GITHUB_TOKEN) while PR writes use GH_TOKEN (the PAT).
func issuesTokenEnv() []string {
	if t := os.Getenv("UPSTREAM_ISSUES_TOKEN"); t != "" {
		return []string{"GH_TOKEN=" + t}
	}
	return nil
}

func runURL() string {
	s, r, id := os.Getenv("GITHUB_SERVER_URL"), os.Getenv("GITHUB_REPOSITORY"), os.Getenv("GITHUB_RUN_ID")
	if s == "" || r == "" || id == "" {
		return "(local run)"
	}
	return s + "/" + r + "/actions/runs/" + id
}

func writeJSON(path string, v any) error {
	b, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(path, append(b, '\n'), 0o644)
}

func readJSON(path string, v any) error {
	if path == "" {
		return errors.New("no file given")
	}
	b, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	return json.Unmarshal(b, v)
}

func appendFile(path, text string) error {
	f, err := os.OpenFile(path, os.O_APPEND|os.O_WRONLY|os.O_CREATE, 0o644)
	if err != nil {
		return err
	}
	if _, err := f.WriteString(text); err != nil {
		f.Close()
		return err
	}
	return f.Close()
}
