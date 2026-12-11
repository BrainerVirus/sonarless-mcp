package update_test

import (
	"context"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/update"
	"github.com/BrainerVirus/sonarless-mcp/internal/update/updatetest"
)

// fakeToken is an invented token; no real one appears in the tests.
const fakeToken = "gho_FAKEtokenFORtests0000000000000000"

var reset = time.Date(2026, 11, 21, 12, 47, 0, 0, time.UTC)

func TestResolveTokenPrecedence(t *testing.T) {
	gh := func(token string, called *bool) func(context.Context) string {
		return func(context.Context) string { *called = true; return token }
	}
	for _, tc := range []struct {
		name     string
		env      map[string]string
		gh       string
		want     string
		wantAskG bool
	}{
		{"given GH_TOKEN and GITHUB_TOKEN, GH_TOKEN wins", map[string]string{"GH_TOKEN": "gh-env", "GITHUB_TOKEN": "github-env"}, "gh-cli", "gh-env", false},
		{"given only GITHUB_TOKEN, it is used", map[string]string{"GITHUB_TOKEN": "github-env"}, "gh-cli", "github-env", false},
		{"given no variable, the gh CLI's token is used", map[string]string{"GH_TOKEN": "  "}, "gh-cli", "gh-cli", true},
		{"given nothing at all, there is no token", nil, "", "", true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var asked bool
			got := update.ResolveToken(context.Background(), func(k string) string { return tc.env[k] }, gh(tc.gh, &asked))
			if got != tc.want || asked != tc.wantAskG {
				t.Errorf("token = %q (gh asked: %v), want %q (gh asked: %v)", got, asked, tc.want, tc.wantAskG)
			}
		})
	}
}

// fakeGH puts a gh on PATH that runs script (sh) for `gh auth token
// --hostname github.com` and fails for anything else.
func fakeGH(t *testing.T, script string) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("the fake gh is a shell script")
	}
	dir := t.TempDir()
	body := "#!/bin/sh\n[ \"$*\" = \"auth token --hostname github.com\" ] || exit 2\n" + script + "\n"
	if err := os.WriteFile(filepath.Join(dir, "gh"), []byte(body), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
}

func TestGHToken(t *testing.T) {
	t.Run("given gh logged in, it returns its token", func(t *testing.T) {
		fakeGH(t, "echo "+fakeToken)
		if got := update.GHToken(context.Background()); got != fakeToken {
			t.Errorf("token = %q", got)
		}
	})
	t.Run("given gh logged out, there is no token", func(t *testing.T) {
		fakeGH(t, "echo 'no oauth token found' >&2; exit 1")
		if got := update.GHToken(context.Background()); got != "" {
			t.Errorf("token = %q", got)
		}
	})
	t.Run("given gh too slow, it gives up within about a second", func(t *testing.T) {
		fakeGH(t, "exec sleep 10")
		start := time.Now()
		if got := update.GHToken(context.Background()); got != "" {
			t.Errorf("token = %q", got)
		}
		if d := time.Since(start); d > 3*time.Second {
			t.Errorf("waited %v", d)
		}
	})
	t.Run("given no gh on PATH, there is no token", func(t *testing.T) {
		t.Setenv("PATH", t.TempDir())
		if got := update.GHToken(context.Background()); got != "" {
			t.Errorf("token = %q", got)
		}
	})
}

// headerLog records the Authorization header of each request by path.
type headerLog struct {
	mu   sync.Mutex
	auth map[string][]string
}

func (h *headerLog) record(r *http.Request) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.auth == nil {
		h.auth = map[string][]string{}
	}
	h.auth[r.URL.Path] = append(h.auth[r.URL.Path], r.Header.Get("Authorization"))
}

func (h *headerLog) get() map[string][]string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.auth
}

