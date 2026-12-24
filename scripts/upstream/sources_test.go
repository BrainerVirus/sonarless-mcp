package main

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestSources(t *testing.T) {
	var srv *httptest.Server
	var auth []string
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.URL.Path == "/v2/repositories/library/sonarqube/tags" && r.URL.Query().Get("page") == "":
			if r.URL.Query().Get("name") != "community" {
				t.Errorf("sonarqube tags without the community filter: %s", r.URL)
			}
			fmt.Fprintf(w, `{"next":"%s/v2/repositories/library/sonarqube/tags?page=2","results":[{"name":"community"},{"name":"26.12.0.136340-community"}]}`, srv.URL)
		case r.URL.Path == "/v2/repositories/library/sonarqube/tags":
			fmt.Fprint(w, `{"next":null,"results":[{"name":"26.6.0.123539-community"},{"name":"lts-community"},{"name":"9.9.8-community"}]}`)
		case r.URL.Path == "/v2/repositories/sonarsource/sonar-scanner-cli/tags":
			fmt.Fprint(w, `{"next":null,"results":[{"name":"12.5.0.4351_8.5.0"},{"name":"12.5"},{"name":"12"},{"name":"latest"},{"name":"12.4"}]}`)
		case r.URL.Path == "/dist/channel-rust-stable.toml":
			fmt.Fprint(w, "manifest-version = \"2\"\n\n[pkg.cargo]\nversion = \"0.101.2 (aaa 2026-12-01)\"\n\n[pkg.rust]\nversion = \"1.100.2 (bbb 2026-12-10)\"\n\n[pkg.rust-analyzer]\nversion = \"1.100.9 (ccc 2026-12-10)\"\n")
		case strings.HasPrefix(r.URL.Path, "/repos/"):
			auth = append(auth, r.Header.Get("Authorization"))
			switch r.URL.Path {
			case "/repos/SonarSource/sonarqube-mcp-server/releases":
				fmt.Fprint(w, `[{"tag_name":"1.35.0.1","prerelease":true},{"tag_name":"1.34.0.5518","html_url":"https://x/1.34","body":"notes"},{"tag_name":"1.27.2.5280"}]`)
			case "/repos/goreleaser/goreleaser/releases":
				fmt.Fprint(w, `[{"tag_name":"v2.20.6"},{"tag_name":"v2.21.0","draft":true}]`)
			case "/repos/sigstore/cosign/releases":
				http.Error(w, "rate limited", http.StatusForbidden)
			}
		default:
			t.Errorf("unexpected request %s", r.URL)
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()
	e := endpoints{DockerHub: srv.URL, RustDist: srv.URL, GitHub: srv.URL, GitHubToken: "tok", Client: srv.Client()}
	cur := Pins{SonarQube: "26.6.0.123539-community", Scanner: "12.4", Rust: "1.100.1", GoReleaser: "v2.19.0", Cosign: "v3.1.4"}
	srcs, errs := e.sources(context.Background(), cur)
	if len(errs) != 1 || !strings.Contains(errs[0].Error(), "cosign") {
		t.Errorf("errs = %v, want only the cosign failure", errs)
	}
	got := map[string]string{}
	for _, s := range srcs {
		var vs []string
		for _, r := range s.Available {
			vs = append(vs, r.Version)
		}
		got[s.Item] = strings.Join(vs, " ")
	}
	want := map[string]string{
		itemSonarQube:  "26.12.0.136340-community 26.6.0.123539-community",
		itemScanner:    "12.5 12.4",
		itemRust:       "1.100.2",
		itemMCPServer:  "1.34.0.5518 1.27.2.5280",
		itemGoReleaser: "v2.20.6",
	}
	for k, v := range want {
		if got[k] != v {
			t.Errorf("%s = %q, want %q", k, got[k], v)
		}
	}
	for _, a := range auth {
		if a != "Bearer tok" {
			t.Errorf("GitHub request without the token: %q", a)
		}
	}

	p := buildPlan(cur, srcs, errs)
	if commitSubject(p.Bumps) != "fix(deps): bump sonarqube 26.12.0, sonar-scanner-cli 12.5, rust 1.100.2" {
		t.Errorf("bumps = %+v", p.Bumps)
	}
	if p.Candidate.ScannerImage() != "sonarsource/sonar-scanner-cli:12.5" || p.Candidate.GoReleaser != "v2.19.0" {
		t.Errorf("candidate = %+v", p.Candidate)
	}
	if len(p.Reviews) != 4 || len(p.Errors) != 1 {
		t.Errorf("reviews %d, errors %v", len(p.Reviews), p.Errors)
	}
}
