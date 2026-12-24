package main

import (
	"strings"
	"testing"
)

func rels(vs ...string) []release {
	var out []release
	for _, v := range vs {
		out = append(out, release{Version: v})
	}
	return out
}

func TestParseVersion(t *testing.T) {
	for _, tc := range []struct {
		in    string
		short string
		ok    bool
	}{
		{"26.6.0.123539-community", "26.6.0", true},
		{"12.4", "12.4.0", true},
		{"1.100.1", "1.100.1", true},
		{"v2.19.0", "2.19.0", true},
		{"1.34.0.5518", "1.34.0", true},
		{"latest", "", false},
		{"12", "", false},
		{"1.2.3.4.5", "", false},
		{"1..2", "", false},
	} {
		v, ok := parseVersion(tc.in)
		if ok != tc.ok || (ok && v.short() != tc.short) {
			t.Errorf("parseVersion(%q) = %q, %v; want %q, %v", tc.in, v.short(), ok, tc.short, tc.ok)
		}
	}
	a, _ := parseVersion("26.6.0.123539-community")
	b, _ := parseVersion("26.6.0.123600-community")
	if a.compare(b) >= 0 {
		t.Error("the build number must break ties")
	}
}

// TestDecide is the decision table of docs/automation.md.
func TestDecide(t *testing.T) {
	type want struct {
		bump    string   // "" for none
		reviews []string // review keys (version)
	}
	for _, tc := range []struct {
		name string
		src  source
		want want
	}{
		{"image up to date", source{Item: itemSonarQube, Current: "26.6.0.1-community", Policy: policyImage,
			Available: rels("26.6.0.1-community", "26.5.0.9-community")}, want{}},
		{"image patch", source{Item: itemSonarQube, Current: "26.6.0.1-community", Policy: policyImage,
			Available: rels("26.6.1.5-community")}, want{bump: "26.6.1.5-community"}},
		{"image minor bumps and notices", source{Item: itemSonarQube, Current: "26.6.0.1-community", Policy: policyImage,
			Available: rels("26.6.1.5-community", "26.12.0.9-community", "26.11.0.8-community")},
			want{bump: "26.12.0.9-community", reviews: []string{"26.12"}}},
		{"image major only reviews", source{Item: itemSonarQube, Current: "26.12.0.1-community", Policy: policyImage,
			Available: rels("27.1.0.5-community")}, want{reviews: []string{"27.1"}}},
		{"image minor and major", source{Item: itemScanner, Current: "12.4", Policy: policyImage,
			Available: rels("12.5", "13.0", "12.3")}, want{bump: "12.5", reviews: []string{"12.5", "13.0"}}},
		{"rust patch", source{Item: itemRust, Current: "1.100.1", Policy: policyToolchain,
			Available: rels("1.100.2", "1.99.0")}, want{bump: "1.100.2"}},
		{"rust minor reviews, patch still bumps", source{Item: itemRust, Current: "1.100.1", Policy: policyToolchain,
			Available: rels("1.101.1", "1.100.3", "1.101.0")}, want{bump: "1.100.3", reviews: []string{"1.101"}}},
		{"rust major", source{Item: itemRust, Current: "1.100.1", Policy: policyToolchain,
			Available: rels("2.0.0")}, want{reviews: []string{"2.0"}}},
		{"mcp server notices the newest line", source{Item: itemMCPServer, Policy: policyNotice,
			Available: rels("1.34.0.5518", "1.27.2.5280", "1.33.0.5260")}, want{reviews: []string{"1.34"}}},
		{"signing patch reviews", source{Item: itemCosign, Current: "v3.1.4", Policy: policySigning,
			Available: rels("v3.1.6", "v3.1.5")}, want{reviews: []string{"v3.1.6"}}},
		{"signing up to date", source{Item: itemGoReleaser, Current: "v2.19.0", Policy: policySigning,
			Available: rels("v2.19.0")}, want{}},
		{"nothing upstream", source{Item: itemRust, Current: "1.100.1", Policy: policyToolchain}, want{}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			d := decide(tc.src)
			got := ""
			if d.Bump != nil {
				got = d.Bump.To
				if d.Bump.From != tc.src.Current {
					t.Errorf("bump from %q, want %q", d.Bump.From, tc.src.Current)
				}
			}
			if got != tc.want.bump {
				t.Errorf("bump = %q, want %q (%s)", got, tc.want.bump, d.Summary)
			}
			var keys []string
			for _, r := range d.Reviews {
				keys = append(keys, r.Version)
				if r.Item != tc.src.Item || r.Title == "" || r.Body == "" {
					t.Errorf("incomplete review %+v", r)
				}
			}
			if strings.Join(keys, ",") != strings.Join(tc.want.reviews, ",") {
				t.Errorf("reviews = %v, want %v (%s)", keys, tc.want.reviews, d.Summary)
			}
		})
	}
}

func TestReviewBodyTrimsNotes(t *testing.T) {
	notes := strings.Repeat("- a change line\n", 1000)
	d := decide(source{Item: itemMCPServer, Policy: policyNotice,
		Available: []release{{Version: "1.34.0.1", URL: "https://example.test/r", Notes: notes}}})
	body := d.Reviews[0].Body
	if len(body) > maxNotes+1000 || !strings.Contains(body, "trimmed") || !strings.Contains(body, "https://example.test/r") {
		t.Errorf("body not trimmed or missing the link (%d bytes)", len(body))
	}
}

func TestCommitSubject(t *testing.T) {
	got := commitSubject([]Bump{
		{Item: itemSonarQube, To: "26.12.0.136340-community"},
		{Item: itemScanner, To: "12.5"},
		{Item: itemRust, To: "1.100.2"},
	})
	if got != "fix(deps): bump sonarqube 26.12.0, sonar-scanner-cli 12.5, rust 1.100.2" {
		t.Errorf("subject = %q", got)
	}
	// With " (#12345)" appended by the squash merge it must fit commitlint's 100.
	long := commitSubject([]Bump{
		{Item: itemSonarQube, To: "126.112.110.136340-community"},
		{Item: itemScanner, To: "112.115"},
		{Item: itemRust, To: "11.127.115"},
		{Item: itemRust, To: "11.127.116"},
	})
	if len(long)+len(" (#12345)") > 100 || !strings.HasPrefix(long, "fix(deps): bump ") {
		t.Errorf("long subject %q (%d)", long, len(long))
	}
}
