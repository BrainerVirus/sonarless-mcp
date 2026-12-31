package main

import (
	"encoding/json"
	"fmt"
	"strings"
	"testing"
)

// fakeGH is an in-memory gh and git: it keeps issues, comments and PRs, and
// records every write.
type fakeGH struct {
	issues   []map[string]any
	comments map[int][]string
	prs      []int
	writes   []string
	tree     string // the tree deps/upstream holds on the remote
	failCmd  string
}

func newFakeGH() *fakeGH { return &fakeGH{comments: map[int][]string{}} }

func (f *fakeGH) addIssue(state string, k key, title string) int {
	n := len(f.issues) + 1
	f.issues = append(f.issues, map[string]any{"number": n, "title": title, "state": state,
		"body": "text\n\n" + k.marker() + "\n"})
	return n
}

func (f *fakeGH) issue(n int) map[string]any { return f.issues[n-1] }

func (f *fakeGH) run(stdin, name string, args ...string) (string, error) {
	line := name + " " + strings.Join(args, " ")
	if f.failCmd != "" && strings.HasPrefix(line, f.failCmd) {
		return "", fmt.Errorf("%s failed", f.failCmd)
	}
	arg := func(i int) string { return args[i] }
	switch {
	case name == "gh" && arg(0) == "api":
		var b strings.Builder
		// One page of issues and a pull request the list must skip.
		for _, is := range f.issues {
			j, _ := json.Marshal(is)
			b.Write(j)
			b.WriteString("\n")
		}
		b.WriteString(`{"number":99,"state":"open","body":"<!-- upstream:kind=review;item=x;version=1 -->","pull_request":{}}` + "\n")
		return b.String(), nil
	case name == "gh" && arg(0) == "issue" && arg(1) == "view":
		var n int
		fmt.Sscan(arg(2), &n)
		var cs []map[string]string
		for _, c := range f.comments[n] {
			cs = append(cs, map[string]string{"body": c})
		}
		j, _ := json.Marshal(map[string]any{"comments": cs})
		return string(j), nil
	case name == "gh" && arg(0) == "pr" && arg(1) == "list":
		var out []map[string]int
		for _, n := range f.prs {
			out = append(out, map[string]int{"number": n})
		}
		j, _ := json.Marshal(out)
		if out == nil {
			return "[]", nil
		}
		return string(j), nil
	case name == "git" && arg(0) == "rev-parse" && arg(1) == "HEAD^{tree}":
		return "newtree\n", nil
	case name == "git" && arg(0) == "rev-parse":
		return f.tree + "\n", nil
	case name == "git" && arg(0) == "fetch" && f.tree == "":
		return "", fmt.Errorf("no remote branch")
	case name == "git":
		if arg(0) == "push" || arg(0) == "commit" {
			f.writes = append(f.writes, line)
		}
		return "", nil
	}
	f.writes = append(f.writes, line)
	switch {
	case arg(0) == "issue" && arg(1) == "create":
		n := len(f.issues) + 1
		f.issues = append(f.issues, map[string]any{"number": n, "state": "open", "body": stdin})
		return fmt.Sprintf("https://github.test/issues/%d\n", n), nil
	case arg(0) == "issue" && arg(1) == "comment":
		var n int
		fmt.Sscan(arg(2), &n)
		f.comments[n] = append(f.comments[n], stdin)
	case arg(0) == "issue" && arg(1) == "edit":
		var n int
		fmt.Sscan(arg(2), &n)
		f.issue(n)["body"] = stdin
	case arg(0) == "issue" && (arg(1) == "close" || arg(1) == "reopen"):
		var n int
		fmt.Sscan(arg(2), &n)
		f.issue(n)["state"] = map[string]string{"close": "closed", "reopen": "open"}[arg(1)]
	case arg(0) == "pr" && arg(1) == "create":
		f.prs = append(f.prs, 7)
	case arg(0) == "pr" && arg(1) == "close":
		f.prs = nil
	}
	return "", nil
}

func (f *fakeGH) count(prefix string) int {
	n := 0
	for _, w := range f.writes {
		if strings.HasPrefix(w, prefix) {
			n++
		}
	}
	return n
}

func testGitHub(f *fakeGH) (*github, gitOps) {
	logf := func(string, ...any) {}
	return &github{issues: f, prs: f, repo: "o/r", log: logf}, gitOps{r: f, log: logf}
}

var testPlan = Plan{
	Bumps:   []Bump{{Item: itemRust, From: "1.100.1", To: "1.100.2"}},
	Files:   []string{toolchainFile},
	Reviews: []Review{{Item: itemMCPServer, Version: "1.34", Title: "MCP 1.34", Body: "notes"}},
}

