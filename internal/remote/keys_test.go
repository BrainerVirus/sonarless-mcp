package remote

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// fakeProjects is a remote SonarQube that knows the given project keys
// (name = key unless names says otherwise), paged like the real API.
func fakeProjects(t *testing.T, keys []string, names map[string]string) *httptest.Server {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		switch r.URL.Path {
		case "/api/components/show":
			for _, k := range keys {
				if k == q.Get("component") {
					_ = json.NewEncoder(w).Encode(map[string]any{"component": map[string]string{"key": k}})
					return
				}
			}
			http.Error(w, `{"errors":[{"msg":"Component key not found"}]}`, http.StatusNotFound)
		case "/api/components/search":
			ps, _ := strconv.Atoi(q.Get("ps"))
			p, _ := strconv.Atoi(q.Get("p"))
			var page []sonar.ProjectRef
			for i := (p - 1) * ps; i < len(keys) && i < p*ps; i++ {
				n := names[keys[i]]
				if n == "" {
					n = keys[i]
				}
				page = append(page, sonar.ProjectRef{Key: keys[i], Name: n})
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"paging": map[string]int{"total": len(keys)}, "components": page})
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)
	return srv
}

func TestMatch(t *testing.T) {
	refs := []sonar.ProjectRef{
		{Key: "com.acme:billing-service", Name: "Billing Service"},
		{Key: "com.acme:billing-ui", Name: "Billing UI"},
		{Key: "com.acme:ledger", Name: "Ledger"},
		{Key: "app", Name: "App"},
	}
	cases := []struct {
		name, key, dir string
		strong, near   []string
	}{
		{"Given the directory name differs only in separators, then it is a strong match",
			"billing_service", "billing_service", []string{"com.acme:billing-service"}, nil},
		{"Given the project's display name equals the directory, then it is a strong match",
			"ledger", "ledger", []string{"com.acme:ledger"}, nil},
		{"Given a prefix shared by two projects, then neither is strong and both are suggested",
			"billing", "billing", nil, []string{"com.acme:billing-ui", "com.acme:billing-service"}},
		{"Given a short form like app, then it is only suggested, never a strong match",
			"app", "app", nil, []string{"app"}},
		{"Given an unrelated key, then nothing is suggested",
			"zz-weather", "zz-weather", nil, nil},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			strong, near := Match(refs, c.key, c.dir)
			if !reflect.DeepEqual(strong, c.strong) || !reflect.DeepEqual(near, c.near) {
				t.Errorf("strong %v near %v, want %v %v", strong, near, c.strong, c.near)
			}
		})
	}
}

func TestResolve(t *testing.T) {
	ctx := context.Background()
	srv := fakeProjects(t, []string{"com.acme:billing-service", "com.acme:billing-ui", "com.acme:ledger"}, nil)
	c := sonar.NewToken(srv.URL, "t")

	t.Run("Given the remote knows the detected key, then it is used as is", func(t *testing.T) {
		res, err := Resolve(ctx, c, "", "com.acme:ledger", "ledger")
		if err != nil || res.Key != "com.acme:ledger" || res.Found != FoundSame {
			t.Errorf("%+v %v", res, err)
		}
	})
	t.Run("Given a key from the directory name and one strong match, then the match is used and marked", func(t *testing.T) {
		res, err := Resolve(ctx, c, "", "billing-service", "billing-service")
		if err != nil || res.Key != "com.acme:billing-service" || res.Found != FoundMatched {
			t.Errorf("%+v %v", res, err)
		}
	})
	t.Run("Given an ambiguous key, then nothing is picked and the closest keys are listed", func(t *testing.T) {
		res, err := Resolve(ctx, c, "", "billing", "billing")
		if err != nil || res.Key != "" || !reflect.DeepEqual(res.Suggestions, []string{"com.acme:billing-ui", "com.acme:billing-service"}) {
			t.Errorf("%+v %v", res, err)
		}
	})
	t.Run("Given a saved mapping, then it wins over matching", func(t *testing.T) {
		res, err := Resolve(ctx, c, "com.acme:billing-ui", "billing-service", "billing-service")
		if err != nil || res.Key != "com.acme:billing-ui" || res.Found != FoundMapped {
			t.Errorf("%+v %v", res, err)
		}
	})
	t.Run("Given a saved mapping the remote lost, then it is reported and nothing is auto-picked", func(t *testing.T) {
		res, err := Resolve(ctx, c, "com.acme:gone", "billing-service", "billing-service")
		if err != nil || res.Key != "" || res.MappedMissing != "com.acme:gone" || len(res.Suggestions) == 0 {
			t.Errorf("%+v %v", res, err)
		}
	})
}

func TestProjectsPagesAndStopsAtTheBound(t *testing.T) {
	keys := make([]string, 1203)
	for i := range keys {
		keys[i] = "p" + strconv.Itoa(i)
	}
	c := sonar.NewToken(fakeProjects(t, keys, nil).URL, "t")
	all, truncated, err := c.Projects(context.Background(), 5000)
	if err != nil || len(all) != 1203 || truncated || all[1202].Key != "p1202" {
		t.Fatalf("got %d truncated=%v err=%v", len(all), truncated, err)
	}
	some, truncated, err := c.Projects(context.Background(), 600)
	if err != nil || len(some) != 600 || !truncated || some[599].Key != "p599" {
		t.Errorf("got %d truncated=%v err=%v", len(some), truncated, err)
	}
}

