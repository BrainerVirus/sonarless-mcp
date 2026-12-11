package cli

import (
	"bytes"
	"context"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/clients"
)

func TestScrub(t *testing.T) {
	s := newScrubber(scrubInput{
		Home: "/home/alice", User: "alice", Hostname: "alice-laptop.corp.example",
		Secrets:      []string{"gw-secret-123", ""},
		ProjectRoots: []string{"/home/alice/work/acme-billing"},
		ProjectKeys:  []string{"acme-billing", "sonarless-mcp"},
		RemoteNames:  []string{"ci"},
		RemoteHosts:  []string{"sonar.acme.internal"},
	})
	for _, tc := range []struct{ in, want string }{
		{"/home/alice/work/acme-billing/src/a.ts", "<project>/src/a.ts"},
		{"/home/alice/.local/bin/sonarless-mcp", "~/.local/bin/sonarless-mcp"},
		{"user alice on alice-laptop.corp.example and alice-laptop", "user <user> on <host> and <host>"},
		{"/tmp/x/-home-alice-Documents/y and alicex", "/tmp/x/-home-<user>-Documents/y and alicex"},
		{"http://sonar.acme.internal:9000/sonar/api/x", "<remote-1>"},
		{"sonar.acme.internal is down", "<remote-1> is down"},
		{"see https://other.example.org/path?q=1 now", "see <remote-2> now"},
		{"https://bob:pw@git.corp.io/repo.git", "<remote-3>"},
		{"https://github.com/BrainerVirus/sonarless-mcp/issues", "https://github.com/BrainerVirus/sonarless-mcp/issues"},
		{"http://localhost:9234 and http://127.0.0.1:9233/sonarless-mcp", "http://localhost:9234 and http://127.0.0.1:9233/sonarless-mcp"},
		{"token squ_abcdef1234567890", "token <token>"},
		{"Authorization: Bearer abcdefgh12345678", "Authorization: Bearer <token>"},
		{"gw-secret-123 leaked", "<token> leaked"},
		{"password=hunter22 and api_key: 'xyz123'", "password=<secret> and api_key: '<secret>'"},
		{"password: hunter and TOKEN=Get2", "password: <secret> and TOKEN=<secret>"},
		{"with the local token: GET api/x and GET api/y", "with the local token: GET api/x and GET api/y"},
		{"secret: none, password=null, token: Bearer, api_key: required", "secret: none, password=null, token: Bearer, api_key: required"},
		{"gh token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789", "gh token <token>"},
		{"mail alice@acme.com", "mail <email>"},
		{"server at 198.51.100.7 and 192.168.1.20, not 127.0.0.1", "server at <ip> and <ip>, not 127.0.0.1"},
		{"project acme-billing failed", "project <project-key> failed"},
		{"sonarless-mcp scan of sonarless-mcp", "sonarless-mcp scan of sonarless-mcp"},
		{"it does not work with ci", "it does not work with ci"},
		{"sha 3f786850e387550fdab836ed7e6dc881de23001b", "sha <secret>"},
	} {
		if got := s.Scrub(tc.in); got != tc.want {
			t.Errorf("Scrub(%q)\n = %q\nwant %q", tc.in, got, tc.want)
		}
	}
	if got := s.ScrubReport(`{"id":"remote.ci","summary":"ci (http://sonar.acme.internal) unreachable"}`); got != `{"id":"remote.<remote-name-1>","summary":"<remote-name-1> (<remote-1>) unreachable"}` {
		t.Errorf("ScrubReport = %s", got)
	}

	w := newScrubber(scrubInput{Home: `C:\Users\alice`, User: "alice"})
	if got := w.Scrub(`{"command": "C:\\Users\\alice\\bin\\sonarless-mcp.exe"} C:\Users\alice\x C:/Users/alice/y`); got != `{"command": "~\\bin\\sonarless-mcp.exe"} ~\x ~/y` {
		t.Errorf("Windows paths: %s", got)
	}
}