func TestTokenGoesOnlyToTheAPI(t *testing.T) {
	fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
	fx.u.Token = func(context.Context) string { return fakeToken }
	var api, objects headerLog
	// The object storage is another host, as GitHub's redirect from
	// api.github.com to objects.githubusercontent.com is.
	store := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		objects.record(r)
		fx.srv.Config.Handler.ServeHTTP(w, r)
	}))
	t.Cleanup(store.Close)
	fx.srv.SetObjectsURL(store.URL)
	archive := updatetest.DownloadPath("v1.1.0", update.ArchiveName("linux", "amd64"))
	fx.srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
		api.record(r)
		if r.URL.Path == archive {
			w.WriteHeader(http.StatusBadGateway) // force the asset API path
			return true
		}
		return false
	})
	res, err := fx.u.Upgrade(context.Background(), "", false)
	if err != nil || !res.Updated {
		t.Fatalf("res = %+v, err = %v", res, err)
	}
	var sawAPI bool
	for path, auths := range api.get() {
		for _, a := range auths {
			switch {
			case strings.HasPrefix(path, "/repos/"):
				sawAPI = true
				if a != "Bearer "+fakeToken {
					t.Errorf("API request %s: Authorization %q", path, a)
				}
			case a != "":
				t.Errorf("download %s carried the token", path)
			}
		}
	}
	if !sawAPI {
		t.Error("no API request")
	}
	got := objects.get()
	if len(got) == 0 {
		t.Fatal("the asset API did not redirect to the object storage")
	}
	for path, auths := range got {
		for _, a := range auths {
			if a != "" {
				t.Errorf("the object storage got the token on %s", path)
			}
		}
	}
}

func TestNoTokenNoAuthorization(t *testing.T) {
	fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
	fx.u.Token = func(context.Context) string { return "" }
	var log headerLog
	fx.srv.Handle(func(_ http.ResponseWriter, r *http.Request) bool { log.record(r); return false })
	if _, err := fx.u.Upgrade(context.Background(), "", false); err != nil {
		t.Fatal(err)
	}
	for path, auths := range log.get() {
		for _, a := range auths {
			if a != "" {
				t.Errorf("%s: Authorization %q", path, a)
			}
		}
	}
}

