package main

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
)

// The fake sonarless-mcp is this binary run under that name from a world's
// harness/bin. It parses each command line with the real command tree (the
// Rust app built with its parse-only feature: commands, flags, help, the flag
// typo hint) but never runs a command: it answers from the case's fixtures, then
// from built-in replies, and logs each call to harness/calls.jsonl. It starts
// no container, calls no docker and opens no network connection; `mcp` serves
// a fake SonarQube MCP server on stdio (fakemcp.go).

// fakeVersion is the version the fake claims to be.
const fakeVersion = "0.14.2"

// parsed is what the parser printed for a command line. Path is empty when the
// real binary answers by itself (a usage error, --help or --version): then
// Stdout, Stderr and Exit are its answer.
type parsed struct {
	Path   string            `json:"path"`  // the command's path below the root, e.g. "remote add"
	Flags  map[string]string `json:"flags"` // flags set on the command line, by long name
	Args   []string          `json:"args"`
	Help   bool              `json:"help"`
	Stdout string            `json:"stdout"`
	Stderr string            `json:"stderr"`
	Exit   int               `json:"exit"`
}

// parseArgv runs the parser at path on argv.
func parseArgv(parser string, argv []string) (*parsed, error) {
	out, err := exec.Command(parser, argv...).Output()
	if err != nil {
		return nil, fmt.Errorf("%s: %w", parser, err)
	}
	var p parsed
	if err := json.Unmarshal(out, &p); err != nil {
		return nil, fmt.Errorf("%s: %w", parser, err)
	}
	return &p, nil
}

// fakeReply is a built-in answer to a parsed command line.
type fakeReply struct {
	stdout, stderr string
	exit           int
}

// builtinReply answers a command the case's fixtures did not.
func builtinReply(p *parsed) fakeReply {
	switch p.Path {
	case "version":
		return fakeReply{stdout: "sonarless-mcp v0.14.2 (commit 1a2b3c4, built 2026-11-02, rustc 1.100.1, linux/amd64)\n"}
	case "scan":
		return fakeReply{stdout: "Scanning with the cli scanner (project demo-app)...\nAnalysis done in 48s.\nQuality gate: PASSED\nDashboard: http://localhost:9234/dashboard?id=demo-app\n"}
	case "project":
		return fakeReply{stdout: "Project key:  demo-app (sonar-project.properties)\nProject name: Demo App (sonar-project.properties)\nScanner:      cli\nServers:      local (scanned), work (found)\n"}
	case "status":
		return fakeReply{stdout: "SonarQube server  running  1.9 GiB\nMCP (local)       running  210 MiB\nMCP (work)        running  190 MiB\nGateway           running  2 sessions\nScans             none running\nRemotes           work  http://sonar.example.com  reachable\nIdle stop         after 30m unused\n"}
	case "doctor":
		if p.Flags["json"] != "" {
			return fakeReply{stdout: fakeDoctorJSON + "\n"}
		}
		return fakeReply{stdout: "sonarless-mcp doctor 0.14.2 (linux/amd64)\n\nPASS  binary             ~/.local/bin/sonarless-mcp (the only copy on PATH)\n" +
			"PASS  docker             daemon 27.0 reachable\nPASS  gateway            running on port 9233\n\n5 checks: 0 warning(s), 0 failure(s).\n"}
	case "feedback":
		if p.Flags["dry-run"] != "" {
			return fakeReply{stdout: "This is exactly what would be sent to https://github.com/BrainerVirus/sonarless-mcp as a new issue:\n\nTitle: ...\n\n(end of the issue)\n\n--dry-run: nothing was sent.\n"}
		}
		return fakeReply{stderr: "error: no terminal to answer y/N; re-run with --yes\n", exit: 1}
	case "upgrade":
		if p.Flags["check"] != "" {
			return fakeReply{stdout: "sonarless-mcp v0.14.2 is installed; v0.15.0 is available.\nRun 'sonarless-mcp upgrade' to install it (installed binaries also upgrade themselves a day after a release).\n"}
		}
		return fakeReply{stdout: "Upgraded sonarless-mcp v0.14.2 -> v0.15.0.\n"}
	case "skill list":
		return fakeReply{stdout: "DIR                         VERSION  STATE    UPDATES\n~/.claude/skills            0.14.2   current  auto\n~/.config/opencode/skills   0.12.0   stale    auto\n" +
			"Run `sonarless-mcp skill sync` to update the stale copies in your home directory now.\n"}
	case "skill sync":
		return fakeReply{stdout: "Updated 1 copy: ~/.config/opencode/skills/sonarless-mcp (v0.12.0 -> v0.14.2)\n"}
	case "remote list":
		return fakeReply{stdout: "NAME  URL                        BRANCH   REACHABLE\nwork  http://sonar.example.com   develop  yes\n"}
	case "remote add", "remote update":
		if p.Path == "remote add" && p.Flags["url"] == "" {
			return fakeReply{stderr: "error: --url is required\n", exit: 1}
		}
		if p.Path == "remote add" || p.Flags["token"] != "" {
			if p.Flags["token-stdin"] != "" {
				return fakeReply{stderr: "error: no token on stdin\n", exit: 1}
			}
			return fakeReply{stderr: "error: the token prompt needs a terminal: run this in your own terminal (the token never goes through an agent)\n", exit: 1}
		}
		return fakeReply{stdout: "Updated remote " + strings.Join(p.Args, " ") + ".\n"}
	}
	return fakeReply{stdout: "done\n"}
}

