package cli

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"strings"

	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// newCodeAnalyses is how many of the latest analyses sonarless_new_code lists.
const newCodeAnalyses = 10

// noVersion is the projectVersion SonarQube records when a scan sets none.
const noVersion = "not provided"

// newCode is a project's new code on one server: the setting in force, the
// baseline it resolves to and the latest analyses, whose versions explain a
// PREVIOUS_VERSION baseline.
type newCode struct {
	Type, Value  string
	Inherited    bool
	BaselineDate string
	Analyses     []analysis
	Total        int
}

type analysis struct {
	Date, Version string
	Events        []string
}

var errNoProject = errors.New("project not found")

// readNewCode reads the new code of key (on branch, "" for the main one).
// It returns errNoProject when the server doesn't know the key:
// api/new_code_periods/show answers the server default for any key.
func readNewCode(ctx context.Context, c *sonar.Client, key, branch string) (*newCode, error) {
	if ok, err := c.HasProject(ctx, key); err != nil {
		return nil, err
	} else if !ok {
		return nil, errNoProject
	}
	q := func(k string, kv ...string) url.Values {
		v := url.Values{k: {key}}
		if branch != "" {
			v.Set("branch", branch)
		}
		for i := 0; i+1 < len(kv); i += 2 {
			v.Set(kv[i], kv[i+1])
		}
		return v
	}
	var def struct {
		Type, Value string
		Inherited   bool
	}
	if err := c.Do(ctx, http.MethodGet, "/api/new_code_periods/show", q("project"), &def); err != nil {
		return nil, err
	}
	n := &newCode{Type: def.Type, Value: def.Value, Inherited: def.Inherited}
	var m struct {
		Period  *struct{ Date string }
		Periods []struct{ Date string }
	}
	// The baseline date; absent before the first analysis.
	if c.Do(ctx, http.MethodGet, "/api/measures/component", q("component", "metricKeys", "new_lines", "additionalFields", "period"), &m) == nil {
		switch {
		case m.Period != nil:
			n.BaselineDate = m.Period.Date
		case len(m.Periods) > 0:
			n.BaselineDate = m.Periods[0].Date
		}
	}
	var h struct {
		Paging   struct{ Total int }
		Analyses []struct {
			Date, ProjectVersion string
			Events               []struct{ Category, Name string }
		}
	}
	if err := c.Do(ctx, http.MethodGet, "/api/project_analyses/search", q("project", "ps", fmt.Sprint(newCodeAnalyses)), &h); err != nil {
		return nil, err
	}
	n.Total = h.Paging.Total
	for _, a := range h.Analyses {
		x := analysis{Date: a.Date, Version: a.ProjectVersion}
		for _, ev := range a.Events {
			x.Events = append(x.Events, ev.Category+" "+ev.Name)
		}
		n.Analyses = append(n.Analyses, x)
	}
	return n, nil
}

// unversioned reports a PREVIOUS_VERSION new code that never moves: no
// listed analysis set sonar.projectVersion, so new code is everything since
// the baseline (the first analysis), however old.
func (n *newCode) unversioned() bool {
	if n.Type != "PREVIOUS_VERSION" || len(n.Analyses) == 0 {
		return false
	}
	for _, a := range n.Analyses {
		if a.Version != "" && a.Version != noVersion {
			return false
		}
	}
	return true
}

func (n *newCode) definition() string {
	s := n.Type
	if n.Value != "" {
		s += " " + n.Value
	}
	if n.Inherited {
		s += " (inherited from the server's default)"
	}
	return s
}

// warning explains an unversioned baseline, "" otherwise.
func (n *newCode) warning() string {
	if !n.unversioned() {
		return ""
	}
	since := "the first analysis"
	if n.BaselineDate != "" {
		since += " (" + n.BaselineDate + ")"
	}
	which := "No analysis sets"
	if n.Total > len(n.Analyses) {
		which = fmt.Sprintf("None of the latest %d analyses sets", len(n.Analyses))
	}
	return fmt.Sprintf("%s sonar.projectVersion (all %q), so under PREVIOUS_VERSION new code is "+
		"everything since %s. New-code measures (new_coverage, new_duplicated_lines_density, the gate's "+
		"conditions on new code) then cover only the work since then; check the overall ones (coverage, "+
		"duplicated_lines_density) before planning against them. To move the baseline, set "+
		"sonar.projectVersion when scanning, or copy CI's definition with sonarless_remote_sync.", which, noVersion, since)
}