func TestRateLimitedUpgradeUsesTheReleasesPage(t *testing.T) {
	t.Run("given the API rate-limited, it finds the latest release on github.com and installs it verified", func(t *testing.T) {
		fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.0.0"}, &updatetest.Release{Version: "1.1.0"})
		fx.srv.Handle(updatetest.RateLimited(reset))
		res, err := fx.u.Upgrade(context.Background(), "", false)
		if err != nil || !res.Updated || res.Latest != "1.1.0" {
			t.Fatalf("res = %+v, err = %v", res, err)
		}
		if got := fx.installed(t); !strings.Contains(got, "1.1.0 linux/amd64") {
			t.Errorf("binary = %q", got)
		}
		reqs := fx.srv.Requests()
		for _, want := range []string{
			updatetest.LatestPagePath,
			updatetest.WebDownloadPath("v1.1.0", update.ChecksumsName),
			updatetest.WebDownloadPath("v1.1.0", update.BundleName),
			updatetest.WebDownloadPath("v1.1.0", update.ArchiveName("linux", "amd64")),
		} {
			if !slices.Contains(reqs, want) {
				t.Errorf("no request for %s in %v", want, reqs)
			}
		}
		if slices.Contains(reqs, "/"+update.Repo+"/releases/tag/v1.1.0") {
			t.Error("downloaded the release page's HTML")
		}
	})

	for _, tc := range []struct {
		name string
		rel  updatetest.Release
		want string
	}{
		{"given a bad signature, the fallback refuses it", updatetest.Release{SignOther: true}, "signature verification failed"},
		{"given a wrong checksum, the fallback refuses it", updatetest.Release{WrongChecksums: true}, "checksum mismatch"},
		{"given no signature, the fallback refuses it", updatetest.Release{Unsigned: true}, "must be signed"},
		{"given a binary that fails its smoke test, the fallback refuses it",
			updatetest.Release{Binary: func(string) []byte { return []byte("sonarless-mcp version 0.0.1") }}, "does not name 1.1.0"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			rel := tc.rel
			rel.Version = "1.1.0"
			fx := newFixture(t, "1.0.0", &rel)
			fx.srv.Handle(updatetest.RateLimited(reset))
			_, err := fx.u.Upgrade(context.Background(), "", false)
			if !errors.Is(err, update.ErrRefused) || !strings.Contains(err.Error(), tc.want) {
				t.Fatalf("err = %v", err)
			}
			fx.assertUnchanged(t, "1.0.0")
		})
	}

	t.Run("given --version, it installs that release from github.com", func(t *testing.T) {
		fx := newFixture(t, "1.1.0", &updatetest.Release{Version: "1.0.0"}, &updatetest.Release{Version: "1.1.0"})
		fx.srv.Handle(updatetest.RateLimited(reset))
		res, err := fx.u.Upgrade(context.Background(), "v1.0.0", false)
		if err != nil || !res.Updated {
			t.Fatalf("res = %+v, err = %v", res, err)
		}
		if got := fx.installed(t); !strings.Contains(got, "1.0.0 linux/amd64") {
			t.Errorf("binary = %q", got)
		}
	})

	t.Run("given --version naming no release, it says so", func(t *testing.T) {
		fx := newFixture(t, "1.1.0", &updatetest.Release{Version: "1.1.0"})
		fx.srv.Handle(updatetest.RateLimited(reset))
		_, err := fx.u.Upgrade(context.Background(), "v9.0.0", false)
		if err == nil || err.Error() != "release v9.0.0 not found" {
			t.Fatalf("err = %v", err)
		}
	})

	t.Run("given an older unsigned release with --allow-unsigned, it installs it on its checksum", func(t *testing.T) {
		legacy := func(string) []byte { return []byte("legacy sonarless-mcp version 0.8.1") }
		fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "0.8.1", Unsigned: true, Binary: legacy}, &updatetest.Release{Version: "1.0.0"})
		fx.srv.Handle(updatetest.RateLimited(reset))
		res, err := fx.u.Upgrade(context.Background(), "v0.8.1", true)
		if err != nil || !res.Updated || !res.Unsigned {
			t.Fatalf("res = %+v, err = %v", res, err)
		}
	})
}

func TestRateLimitDetection(t *testing.T) {
	for _, tc := range []struct {
		name     string
		status   int
		headers  map[string]string
		body     string
		fallback bool
	}{
		{"given 429 with no budget left, it falls back", http.StatusTooManyRequests,
			map[string]string{"X-RateLimit-Remaining": "0", "X-RateLimit-Reset": strconv.FormatInt(reset.Unix(), 10)}, "", true},
		{"given a secondary rate limit, it falls back", http.StatusForbidden,
			map[string]string{"Retry-After": "60"}, `{"message":"You have exceeded a secondary rate limit."}`, true},
		{"given a 403 that is not a rate limit, it reports it", http.StatusForbidden,
			map[string]string{"X-RateLimit-Remaining": "42"}, `{"message":"Forbidden"}`, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
			fx.srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
				if !strings.HasPrefix(r.URL.Path, "/repos/") {
					return false
				}
				for k, v := range tc.headers {
					w.Header().Set(k, v)
				}
				w.WriteHeader(tc.status)
				_, _ = w.Write([]byte(tc.body))
				return true
			})
			res, err := fx.u.Check(context.Background(), "")
			if tc.fallback {
				if err != nil || res.Latest != "1.1.0" {
					t.Fatalf("res = %+v, err = %v", res, err)
				}
				return
			}
			if err == nil || !strings.Contains(err.Error(), "GitHub answered HTTP 403") {
				t.Fatalf("res = %+v, err = %v", res, err)
			}
			if slices.Contains(fx.srv.Requests(), updatetest.LatestPagePath) {
				t.Error("fell back on a 403 that is no rate limit")
			}
		})
	}
}