// fakeGH puts a gh on PATH that logs its arguments and stdin; auth says
// whether `gh auth status` succeeds.
func fakeGH(t *testing.T, auth bool) (log string) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("shell-script fake gh")
	}
	dir := t.TempDir()
	log = filepath.Join(dir, "gh.log")
	status := "0"
	if !auth {
		status = "1"
	}
	script := "#!/bin/sh\nprintf 'ARGS:%s\\n' \"$*\" >> '" + log + "'\ncase \"$1 $2\" in\n" +
		"  'auth status') exit " + status + " ;;\n" +
		"  'issue create') printf 'STDIN:' >> '" + log + "'; cat >> '" + log + "'; echo 'https://github.com/BrainerVirus/sonarless-mcp/issues/99' ;;\n" +
		"esac\n"
	if err := os.WriteFile(filepath.Join(dir, "gh"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	return log
}

// feedbackFixture uses the real PATH lookup and runner (fake gh) and
// records browser opens.
func feedbackFixture(t *testing.T) (d *feedbackDeps, opened *[]string) {
	t.Helper()
	opened = &[]string{}
	d = &feedbackDeps{
		look: exec.LookPath, run: runProgram,
		open: func(u string) error { *opened = append(*opened, u); return nil },
		doctor: func(context.Context) string {
			return `{"schema":1,"overall":"warn","checks":[{"id":"binary","status":"warn","summary":"/home/alice/bin/sonarless-mcp"}]}`
		},
		scrub:   newScrubber(scrubInput{Home: "/home/alice", User: "alice"}),
		build:   buildInfo{Version: "2.0.0", OS: "linux", Arch: "amd64", Go: "go1.26"},
		saveDir: t.TempDir(),
		now:     func() time.Time { return time.Date(2026, 12, 10, 9, 0, 0, 0, time.UTC) },
	}
	return d, opened
}

func notTTY(t *testing.T, tty bool) {
	t.Helper()
	old := stdinIsTTY
	stdinIsTTY = func() bool { return tty }
	t.Cleanup(func() { stdinIsTTY = old })
}

var bugReport = feedbackInput{Kind: "bug", Title: "scan fails in /home/alice/app", Actual: "exit 1", Expected: "a scan"}

func feedback(t *testing.T, d *feedbackDeps, in string, fi feedbackInput, yes, dryRun bool) (string, error) {
	t.Helper()
	var out bytes.Buffer
	err := runFeedback(context.Background(), strings.NewReader(in), &out, d, fi, yes, dryRun)
	return out.String(), err
}

func readLog(t *testing.T, log string) string {
	t.Helper()
	b, err := os.ReadFile(log)
	if err != nil && !os.IsNotExist(err) {
		t.Fatal(err)
	}
	return string(b)
}

func TestGivenNoTerminalWhenFeedbackRunsWithoutYesThenItPrintsThePayloadAndSendsNothing(t *testing.T) {
	log := fakeGH(t, true)
	notTTY(t, false)
	d, opened := feedbackFixture(t)
	out, err := feedback(t, d, "y\n", bugReport, false, false)
	if err == nil || !strings.Contains(err.Error(), "--yes") {
		t.Errorf("err %v, want a --yes refusal", err)
	}
	if !strings.Contains(out, "Title: scan fails in ~/app") || !strings.Contains(out, "check the text above before sending") {
		t.Errorf("the payload was not printed first:\n%s", out)
	}
	if l := readLog(t, log); l != "" || len(*opened) > 0 {
		t.Errorf("sent anyway: gh %q, browser %v", l, *opened)
	}
}

func TestGivenNoTerminalWhenTheTitleIsMissingThenFeedbackFails(t *testing.T) {
	notTTY(t, false)
	d, _ := feedbackFixture(t)
	if _, err := feedback(t, d, "", feedbackInput{Kind: "bug"}, true, false); err == nil || !strings.Contains(err.Error(), "--title") {
		t.Errorf("err %v", err)
	}
}

// printedPayload cuts the title and body feedback printed.
func printedPayload(t *testing.T, out string) (title, body string) {
	t.Helper()
	_, rest, ok := strings.Cut(out, "as a new issue:\n\nTitle: ")
	if !ok {
		t.Fatalf("no payload in:\n%s", out)
	}
	title, rest, _ = strings.Cut(rest, "\n\n")
	body, _, ok = strings.Cut(rest, endOfIssue+"\n")
	if !ok {
		t.Fatalf("no end of the issue in:\n%s", out)
	}
	return title, body
}

func TestGivenDryRunWhenFeedbackRunsThenItPrintsExactlyWhatGHThenReceives(t *testing.T) {
	log := fakeGH(t, true)
	notTTY(t, false)
	d, _ := feedbackFixture(t)
	out, err := feedback(t, d, "", bugReport, false, true)
	if err != nil {
		t.Fatal(err)
	}
	if readLog(t, log) != "" {
		t.Fatal("--dry-run called gh")
	}
	title, body := printedPayload(t, out)
	for _, want := range []string{"**Kind:** bug", "### What happened\n\nexit 1", "### What I expected\n\na scan",
		"- sonarless-mcp 2.0.0", "- linux/amd64, go1.26", `"summary":"~/bin/sonarless-mcp"`} {
		if !strings.Contains(body, want) {
			t.Errorf("body lacks %q:\n%s", want, body)
		}
	}
	if strings.Contains(out, "/home/alice") {
		t.Errorf("unscrubbed path in the payload:\n%s", out)
	}

	out, err = feedback(t, d, "", bugReport, true, false)
	if err != nil {
		t.Fatal(err)
	}
	l := readLog(t, log)
	if !strings.Contains(l, "ARGS:auth status --hostname github.com\n") ||
		!strings.Contains(l, "ARGS:issue create -R BrainerVirus/sonarless-mcp --title "+title+" --body-file -\n") {
		t.Errorf("gh calls:\n%s", l)
	}
	if _, sent, _ := strings.Cut(l, "STDIN:"); sent != body {
		t.Errorf("gh got a body other than the one printed:\nprinted %q\nsent    %q", body, sent)
	}
	if !strings.Contains(out, "Sent: https://github.com/BrainerVirus/sonarless-mcp/issues/99") {
		t.Errorf("output:\n%s", out)
	}
}

func TestGivenIdentifiersInTheTitleAndTextWhenFeedbackSendsThenGHReceivesNoneOfThem(t *testing.T) {
	log := fakeGH(t, true)
	notTTY(t, false)
	d, _ := feedbackFixture(t)
	d.scrub = newScrubber(scrubInput{Home: "/home/alice", User: "alice", Hostname: "alice-laptop"})
	for _, fi := range []feedbackInput{
		{Kind: "bug", Title: "fails on ALICE-LAPTOP.corp.acme.io for Alice", Actual: `C:\Users\Alice\x`, Expected: "a scan"},
		{Kind: "bug", Title: "clone of git@corp.acme.io:payments/x.git fails", Actual: "origin git@corp.acme.io:payments/x.git"},
		{Kind: "idea", Title: "/HOME/ALICE/app on fe80::1ff:fe23:4567:890a", Actual: "Alice-Laptop at 8.8.4.4"},
	} {
		if _, err := feedback(t, d, "", fi, true, false); err != nil {
			t.Fatal(err)
		}
	}
	l := strings.ToLower(readLog(t, log))
	for _, leak := range []string{"alice", "corp", "acme", "payments", "fe80", "8.8.4.4"} {
		if strings.Contains(l, leak) {
			t.Errorf("gh received %q:\n%s", leak, l)
		}
	}
}

func TestGivenATerminalWhenTheUserAnswersNoThenNothingIsSent(t *testing.T) {
	log := fakeGH(t, true)
	notTTY(t, true)
	d, opened := feedbackFixture(t)
	out, err := feedback(t, d, "n\n", bugReport, false, false)
	if err != nil || !strings.Contains(out, "Send it? [y/N]") || !strings.Contains(out, "Nothing was sent.") {
		t.Errorf("err %v; output:\n%s", err, out)
	}
	if strings.Contains(readLog(t, log), "issue create") || len(*opened) > 0 {
		t.Error("sent after a no")
	}
}

func TestGivenATerminalWhenFlagsAreMissingThenFeedbackAsksForThem(t *testing.T) {
	fakeGH(t, true)
	notTTY(t, true)
	d, _ := feedbackFixture(t)
	out, err := feedback(t, d, "idea\nA dark mode\nfor the status table\ny\n", feedbackInput{}, false, false)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(out, "Title: A dark mode") || !strings.Contains(out, "### Details\n\nfor the status table") ||
		strings.Contains(out, "What did you expect?") {
		t.Errorf("output:\n%s", out)
	}
}

func TestGivenGHNotLoggedInWhenFeedbackSendsThenItOpensThePrefilledIssue(t *testing.T) {
	log := fakeGH(t, false)
	d, opened := feedbackFixture(t)
	out, err := feedback(t, d, "", bugReport, true, false)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(readLog(t, log), "issue create") || len(*opened) != 1 {
		t.Fatalf("gh %q, opened %v", readLog(t, log), *opened)
	}
	title, body := printedPayload(t, out)
	u, err := url.Parse((*opened)[0])
	if err != nil || u.Host != "github.com" || u.Path != "/BrainerVirus/sonarless-mcp/issues/new" ||
		u.Query().Get("title") != title || u.Query().Get("body") != body {
		t.Errorf("opened %s", (*opened)[0])
	}
}

func TestGivenABodyTooLongForAURLWhenFeedbackSendsThenItSavesTheBodyAndPrintsTheLink(t *testing.T) {
	t.Setenv("PATH", t.TempDir()) // no gh
	d, opened := feedbackFixture(t)
	fi := bugReport
	fi.Actual = strings.Repeat("a long log line\n", 600)
	out, err := feedback(t, d, "", fi, true, false)
	if err != nil {
		t.Fatal(err)
	}
	if len(*opened) != 0 {
		t.Errorf("opened %v", *opened)
	}
	_, body := printedPayload(t, out)
	file := filepath.Join(d.saveDir, "feedback-20261210-090000.md")
	if b, err := os.ReadFile(file); err != nil || string(b) != body {
		t.Errorf("saved body differs (%v)", err)
	}
	if !strings.Contains(out, file) || !strings.Contains(out, issueURL(scrubbedTitle(d, fi), "")) {
		t.Errorf("output:\n%s", out)
	}
}

func scrubbedTitle(d *feedbackDeps, fi feedbackInput) string { return d.scrub.Scrub(fi.Title) }

func TestGivenKindSecurityWhenFeedbackRunsThenItRefusesAndPointsToTheAdvisory(t *testing.T) {
	log := fakeGH(t, true)
	d, opened := feedbackFixture(t)
	out, err := feedback(t, d, "", feedbackInput{Kind: "security", Title: "token leak"}, true, false)
	if err == nil || !strings.Contains(out, advisoryURL) || strings.Contains(out, "token leak") {
		t.Errorf("err %v; output:\n%s", err, out)
	}
	if readLog(t, log) != "" || len(*opened) > 0 {
		t.Error("a security report was sent")
	}
	if exitCode(err) != 1 {
		t.Errorf("exit %d", exitCode(err))
	}
}

func TestGivenTheFeedbackDraftToolWhenAnAgentCallsItThenItReturnsTheDraftAndPostsNothing(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	log := fakeGH(t, true)
	old := newDoctorEnv
	t.Cleanup(func() { newDoctorEnv = old })
	newDoctorEnv = func(*env, bool) *doctorEnv { return d }
	d.clients = []clients.Client{}

	var found bool
	for _, tl := range agentTools(d.e) {
		if tl.Name != "sonarless_feedback_draft" {
			continue
		}
		found = true
		text, isErr := tl.Run(context.Background(), map[string]any{"kind": "bug", "title": "scan hangs", "actual": "it hangs"})
		if isErr || !strings.Contains(text, "Title: scan hangs") || !strings.Contains(text, "### `sonarless-mcp doctor --json`") ||
			!strings.Contains(text, "sonarless-mcp feedback --kind bug --title 'scan hangs' --actual 'it hangs'") {
			t.Errorf("tool answered (error %v):\n%s", isErr, text)
		}
		text, _ = tl.Run(context.Background(), map[string]any{"kind": "security", "title": "x"})
		if !strings.Contains(text, advisoryURL) {
			t.Errorf("security draft: %s", text)
		}
	}
	if !found {
		t.Fatal("sonarless_feedback_draft is not registered")
	}
	if l := readLog(t, log); l != "" {
		t.Errorf("the tool ran gh: %s", l)
	}
}
