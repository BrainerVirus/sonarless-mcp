package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"regexp"
	"strings"
	"time"
)

// endpoints are the upstream APIs; tests point them at httptest servers.
type endpoints struct {
	DockerHub string // https://hub.docker.com
	GoDL      string // https://go.dev/dl/?mode=json
	GitHub    string // https://api.github.com
	// GitHubToken, when set, lifts the unauthenticated rate limit.
	GitHubToken string
	Client      *http.Client
}

func defaultEndpoints(token string) endpoints {
	return endpoints{
		DockerHub:   "https://hub.docker.com",
		GoDL:        "https://go.dev/dl/?mode=json",
		GitHub:      "https://api.github.com",
		GitHubToken: token,
		Client:      &http.Client{Timeout: 30 * time.Second},
	}
}

func (e endpoints) getJSON(ctx context.Context, url string, auth bool, out any) error {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return err
	}
	req.Header.Set("User-Agent", "sonarless-mcp-upstream")
	if auth && e.GitHubToken != "" {
		req.Header.Set("Authorization", "Bearer "+e.GitHubToken)
		req.Header.Set("Accept", "application/vnd.github+json")
	}
	resp, err := e.Client.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		b, _ := io.ReadAll(io.LimitReader(resp.Body, 512))
		return fmt.Errorf("GET %s: %s: %s", url, resp.Status, strings.TrimSpace(string(b)))
	}
	return json.NewDecoder(resp.Body).Decode(out)
}

// Tag shapes worth comparing; floating tags (latest, community, 12) and the
// scanner's long build tags are skipped.
var (
	reCommunityTag = regexp.MustCompile(`^\d+\.\d+\.\d+\.\d+-community$`)
	reScannerTag   = regexp.MustCompile(`^\d+\.\d+$`)
)

// maxTagPages bounds the Docker Hub walk; tags are ordered newest first.
const maxTagPages = 3

func (e endpoints) dockerTags(ctx context.Context, repo, nameFilter string, keep *regexp.Regexp) ([]release, error) {
	url := e.DockerHub + "/v2/repositories/" + repo + "/tags?page_size=100&ordering=last_updated"
	if nameFilter != "" {
		url += "&name=" + nameFilter
	}
	var out []release
	for page := 0; url != "" && page < maxTagPages; page++ {
		var body struct {
			Next    *string `json:"next"`
			Results []struct {
				Name string `json:"name"`
			} `json:"results"`
		}
		if err := e.getJSON(ctx, url, false, &body); err != nil {
			return nil, err
		}
		for _, r := range body.Results {
			if keep.MatchString(r.Name) {
				out = append(out, release{Version: r.Name})
			}
		}
		url = ""
		if body.Next != nil {
			url = *body.Next
		}
	}
	return out, nil
}

func (e endpoints) goReleases(ctx context.Context) ([]release, error) {
	var body []struct {
		Version string `json:"version"`
		Stable  bool   `json:"stable"`
	}
	if err := e.getJSON(ctx, e.GoDL, false, &body); err != nil {
		return nil, err
	}
	var out []release
	for _, r := range body {
		if r.Stable {
			v := strings.TrimPrefix(r.Version, "go")
			out = append(out, release{Version: v, URL: "https://go.dev/doc/devel/release#go" + v})
		}
	}
	return out, nil
}

func (e endpoints) githubReleases(ctx context.Context, repo string) ([]release, error) {
	var body []struct {
		TagName    string `json:"tag_name"`
		HTMLURL    string `json:"html_url"`
		Body       string `json:"body"`
		Draft      bool   `json:"draft"`
		Prerelease bool   `json:"prerelease"`
	}
	if err := e.getJSON(ctx, e.GitHub+"/repos/"+repo+"/releases?per_page=30", true, &body); err != nil {
		return nil, err
	}
	var out []release
	for _, r := range body {
		if !r.Draft && !r.Prerelease {
			out = append(out, release{Version: r.TagName, URL: r.HTMLURL, Notes: r.Body})
		}
	}
	return out, nil
}

// sources fetches every upstream for the current pins. A source that fails to
// load is returned with its error, so one outage does not hide the others.
func (e endpoints) sources(ctx context.Context, p Pins) ([]source, []error) {
	type fetch struct {
		src source
		get func() ([]release, error)
	}
	fetches := []fetch{
		{source{Item: itemSonarQube, Current: p.SonarQube, Policy: policyImage,
			ChangesURL: "https://github.com/SonarSource/sonarqube/releases"},
			func() ([]release, error) {
				return e.dockerTags(ctx, "library/sonarqube", "community", reCommunityTag)
			}},
		{source{Item: itemScanner, Current: p.Scanner, Policy: policyImage,
			ChangesURL: "https://github.com/SonarSource/sonar-scanner-cli-docker/releases"},
			func() ([]release, error) { return e.dockerTags(ctx, scannerRepo, "", reScannerTag) }},
		{source{Item: itemGo, Current: p.Go, Policy: policyToolchain,
			ChangesURL: "https://go.dev/doc/devel/release"},
			func() ([]release, error) { return e.goReleases(ctx) }},
		{source{Item: itemMCPServer, Policy: policyNotice,
			ChangesURL: "https://github.com/SonarSource/sonarqube-mcp-server/releases"},
			func() ([]release, error) { return e.githubReleases(ctx, "SonarSource/sonarqube-mcp-server") }},
		{source{Item: itemGoReleaser, Current: p.GoReleaser, Policy: policySigning},
			func() ([]release, error) { return e.githubReleases(ctx, "goreleaser/goreleaser") }},
		{source{Item: itemCosign, Current: p.Cosign, Policy: policySigning},
			func() ([]release, error) { return e.githubReleases(ctx, "sigstore/cosign") }},
	}
	var out []source
	var errs []error
	for _, f := range fetches {
		rels, err := f.get()
		if err != nil {
			errs = append(errs, fmt.Errorf("%s: %w", f.src.Item, err))
			continue
		}
		f.src.Available = rels
		out = append(out, f.src)
	}
	return out, errs
}