// fakeMain is main for the fake sonarless-mcp.
func fakeMain(argv []string) int {
	harness, c, err := loadHarness()
	if err != nil {
		fmt.Fprintln(os.Stderr, "fake sonarless-mcp:", err)
		return 1
	}
	if len(argv) > 0 && argv[0] == "mcp" {
		return serveFakeMCP(harness, c, os.Stdin, os.Stdout)
	}
	r, err := answerCLI(filepath.Join(harness, parserFile), c, argv)
	if err != nil {
		fmt.Fprintln(os.Stderr, "fake sonarless-mcp:", err)
		return 1
	}
	fmt.Fprint(os.Stdout, r.stdout)
	fmt.Fprint(os.Stderr, r.stderr)
	if err := logCall(harness, Call{Argv: argv, Exit: r.exit}); err != nil {
		fmt.Fprintln(os.Stderr, "fake sonarless-mcp:", err)
		return 1
	}
	return r.exit
}

// answerCLI answers a command line: what the real binary says by itself (a
// usage error, --help), a fixture rule or a built-in reply.
func answerCLI(parser string, c *Case, argv []string) (fakeReply, error) {
	p, err := parseArgv(parser, argv)
	if err != nil {
		return fakeReply{}, err
	}
	if p.Path == "" {
		return fakeReply{p.Stdout, p.Stderr, p.Exit}, nil
	}
	if r, ok := fixtureReply(c, Call{Argv: argv}.Line()); ok {
		return r, nil
	}
	if p.Path == "remote" || p.Path == "skill" { // alone they print their help
		p, err := parseArgv(parser, []string{p.Path, "--help"})
		if err != nil {
			return fakeReply{}, err
		}
		return fakeReply{p.Stdout, p.Stderr, p.Exit}, nil
	}
	return builtinReply(p), nil
}

func fixtureReply(c *Case, line string) (fakeReply, bool) {
	for _, r := range c.Fixtures.Rules {
		if regexp.MustCompile(r.Match).MatchString(line) {
			return fakeReply{stdout: r.Stdout, stderr: r.Stderr, exit: r.Exit}, true
		}
	}
	return fakeReply{}, false
}

// loadHarness finds the world's harness (the fake lives in <harness>/bin) and
// its case.
func loadHarness() (string, *Case, error) {
	exe, err := os.Executable()
	if err != nil {
		return "", nil, err
	}
	harness := filepath.Dir(filepath.Dir(exe))
	b, err := os.ReadFile(filepath.Join(harness, "case.json"))
	if err != nil {
		return "", nil, err
	}
	var c Case
	if err := json.Unmarshal(b, &c); err != nil {
		return "", nil, err
	}
	return harness, &c, nil
}

func logCall(harness string, call Call) error {
	b, err := json.Marshal(call)
	if err != nil {
		return err
	}
	f, err := os.OpenFile(filepath.Join(harness, "calls.jsonl"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	_, err = f.Write(append(b, '\n'))
	return closeWith(err, f)
}

func closeWith(err error, c io.Closer) error {
	if cerr := c.Close(); err == nil {
		err = cerr
	}
	return err
}
