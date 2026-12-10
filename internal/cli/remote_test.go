package cli

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

func TestValidToken(t *testing.T) {
	for _, bad := range []string{"", "   ", "work", "abc def ghi jkl mno", "squ_abcdef\x03ghijklmnop", "short-token", "sqa_0123456789abcdef0123456789abcdef01234567", "sqp_0123456789abcdef0123456789abcdef01234567"} {
		if _, err := validToken(bad); err == nil {
			t.Errorf("accepted %q", bad)
		}
	}
	if got, err := validToken("  squ_0123456789abcdef0123456789abcdef01234567\n"); err != nil || got != "squ_0123456789abcdef0123456789abcdef01234567" {
		t.Errorf("rejected a real-looking token: %q %v", got, err)
	}
}

// fakeRemote is a remote SonarQube that knows these project keys.
func fakeRemote(t *testing.T, keys ...string) *httptest.Server {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/api/components/show":
			if slices.Contains(keys, r.URL.Query().Get("component")) {
				_, _ = io.WriteString(w, `{"component":{}}`)
				return
			}
			http.Error(w, `{"errors":[{"msg":"not found"}]}`, http.StatusNotFound)
		case "/api/components/search":
			var refs []sonar.ProjectRef
			for _, k := range keys {
				refs = append(refs, sonar.ProjectRef{Key: k, Name: k})
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"paging": map[string]int{"total": len(keys)}, "components": refs})
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)
	return srv
}

func remoteCfg(t *testing.T, url string) (*config.Config, remote.Remote) {
	t.Helper()
	t.Setenv("SONARLESS_HOME", t.TempDir())
	cfg, _, err := config.Load("")
	if err != nil {
		t.Fatal(err)
	}
	r, err := remote.Add(cfg, remote.Remote{Name: "work", URL: url}, "squ_0123456789abcdef")
	if err != nil {
		t.Fatal(err)
	}
	return cfg, r
}

func TestRemoteProjectKey(t *testing.T) {
	ctx := context.Background()
	srv := fakeRemote(t, "com.acme:billing-service", "com.acme:billing-ui", "com.acme:ledger")
	c := sonar.NewToken(srv.URL, "t")
	dirProject := func(dir string) *project.Project {
		return &project.Project{Root: filepath.Join(t.TempDir(), dir), Key: dir, KeySource: "directory name"}
	}

	t.Run("Given the detected key is unknown there and one project matches strongly, then it is used with a note", func(t *testing.T) {
		cfg, r := remoteCfg(t, srv.URL)
		key, note, err := remoteProject(ctx, cfg, r, c, dirProject("billing-service"), "", "fix")
		if err != nil || key != "com.acme:billing-service" || !strings.Contains(note, "only close match") {
			t.Errorf("key %q note %q err %v", key, note, err)
		}
		if r, _, _ := remote.Get(cfg, "work"); len(r.Projects) != 0 {
			t.Errorf("an automatic match was saved: %v", r.Projects)
		}
	})
	t.Run("Given an ambiguous key, then it fails listing the closest keys and picks none", func(t *testing.T) {
		cfg, r := remoteCfg(t, srv.URL)
		key, _, err := remoteProject(ctx, cfg, r, c, dirProject("billing"), "", "pass --key")
		if err == nil || key != "" || !strings.Contains(err.Error(), "closest keys there: com.acme:billing-ui, com.acme:billing-service; pass --key") {
			t.Errorf("key %q err %v", key, err)
		}
	})
	t.Run("Given --key, then it is saved and used by the next sync without --key", func(t *testing.T) {
		cfg, r := remoteCfg(t, srv.URL)
		p := dirProject("billing")
		key, note, err := remoteProject(ctx, cfg, r, c, p, "com.acme:billing-ui", "fix")
		if err != nil || key != "com.acme:billing-ui" || !strings.Contains(note, "Saved") {
			t.Fatalf("key %q note %q err %v", key, note, err)
		}
		r, _, _ = remote.Get(cfg, "work")
		key, note, err = remoteProject(ctx, cfg, r, c, p, "", "fix")
		if err != nil || key != "com.acme:billing-ui" || note != "" {
			t.Errorf("next time: key %q note %q err %v", key, note, err)
		}
	})
	t.Run("Given a --key the remote doesn't know, then nothing is saved and close keys are listed", func(t *testing.T) {
		cfg, r := remoteCfg(t, srv.URL)
		_, _, err := remoteProject(ctx, cfg, r, c, dirProject("billing"), "com.acme:legder", "fix")
		if err == nil || !strings.Contains(err.Error(), `"com.acme:legder" is not on server "work"; closest keys there: com.acme:ledger`) {
			t.Errorf("err %v", err)
		}
		if r, _, _ := remote.Get(cfg, "work"); len(r.Projects) != 0 {
			t.Errorf("saved an unknown key: %v", r.Projects)
		}
	})
}

func TestProjectToolChecksARemoteUnderItsSavedKey(t *testing.T) {
	srv := fakeRemote(t, "com.acme:billing-ui")
	closed := httptest.NewServer(http.NotFoundHandler())
	closed.Close()
	t.Setenv(config.ServerPort, strings.TrimPrefix(closed.URL[strings.LastIndex(closed.URL, ":"):], ":")) // never the real local server
	cfg, _ := remoteCfg(t, srv.URL)
	if err := remote.SetProjectKey(cfg, "work", "billing", "com.acme:billing-ui"); err != nil {
		t.Fatal(err)
	}
	e := &env{cfg: cfg, server: &sonar.Server{Cfg: cfg}, project: &project.Project{Key: "billing", KeySource: "directory name"}}
	if got := projectText(context.Background(), e); !strings.Contains(got, `remote work: has it (as "com.acme:billing-ui"`) {
		t.Errorf("got:\n%s", got)
	}
}