// rateLimitedEverywhere rate-limits the API and breaks the releases page.
func rateLimitedEverywhere(fx *fixture) {
	api := updatetest.RateLimited(reset)
	fx.srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
		if api(w, r) {
			return true
		}
		if r.URL.Path == updatetest.LatestPagePath {
			w.WriteHeader(http.StatusServiceUnavailable)
			return true
		}
		return false
	})
}

func TestRateLimitedEverywhereSaysWhenToRetry(t *testing.T) {
	fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
	rateLimitedEverywhere(fx)
	_, err := fx.u.Upgrade(context.Background(), "", false)
	want := "GitHub's API is rate-limited until " + reset.Local().Format("15:04") + "; set GH_TOKEN (or log in with gh) and retry"
	if err == nil || !strings.Contains(err.Error(), want) {
		t.Fatalf("err = %v, want it to contain %q", err, want)
	}
	var rl *update.RateLimitError
	if !errors.As(err, &rl) || !rl.Reset.Equal(reset) {
		t.Errorf("err = %#v, want a RateLimitError resetting at %v", err, reset)
	}
	if strings.Contains(err.Error(), fakeToken) {
		t.Error("the error names the token")
	}
	fx.assertUnchanged(t, "1.0.0")
}

func TestRateLimitedChecks(t *testing.T) {
	t.Run("given the API rate-limited, the daily check caches the release from github.com", func(t *testing.T) {
		fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		fx.srv.Handle(updatetest.RateLimited(reset))
		c := &update.Client{HTTP: fx.srv.Client(), APIURL: fx.srv.URL, WebURL: fx.srv.URL}
		if err := update.CheckDaily(context.Background(), c, fx.state, now); err != nil {
			t.Fatal(err)
		}
		if s := update.ReadState(fx.state); s.LatestVersion != "1.1.0" || !s.CheckedAt.Equal(now) {
			t.Errorf("state = %+v", s)
		}
	})

	t.Run("given a custom API root and no web root, it never guesses github.com", func(t *testing.T) {
		fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		fx.srv.Handle(updatetest.RateLimited(reset))
		var dialed []string
		hc := fx.srv.Client()
		tr := hc.Transport.(*http.Transport).Clone()
		dial := tr.DialContext
		tr.DialContext = func(ctx context.Context, network, addr string) (net.Conn, error) {
			if addr != fx.srv.Listener.Addr().String() {
				dialed = append(dialed, addr)
				return nil, errors.New("test refused the dial")
			}
			return dial(ctx, network, addr)
		}
		hc.Transport = tr
		c := &update.Client{HTTP: hc, APIURL: fx.srv.URL}
		_, err := c.Latest(context.Background())
		var rl *update.RateLimitError
		if !errors.As(err, &rl) {
			t.Fatalf("err = %v", err)
		}
		if len(dialed) != 0 {
			t.Errorf("tried to reach %v", dialed)
		}
	})

	t.Run("given every path rate-limited or down, a check counts as the day's attempt", func(t *testing.T) {
		fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		rateLimitedEverywhere(fx)
		c := &update.Client{HTTP: fx.srv.Client(), APIURL: fx.srv.URL, WebURL: fx.srv.URL}
		if err := update.CheckDaily(context.Background(), c, fx.state, now); err == nil {
			t.Fatal("no error")
		}
		before := len(fx.srv.Requests())
		if err := update.CheckDaily(context.Background(), c, fx.state, now.Add(time.Hour)); err != nil {
			t.Fatal(err)
		}
		if got := fx.srv.Requests()[before:]; len(got) != 0 {
			t.Errorf("asked again within the day: %v", got)
		}
	})

	t.Run("given the API rate-limited, the background run waits: the publication time is unknown", func(t *testing.T) {
		fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		fx.srv.Handle(updatetest.RateLimited(reset))
		res, err := fx.u.Background(context.Background())
		if err != nil || !res.Waiting || res.Updated {
			t.Fatalf("res = %+v, err = %v", res, err)
		}
		if d := fx.srv.Downloads(); len(d) != 0 {
			t.Errorf("downloaded %v", d)
		}
		if s := update.ReadState(fx.state); s.LatestVersion != "1.1.0" || !s.CheckedAt.Equal(now) {
			t.Errorf("state = %+v", s)
		}
	})

	t.Run("given every path failing, the background run records the check and installs nothing", func(t *testing.T) {
		fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		rateLimitedEverywhere(fx)
		if _, err := fx.u.Background(context.Background()); err == nil {
			t.Fatal("no error")
		}
		if s := update.ReadState(fx.state); !s.CheckedAt.Equal(now) {
			t.Errorf("state = %+v", s)
		}
		fx.assertUnchanged(t, "1.0.0")
	})
}