func (n *newCode) text(server, key, branch string) string {
	var b strings.Builder
	if branch == "" {
		branch = "main branch"
	}
	fmt.Fprintf(&b, "new code of %s on server %q (%s)\n", key, server, branch)
	fmt.Fprintf(&b, "definition: %s\n", n.definition())
	if n.BaselineDate != "" {
		fmt.Fprintf(&b, "measured since: %s\n", n.BaselineDate)
	} else {
		b.WriteString("measured since: no baseline yet (not analyzed)\n")
	}
	fmt.Fprintf(&b, "analyses: %d in total", n.Total)
	if len(n.Analyses) > 0 {
		b.WriteString(", newest first:")
	}
	b.WriteString("\n")
	for _, a := range n.Analyses {
		fmt.Fprintf(&b, "  %s version %q", a.Date, a.Version)
		if len(a.Events) > 0 {
			fmt.Fprintf(&b, " events: %s", strings.Join(a.Events, "; "))
		}
		b.WriteString("\n")
	}
	if w := n.warning(); w != "" {
		b.WriteString("warning: " + w + "\n")
	}
	return b.String()
}

// scanNewCodeLine is the new-code line of sonarless_scan's reply, ""
// when it can't be read.
func scanNewCodeLine(ctx context.Context, c *sonar.Client, key string) string {
	n, err := readNewCode(ctx, c, key, "")
	if err != nil {
		return ""
	}
	s := "New code: " + n.definition()
	if n.BaselineDate != "" {
		s += ", measured since " + n.BaselineDate
	}
	if w := n.warning(); w != "" {
		s += ".\n" + w
	}
	return s
}

func newCodeText(ctx context.Context, e *env, args map[string]any) (string, bool) {
	server, _ := args["server"].(string)
	key, _ := args["projectKey"].(string)
	branch, _ := args["branch"].(string)
	if server == "" {
		server = "local"
	}
	if server == "local" {
		if key == "" {
			key = e.project.Key
		}
		if err := e.server.Ensure(ctx); err != nil {
			return "Local SonarQube didn't start: " + err.Error(), true
		}
		n, err := readNewCode(ctx, e.server.Admin(), key, branch)
		if errors.Is(err, errNoProject) {
			return fmt.Sprintf("project %q is not on the local server yet; run sonarless_scan first.", key), true
		}
		if err != nil {
			return "Reading the new code failed: " + err.Error(), true
		}
		return n.text(server, key, branch), false
	}
	r, exists, err := remote.Get(e.cfg, server)
	if err != nil || !exists {
		return fmt.Sprintf("No server %q: use \"local\" or a remote's name.", server), true
	}
	token, err := remote.Token(e.cfg, r.Name)
	if err != nil {
		return err.Error(), true
	}
	if key == "" {
		key = r.ProjectKey(e.project.Key)
	}
	if branch == "" {
		branch = r.Branch
	}
	c := sonar.NewToken(r.URL, token)
	n, err := readNewCode(ctx, c, key, branch)
	if errors.Is(err, errNoProject) {
		sugg, _ := remote.Suggest(ctx, c, key, dirName(e.project.Root))
		return remote.NotFound(r.Name, key, remote.Resolution{Suggestions: sugg}) + ". Pass the right one as projectKey.", true
	}
	if err != nil {
		return fmt.Sprintf("Reading the new code on %s failed: %v", r.Name, err), true
	}
	return n.text(r.Name, key, branch), false
}

func dirName(root string) string {
	if root == "" {
		return ""
	}
	return root[strings.LastIndexAny(root, `/\`)+1:]
}
