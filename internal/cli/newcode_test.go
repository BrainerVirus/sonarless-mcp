package cli

import (
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// fakeNewCodeServer is a SonarQube that knows project "billing", with the
// given new code definition and analysis versions (newest first). branches
// records the branch of each new-code request.
func fakeNewCodeServer(t *testing.T, definition string, versions ...string) (*httptest.Server, *[]string) {
	t.Helper()
	var branches []string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		if k := q.Get("component") + q.Get("project"); k != "billing" && r.URL.Path != "/api/components/search" {
			http.Error(w, `{"errors":[{"msg":"not found"}]}`, http.StatusNotFound)
			return
		}
		switch r.URL.Path {
		case "/api/components/show":
			_, _ = io.WriteString(w, `{"component":{"key":"billing"}}`)
		case "/api/components/search":
			_, _ = io.WriteString(w, `{"paging":{"total":2},"components":[{"key":"billing","name":"billing"},{"key":"ledger","name":"ledger"}]}`)
		case "/api/new_code_periods/show":
			branches = append(branches, q.Get("branch"))
			_, _ = io.WriteString(w, definition)
		case "/api/measures/component":
			if q.Get("additionalFields") != "period" {
				t.Errorf("measures without the period: %s", r.URL.RawQuery)
			}
			_, _ = io.WriteString(w, `{"component":{"key":"billing","measures":[]},"period":{"index":1,"mode":"PREVIOUS_VERSION","date":"2026-12-09T18:31:15+0000"}}`)
		case "/api/project_analyses/search":
			var as []string
			for i, v := range versions {
				ev := ""
				if i == len(versions)-1 {
					ev = `{"category":"VERSION","name":"` + v + `"}`
				}
				as = append(as, `{"date":"2026-12-1`+string(rune('9'-i))+`T10:00:00+0000","projectVersion":"`+v+`","events":[`+ev+`]}`)
			}
			_, _ = io.WriteString(w, `{"paging":{"total":`+string(rune('0'+len(versions)))+`},"analyses":[`+strings.Join(as, ",")+`]}`)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)
	return srv, &branches
}

func TestNewCode(t *testing.T) {
	ctx := context.Background()
	inherited := `{"projectKey":"billing","type":"PREVIOUS_VERSION","inherited":true}`

	t.Run("Given PREVIOUS_VERSION and no analysis sets a version, then the definition, baseline and analyses are listed with a warning", func(t *testing.T) {
		srv, _ := fakeNewCodeServer(t, inherited, "not provided", "not provided", "not provided")
		n, err := readNewCode(ctx, sonar.NewToken(srv.URL, "t"), "billing", "")
		if err != nil {
			t.Fatal(err)
		}
		got := n.text("local", "billing", "")
		for _, want := range []string{
			`new code of billing on server "local" (main branch)`,
			"definition: PREVIOUS_VERSION (inherited from the server's default)",
			"measured since: 2026-12-09T18:31:15+0000",
			"analyses: 3 in total, newest first:",
			`2026-12-19T10:00:00+0000 version "not provided"`,
			"events: VERSION not provided",
			"warning: No analysis sets sonar.projectVersion",
			"everything since the first analysis (2026-12-09T18:31:15+0000)",
		} {
			if !strings.Contains(got, want) {
				t.Errorf("missing %q in:\n%s", want, got)
			}
		}
	})

	t.Run("Given more analyses than listed, then the warning speaks only of the listed ones", func(t *testing.T) {
		n := &newCode{Type: "PREVIOUS_VERSION", Total: 25, Analyses: []analysis{{Version: noVersion}, {Version: noVersion}}}
		if w := n.warning(); !strings.HasPrefix(w, "None of the latest 2 analyses sets sonar.projectVersion") {
			t.Errorf("got %q", w)
		}
	})

	t.Run("Given analyses with versions, then there is no warning", func(t *testing.T) {
		srv, _ := fakeNewCodeServer(t, inherited, "1.2.0", "1.1.0")
		n, err := readNewCode(ctx, sonar.NewToken(srv.URL, "t"), "billing", "")
		if err != nil {
			t.Fatal(err)
		}
		if got := n.text("local", "billing", ""); strings.Contains(got, "warning") {
			t.Errorf("unexpected warning:\n%s", got)
		}
	})

	t.Run("Given a day-based definition set on the project, then its value is shown and nothing is inherited", func(t *testing.T) {
		srv, _ := fakeNewCodeServer(t, `{"type":"NUMBER_OF_DAYS","value":"30","inherited":false}`, "not provided")
		n, err := readNewCode(ctx, sonar.NewToken(srv.URL, "t"), "billing", "")
		if err != nil {
			t.Fatal(err)
		}
		if got := n.text("local", "billing", ""); !strings.Contains(got, "definition: NUMBER_OF_DAYS 30\n") || strings.Contains(got, "warning") {
			t.Errorf("got:\n%s", got)
		}
	})

	t.Run("Given an unknown key, then it says so instead of the server's default definition", func(t *testing.T) {
		srv, _ := fakeNewCodeServer(t, inherited)
		if _, err := readNewCode(ctx, sonar.NewToken(srv.URL, "t"), "nope", ""); err != errNoProject {
			t.Errorf("err %v", err)
		}
	})

	t.Run("Given a scan, then its reply says where new code starts and warns when it never moves", func(t *testing.T) {
		srv, _ := fakeNewCodeServer(t, inherited, "not provided")
		got := scanNewCodeLine(ctx, sonar.NewToken(srv.URL, "t"), "billing")
		if !strings.HasPrefix(got, "New code: PREVIOUS_VERSION (inherited from the server's default), measured since 2026-12-09T18:31:15+0000.\n") ||
			!strings.Contains(got, "sonar.projectVersion") {
			t.Errorf("got %q", got)
		}
		if got := scanNewCodeLine(ctx, sonar.NewToken(srv.URL, "t"), "nope"); got != "" {
			t.Errorf("unknown project: %q", got)
		}
	})
}

func TestNewCodeToolOnARemote(t *testing.T) {
	ctx := context.Background()
	srv, branches := fakeNewCodeServer(t, `{"type":"REFERENCE_BRANCH","value":"main","inherited":false}`, "2.0")
	t.Setenv("SONARLESS_HOME", t.TempDir())
	cfg, _, err := config.Load("")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := remote.Add(cfg, remote.Remote{Name: "work", URL: srv.URL, Branch: "develop"}, "squ_0123456789abcdef"); err != nil {
		t.Fatal(err)
	}

	t.Run("Given the workspace's project, then it is read on the remote's default branch", func(t *testing.T) {
		e := &env{cfg: cfg, project: &project.Project{Root: "/src/billing", Key: "billing"}}
		got, isErr := newCodeText(ctx, e, map[string]any{"server": "work"})
		if isErr || !strings.Contains(got, `new code of billing on server "work" (develop)`) || !strings.Contains(got, "definition: REFERENCE_BRANCH main") {
			t.Errorf("isErr=%v\n%s", isErr, got)
		}
		if b := *branches; len(b) == 0 || b[len(b)-1] != "develop" {
			t.Errorf("branches %q", b)
		}
	})

	t.Run("Given a key the remote doesn't know, then the reply names the closest keys there", func(t *testing.T) {
		e := &env{cfg: cfg, project: &project.Project{Root: "/src/billing", Key: "billing"}}
		got, isErr := newCodeText(ctx, e, map[string]any{"server": "work", "projectKey": "biling"})
		if !isErr || !strings.Contains(got, `project "biling" is not on server "work"; closest keys there: billing`) {
			t.Errorf("isErr=%v %q", isErr, got)
		}
	})

	t.Run("Given an unknown server name, then it fails with the valid names", func(t *testing.T) {
		e := &env{cfg: cfg, project: &project.Project{Key: "billing"}}
		if got, isErr := newCodeText(ctx, e, map[string]any{"server": "ci"}); !isErr || !strings.Contains(got, `No server "ci"`) {
			t.Errorf("isErr=%v %q", isErr, got)
		}
	})
}