// roundTripFunc is an http.RoundTripper made of a function.
type roundTripFunc func(*http.Request) (*http.Response, error)

func (f roundTripFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

func TestReleaseCheckRefusesARedirectOffHTTPS(t *testing.T) {
	// api.github.com redirecting to http://api.github.com keeps the host, so
	// only refusing the hop keeps the token out of the clear.
	api := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, "http://"+r.Host+r.URL.Path, http.StatusFound)
	}))
	t.Cleanup(api.Close)
	var plain headerLog
	tls := api.Client().Transport
	hc := &http.Client{Transport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
		if r.URL.Scheme == "http" {
			plain.record(r)
			return &http.Response{StatusCode: http.StatusNotFound, Body: http.NoBody, Request: r}, nil
		}
		return tls.RoundTrip(r)
	})}
	c := &update.Client{HTTP: hc, APIURL: api.URL, Token: func(context.Context) string { return fakeToken }}
	if _, err := c.Tag(context.Background(), "v1.1.0"); !errors.Is(err, update.ErrRefused) {
		t.Errorf("err = %v, want a refusal of the redirect off https", err)
	}
	for path, auths := range plain.get() {
		for _, a := range auths {
			if a != "" {
				t.Errorf("plain http %s got the token", path)
			}
		}
	}
}

func TestAssetAPIURLOnAnotherHostGetsNoToken(t *testing.T) {
	var other headerLog
	elsewhere := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		other.record(r)
		w.WriteHeader(http.StatusNotFound)
	}))
	t.Cleanup(elsewhere.Close)
	api := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusBadGateway) // every download URL fails
	}))
	t.Cleanup(api.Close)
	pool := api.Client().Transport.(*http.Transport).TLSClientConfig.RootCAs
	pool.AddCert(elsewhere.Certificate())
	asset := func(name string) update.Asset {
		return update.Asset{Name: name, URL: api.URL + "/download/" + name, APIURL: elsewhere.URL + "/repos/x/releases/assets/1"}
	}
	rel := &update.Release{Tag: "v1.1.0", Assets: []update.Asset{
		asset(update.ArchiveName("linux", "amd64")), asset(update.ChecksumsName), asset(update.BundleName),
	}}
	d := &update.Downloader{
		HTTP: api.Client(), GOOS: "linux", GOARCH: "amd64", APIURL: api.URL,
		Token: func(context.Context) string { return fakeToken },
		Sleep: func(context.Context, time.Duration) error { return nil },
	}
	if _, _, err := d.Binary(context.Background(), rel, false); err == nil {
		t.Fatal("Binary succeeded")
	}
	got := other.get()
	if len(got) == 0 {
		t.Fatal("the asset API URL was not requested")
	}
	for path, auths := range got {
		for _, a := range auths {
			if a != "" {
				t.Errorf("another host got the token on %s", path)
			}
		}
	}
}