func TestSetProjectKeyPersistsAndSurvivesUpdate(t *testing.T) {
	cfg := testCfg(t)
	if _, err := Add(cfg, Remote{Name: "work", URL: "https://sonar.example.com"}, "tok"); err != nil {
		t.Fatal(err)
	}
	if err := SetProjectKey(cfg, "work", "billing", "com.acme:billing"); err != nil {
		t.Fatal(err)
	}
	// An update that doesn't mention the mapping (e.g. remote import) keeps it.
	if _, err := Add(cfg, Remote{Name: "work", URL: "https://sonar2.example.com"}, "tok2"); err != nil {
		t.Fatal(err)
	}
	r, _, _ := Get(cfg, "work")
	if r.ProjectKey("billing") != "com.acme:billing" || r.ProjectKey("other") != "other" {
		t.Errorf("projects = %v", r.Projects)
	}
	if err := SetProjectKey(cfg, "work", "billing", "billing"); err != nil {
		t.Fatal(err)
	}
	if r, _, _ := Get(cfg, "work"); len(r.Projects) != 0 {
		t.Errorf("mapping to itself kept: %v", r.Projects)
	}
	if err := SetProjectKey(cfg, "nope", "a", "b"); err == nil {
		t.Error("saved a key for an unknown remote")
	}
}

func TestSyncStamps(t *testing.T) {
	cfg := testCfg(t)
	if !LastSynced(cfg, "work", "billing").IsZero() {
		t.Fatal("synced before any sync")
	}
	at := time.Date(2026, 11, 2, 9, 0, 0, 0, time.UTC)
	if err := MarkSynced(cfg, "work", "billing", at); err != nil {
		t.Fatal(err)
	}
	if got := LastSynced(cfg, "work", "billing"); !got.Equal(at) {
		t.Errorf("got %v", got)
	}
	if !LastSynced(cfg, "work", "ledger").IsZero() || !LastSynced(cfg, "oss", "billing").IsZero() {
		t.Error("stamp leaked to another project or remote")
	}
}

// Given many failed calls and a key lookup at once, when they all need the
// remote's project list, then it is listed once, reused for ProjectsTTL and
// listed again after it.
func TestProjectListIsCachedPerRemoteAndSingleFlight(t *testing.T) {
	var searches atomic.Int32
	inner := fakeProjects(t, []string{"com.acme:billing-service", "com.acme:billing-ui", "com.acme:ledger"}, nil)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/api/components/search" {
			searches.Add(1)
			time.Sleep(50 * time.Millisecond) // long enough for every caller to arrive
		}
		proxy, _ := http.NewRequest(r.Method, inner.URL+r.URL.RequestURI(), nil)
		resp, err := http.DefaultClient.Do(proxy)
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadGateway)
			return
		}
		defer resp.Body.Close()
		w.WriteHeader(resp.StatusCode)
		_, _ = io.Copy(w, resp.Body)
	}))
	t.Cleanup(srv.Close)
	clock := time.Date(2026, 3, 1, 9, 0, 0, 0, time.UTC)
	orig := now
	now = func() time.Time { return clock }
	t.Cleanup(func() { now = orig })

	ctx := context.Background()
	var wg sync.WaitGroup
	for i := range 8 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			c := sonar.NewToken(srv.URL, "t") // a new client per call, like the shim
			if i == 0 {
				if _, err := Resolve(ctx, c, "", "billing", "billing"); err != nil {
					t.Error(err)
				}
				return
			}
			if s, err := Suggest(ctx, c, "com.acme:legder", ""); err != nil || len(s) == 0 || s[0] != "com.acme:ledger" {
				t.Errorf("%v %v", s, err)
			}
		}()
	}
	wg.Wait()
	if n := searches.Load(); n != 1 {
		t.Fatalf("listed %d times at once, want 1", n)
	}
	clock = clock.Add(ProjectsTTL - time.Second)
	_, _ = Suggest(ctx, sonar.NewToken(srv.URL, "t"), "x-unknown", "")
	if n := searches.Load(); n != 1 {
		t.Errorf("listed again within the TTL: %d", n)
	}
	clock = clock.Add(2 * time.Second)
	_, _ = Suggest(ctx, sonar.NewToken(srv.URL, "t"), "x-unknown", "")
	if n := searches.Load(); n != 2 {
		t.Errorf("not listed again after the TTL: %d", n)
	}
	ForgetProjects(sonar.NewToken(srv.URL, "t"))
	_, _ = Suggest(ctx, sonar.NewToken(srv.URL, "t"), "x-unknown", "")
	if n := searches.Load(); n != 3 {
		t.Errorf("not listed again after ForgetProjects: %d", n)
	}
}

// A remote can answer keys of any length; SonarQube's own keys stop at 400
// characters, so a longer one is never a close match and costs no
// allocation or quadratic work.
func TestSimilarityIgnoresKeysLongerThanSonarQubeAllows(t *testing.T) {
	long := "billing" + strings.Repeat("x", maxKeyLen) // just over the limit: fails fast without the guard
	if s := similarity("billing", long); s != 0 {
		t.Errorf("similarity with a %d-character key = %v, want 0", len(long), s)
	}
	if got := levenshtein(long, long+"x"); got != len(long)+1 {
		t.Errorf("levenshtein over the bound = %d, want the longer length %d", got, len(long)+1)
	}
	edge := strings.Repeat("a", maxKeyLen)
	if s := similarity(edge, edge[:maxKeyLen-1]+"b"); s < 0.99 {
		t.Errorf("a %d-character key no longer compares: %v", maxKeyLen, s)
	}
}
