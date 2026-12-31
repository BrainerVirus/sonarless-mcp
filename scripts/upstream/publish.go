package main

import (
	"errors"
	"fmt"
	"strings"
)

// gitOps commits the applied bumps on deps/upstream and force-pushes them.
type gitOps struct {
	r      runner
	dryRun bool
	log    func(format string, a ...any)
}

func (g gitOps) git(args ...string) (string, error) {
	out, err := g.r.run("", "git", args...)
	return strings.TrimSpace(out), err
}

// push commits files on deps/upstream (from the current HEAD) and
// force-pushes it, unless the remote branch already holds the same tree:
// a rerun with nothing new must not restart CI or reset auto-merge.
// It reports whether it pushed.
func (g gitOps) push(subject string, files []string) (bool, error) {
	if g.dryRun {
		g.log("would commit %q on %s (%s) and force-push it", subject, upstreamPR, strings.Join(files, ", "))
		return true, nil
	}
	steps := [][]string{
		{"config", "user.name", "github-actions[bot]"},
		{"config", "user.email", "41898282+github-actions[bot]@users.noreply.github.com"},
		{"checkout", "-B", upstreamPR},
		append([]string{"add", "--"}, files...),
		{"commit", "-m", subject},
	}
	for _, s := range steps {
		if _, err := g.git(s...); err != nil {
			return false, err
		}
	}
	tree, err := g.git("rev-parse", "HEAD^{tree}")
	if err != nil {
		return false, err
	}
	if _, err := g.git("fetch", "--quiet", "origin", upstreamPR); err == nil {
		if remote, err := g.git("rev-parse", "FETCH_HEAD^{tree}"); err == nil && remote == tree {
			g.log("%s already holds these bumps; not pushing", upstreamPR)
			return false, nil
		}
	}
	if _, err := g.git("push", "--force", "origin", "HEAD:refs/heads/"+upstreamPR); err != nil {
		return false, err
	}
	g.log("pushed %s: %s", upstreamPR, subject)
	return true, nil
}

// smokeKey is the break issue of a smoke failure: one per set of pins tried,
// so a failure of a new candidate does not hide behind an older one.
func smokeKey(s SmokeResult) key {
	return key{"break", "smoke", fmt.Sprintf("sonarqube:%s,scanner:%s,mcp:%s", s.SonarQube, s.Scanner, s.MCPImage)}
}

func prBody(p Plan) string {
	var b strings.Builder
	b.WriteString("Compatible upstream bumps found by the daily `upstream` workflow; the live smoke test passed with them.\n\n")
	b.WriteString("| Upstream | From | To |\n|---|---|---|\n")
	for _, x := range p.Bumps {
		fmt.Fprintf(&b, "| %s | `%s` | `%s` |\n", x.Item, x.From, x.To)
	}
	b.WriteString("\nAuto-merges (squash) when CI is green; semantic-release then cuts a patch release. See docs/automation.md.\n")
	return b.String()
}

// publish acts on a plan, a smoke result and the tool drift capture (nil
// when none was asked for): review notices, the tool drift issue, the break
// issue of a failed smoke, and the deps/upstream PR of a passed one.
func publish(g *github, git gitOps, p Plan, s SmokeResult, drift *DriftReport, runURL string) error {
	all, err := g.listIssues()
	if err != nil {
		return err
	}
	var errs []error
	for _, r := range p.Reviews {
		errs = append(errs, g.noticeReview(all, r))
	}
	errs = append(errs, g.reportDrift(all, drift, runURL))

	if !s.Passed {
		k := smokeKey(s)
		title := fmt.Sprintf("Upstream smoke test fails (SonarQube %s, scanner %s)", s.SonarQube, s.Scanner)
		body := fmt.Sprintf("The live smoke test (`go run ./scripts/upstream smoke`) failed.\n\n"+
			"- SonarQube: `%s`\n- scanner: `%s`\n- MCP image: `%s`\n- run: %s\n\nError:\n\n```\n%s\n```\n\n"+
			"No upstream PR is opened while this fails. The issue closes itself when a later run passes.\n",
			s.SonarQube, s.Scanner, s.MCPImage, runURL, s.Error)
		errs = append(errs, g.reportBreak(all, k, title, body, runURL))
		errs = append(errs, g.closePR("Closing: the smoke test failed with these pins ("+runURL+"). The upstream break issue tracks it."))
		return errors.Join(errs...)
	}

	errs = append(errs, g.resolveBreaks(all, func(k key) bool { return k.Item == "smoke" },
		fmt.Sprintf("The smoke test passed (%s) with SonarQube `%s`, scanner `%s`, MCP image `%s`. Closing.",
			runURL, s.SonarQube, s.Scanner, s.MCPImage), runURL))

	if len(p.Bumps) == 0 {
		errs = append(errs, g.closePR("Closing: no compatible upstream bump is pending any more ("+runURL+")."))
		return errors.Join(errs...)
	}
	subject := commitSubject(p.Bumps)
	if _, err := git.push(subject, p.Files); err != nil {
		return errors.Join(append(errs, err)...)
	}
	errs = append(errs, g.upsertPR(subject, prBody(p)))
	return errors.Join(errs...)
}

// watched says whether a workflow's results on branch are tracked: ci on the
// branches whose PRs merge themselves, vulnerabilities on main. It is not a
// required check, so a branch can merge while it fails and never run it again,
// which would leave the branch's issue open.
func watched(workflow, branch string) bool {
	switch workflow {
	case "ci":
		return strings.HasPrefix(branch, "dependabot/") || branch == upstreamPR
	case "vulnerabilities":
		return branch == "main"
	}
	return false
}

// ciResult tracks a watched workflow: a failure upserts one break issue per
// workflow and branch, a later success closes it.
func ciResult(g *github, workflow, branch, conclusion, runURL string) error {
	if !watched(workflow, branch) {
		g.log("ignoring %q on branch %q", workflow, branch)
		return nil
	}
	if conclusion != "failure" && conclusion != "success" {
		g.log("ignoring conclusion %q", conclusion)
		return nil
	}
	all, err := g.listIssues()
	if err != nil {
		return err
	}
	k := key{"break", workflow, branch}
	if conclusion == "success" {
		return g.resolveBreaks(all, func(x key) bool { return x == k },
			"`"+workflow+"` passed on `"+branch+"`: "+runURL+". Closing.", runURL)
	}
	what := "Its auto-merge waits until CI is green. Fix the branch, or close its PR."
	if branch == "main" {
		what = "main is red: fix it there."
	}
	body := fmt.Sprintf("The `%s` workflow failed on `%s`: %s\n\n%s This issue closes itself when the workflow passes there again.\n",
		workflow, branch, runURL, what)
	return g.reportBreak(all, k, workflow+" fails on "+branch, body, runURL)
}