func TestMarkerRoundTrip(t *testing.T) {
	k := key{"break", "ci", "dependabot/go_modules/x-1.2;evil=1 -->"}
	got, ok := parseMarker("body\n" + k.marker())
	if !ok || got.Kind != "break" || got.Item != "ci" || strings.ContainsAny(got.Version, "; ") {
		t.Errorf("marker %q parsed as %+v, %v", k.marker(), got, ok)
	}
	if again, _ := parseMarker(key{got.Kind, got.Item, got.Version}.marker()); again != got {
		t.Error("a parsed key must round-trip")
	}
}

func TestPublishPassOpensPRAndReviewOnce(t *testing.T) {
	f := newFakeGH()
	g, git := testGitHub(f)
	pass := SmokeResult{Passed: true, SonarQube: "s", Scanner: "c", MCPImage: "m"}
	if err := publish(g, git, testPlan, pass, nil, "run1"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh issue create") != 1 || f.count("git push --force origin HEAD:refs/heads/deps/upstream") != 1 ||
		f.count("gh pr create") != 1 || f.count("gh pr merge deps/upstream --auto --squash") != 1 {
		t.Fatalf("writes: %q", f.writes)
	}
	if !strings.Contains(f.writes[0], "--label upstream --label upstream-review --assignee BrainerVirus") {
		t.Errorf("issue create without labels or assignee: %s", f.writes[0])
	}
	// A second run with the same plan: the review exists, the remote branch
	// holds the same tree, the PR exists. Nothing is duplicated or re-pushed.
	f.tree = "newtree"
	f.writes = nil
	if err := publish(g, git, testPlan, pass, nil, "run2"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh issue create") != 0 || f.count("git push") != 0 || f.count("gh pr create") != 0 || f.count("gh pr edit 7") != 1 {
		t.Errorf("rerun writes: %q", f.writes)
	}
}

func TestPublishClosedReviewIsNeverReopened(t *testing.T) {
	f := newFakeGH()
	f.addIssue("closed", key{"review", itemMCPServer, "1.34"}, "MCP 1.34")
	g, git := testGitHub(f)
	if err := publish(g, git, Plan{Reviews: testPlan.Reviews}, SmokeResult{Passed: true}, nil, "run"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh issue create") != 0 || f.count("gh issue reopen") != 0 {
		t.Errorf("writes: %q", f.writes)
	}
}

func TestPublishSmokeFailureAndRecovery(t *testing.T) {
	f := newFakeGH()
	f.prs = []int{7}
	g, git := testGitHub(f)
	fail := SmokeResult{Error: "boom", SonarQube: "26.12", Scanner: "12.5", MCPImage: "latest"}
	if err := publish(g, git, testPlan, fail, nil, "run1"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh issue create --title Upstream smoke test fails") != 1 || f.count("gh pr close 7") != 1 ||
		f.count("git push") != 0 || f.count("gh pr merge") != 0 {
		t.Fatalf("failure writes: %q", f.writes)
	}
	breakNo := len(f.issues)

	// The same failure again, and a rerun of that run: one comment, no new issue.
	for _, run := range []string{"run2", "run2"} {
		if err := publish(g, git, testPlan, fail, nil, run); err != nil {
			t.Fatal(err)
		}
	}
	if f.count("gh issue create --title Upstream smoke") != 1 || len(f.comments[breakNo]) != 1 {
		t.Errorf("repeat failure: writes %q comments %q", f.writes, f.comments[breakNo])
	}

	// A pass closes it with one comment, then opens the PR.
	f.writes = nil
	pass := fail
	pass.Passed, pass.Error = true, ""
	if err := publish(g, git, testPlan, pass, nil, "run3"); err != nil {
		t.Fatal(err)
	}
	if f.issue(breakNo)["state"] != "closed" || len(f.comments[breakNo]) != 2 || f.count("gh pr create") != 1 {
		t.Errorf("recovery: state %v comments %d writes %q", f.issue(breakNo)["state"], len(f.comments[breakNo]), f.writes)
	}

	// The same pins break again later: the closed issue is reopened, not duplicated.
	if err := publish(g, git, testPlan, fail, nil, "run4"); err != nil {
		t.Fatal(err)
	}
	if f.issue(breakNo)["state"] != "open" || f.count("gh issue create --title Upstream smoke") != 0 {
		t.Errorf("regression: state %v writes %q", f.issue(breakNo)["state"], f.writes)
	}
}

func TestPublishNoBumpsClosesStalePR(t *testing.T) {
	f := newFakeGH()
	f.prs = []int{7}
	g, git := testGitHub(f)
	if err := publish(g, git, Plan{}, SmokeResult{Passed: true}, nil, "run"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh pr close 7") != 1 || f.count("git") != 0 {
		t.Errorf("writes: %q", f.writes)
	}
}

func TestPublishDryRunWritesNothing(t *testing.T) {
	f := newFakeGH()
	f.prs = []int{7}
	g, git := testGitHub(f)
	g.dryRun, git.dryRun = true, true
	var logged []string
	g.log = func(format string, a ...any) { logged = append(logged, fmt.Sprintf(format, a...)) }
	git.log = g.log
	for _, s := range []SmokeResult{{Passed: true}, {Error: "x"}} {
		if err := publish(g, git, testPlan, s, nil, "run"); err != nil {
			t.Fatal(err)
		}
	}
	if len(f.writes) != 0 {
		t.Errorf("dry run wrote: %q", f.writes)
	}
	if !strings.Contains(strings.Join(logged, "\n"), "would create PR") && !strings.Contains(strings.Join(logged, "\n"), "would update PR #7") {
		t.Errorf("dry run did not describe the PR: %q", logged)
	}
}

func TestCIResult(t *testing.T) {
	f := newFakeGH()
	g, _ := testGitHub(f)
	branch := "dependabot/go_modules/golang.org/x/term-0.49.0"
	if err := ciResult(g, "ci", branch, "failure", "u1"); err != nil {
		t.Fatal(err)
	}
	if err := ciResult(g, "ci", branch, "failure", "u2"); err != nil {
		t.Fatal(err)
	}
	if f.count("gh issue create --title ci fails on "+branch) != 1 || len(f.comments[1]) != 1 {
		t.Fatalf("writes %q comments %v", f.writes, f.comments)
	}
	// Other branches and conclusions are ignored.
	for _, c := range [][2]string{{"feat/x", "failure"}, {branch, "cancelled"}} {
		if err := ciResult(g, "ci", c[0], c[1], "u"); err != nil {
			t.Fatal(err)
		}
	}
	if len(f.issues) != 1 {
		t.Errorf("ignored runs opened issues: %v", f.issues)
	}
	// A pass on another branch leaves it open; a pass on its branch closes it.
	if err := ciResult(g, "ci", upstreamPR, "success", "u3"); err != nil {
		t.Fatal(err)
	}
	if f.issue(1)["state"] != "open" {
		t.Error("a pass on another branch closed the issue")
	}
	if err := ciResult(g, "ci", branch, "success", "u4"); err != nil {
		t.Fatal(err)
	}
	if f.issue(1)["state"] != "closed" || len(f.comments[1]) != 2 {
		t.Errorf("state %v comments %q", f.issue(1)["state"], f.comments[1])
	}
}

func TestCIResultOnMain(t *testing.T) {
	f := newFakeGH()
	g, _ := testGitHub(f)
	report := func(workflow, branch, conclusion, url string) {
		t.Helper()
		if err := ciResult(g, workflow, branch, conclusion, url); err != nil {
			t.Fatal(err)
		}
	}
	// A dependency branch may merge while vulnerabilities fails: no issue for it.
	report("vulnerabilities", "dependabot/cargo/zip-9.1.0", "failure", "u1")
	if len(f.issues) != 0 {
		t.Fatalf("a dependency branch opened an issue: %q", f.writes)
	}
	report("vulnerabilities", "main", "failure", "u2")
	report("vulnerabilities", "main", "failure", "u3")
	if f.count("gh issue create --title vulnerabilities fails on main") != 1 || len(f.issues) != 1 {
		t.Fatalf("want one issue: %q", f.writes)
	}
	report("ci", upstreamPR, "failure", "u4")
	report("ci", upstreamPR, "success", "u5")
	if f.issue(1)["state"] != "open" || f.issue(2)["state"] != "closed" {
		t.Errorf("a pass closes only its own issue: main %v, ci %v", f.issue(1)["state"], f.issue(2)["state"])
	}
	// Issues opened before the workflow was part of the key still match.
	if body := fmt.Sprint(f.issue(2)["body"]); !strings.Contains(body, "item=ci;version="+upstreamPR+" ") {
		t.Errorf("the marker of ci changed: %s", body)
	}
	report("vulnerabilities", "main", "success", "u6")
	if f.issue(1)["state"] != "closed" {
		t.Error("a pass on main left its issue open")
	}
}

func TestListIssuesError(t *testing.T) {
	f := newFakeGH()
	f.failCmd = "gh api"
	g, git := testGitHub(f)
	if err := publish(g, git, testPlan, SmokeResult{Passed: true}, nil, "run"); err == nil || len(f.writes) != 0 {
		t.Errorf("a failed issue listing must stop before any write: %v %q", err, f.writes)
	}
}
