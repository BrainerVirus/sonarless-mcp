package cli

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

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

	t.Run("Given the detected key is unknown there and one project matches strongly, then nothing is synced and the confirming command is named", func(t *testing.T) {
		cfg, r := remoteCfg(t, srv.URL)
		key, _, err := remoteProject(ctx, cfg, r, c, dirProject("billing-service"), "", "fix")
		if err == nil || key != "" || !strings.Contains(err.Error(), `only close match "com.acme:billing-service"`) ||
			!strings.Contains(err.Error(), "`sonarless-mcp remote sync work --key com.acme:billing-service`") {
			t.Errorf("key %q err %v", key, err)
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

// Given a single strong match on the remote and no saved key, when the CLI
// or the agent tool syncs, then nothing is applied (the local server is never
// reached), the CLI exits 1 and both name the command that confirms the key.
func TestSyncNeverAppliesAnAutoPickedKey(t *testing.T) {
	srv := fakeRemote(t, "com.acme:billing-service", "com.acme:ledger")
	closed := httptest.NewServer(http.NotFoundHandler())
	closed.Close()
	// Never the real local server or Docker, even if the guard under test breaks.
	t.Setenv(config.ServerPort, closed.URL[strings.LastIndex(closed.URL, ":")+1:])
	t.Setenv(config.Instance, "sltest-autopick")
	t.Setenv("PATH", t.TempDir()) // no docker
	t.Setenv(config.AutoUpdate, "false")
	cfg, _ := remoteCfg(t, srv.URL)
	dir := filepath.Join(t.TempDir(), "billing-service")
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	want := "`sonarless-mcp remote sync work --key com.acme:billing-service`"

	root := newRootCommand(context.Background())
	root.SetArgs([]string{"remote", "sync", "work", dir})
	root.SetOut(io.Discard)
	root.SetErr(io.Discard)
	_, err := root.ExecuteC()
	if exitCode(err) != 1 || err == nil || !strings.Contains(err.Error(), want) {
		t.Errorf("CLI: exit %d err %v", exitCode(err), err)
	}

	e := &env{cfg: cfg, server: &sonar.Server{Cfg: cfg}, project: &project.Project{Root: dir, Key: "billing-service", KeySource: "directory name"}}
	text, isErr := syncText(context.Background(), e, map[string]any{"remote": "work"})
	if !isErr || !strings.Contains(text, want) || strings.Contains(text, "Synced") {
		t.Errorf("tool: isError=%v %q", isErr, text)
	}
	if remote.LastSynced(cfg, "work", "billing-service") != (time.Time{}) {
		t.Error("an unconfirmed sync was recorded")
	}
}
