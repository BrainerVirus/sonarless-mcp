package main

import (
	"fmt"
	"strings"
)

// Item names, as they appear in plans, issue markers and commit subjects.
const (
	itemSonarQube  = "sonarqube"
	itemScanner    = "sonar-scanner-cli"
	itemRust       = "rust"
	itemMCPServer  = "sonarqube-mcp-server"
	itemGoReleaser = "goreleaser"
	itemCosign     = "cosign"
)

// policy is what a newer upstream release may do on its own.
type policy int

const (
	// policyImage: a pinned Docker image (SonarQube, the scanner). Patch and
	// minor are bumped automatically; a minor also opens an "interesting
	// addition" review issue; a major only opens a review issue.
	policyImage policy = iota
	// policyToolchain: the channel in rust-toolchain.toml. Patch is bumped;
	// minor and major open a review issue.
	policyToolchain
	// policyNotice: an unpinned upstream (the MCP image is :latest). A new
	// minor or major line opens an "interesting addition" review issue.
	policyNotice
	// policySigning: the release-signing toolchain. Any newer release opens a
	// review issue; nothing is ever bumped automatically.
	policySigning
)

// release is one upstream release a source offers.
type release struct {
	Version string `json:"version"`
	URL     string `json:"url,omitempty"`
	Notes   string `json:"notes,omitempty"`
}

// source is one upstream: what the repo pins and what is available.
type source struct {
	Item      string
	Current   string // the pinned version; empty for policyNotice
	Policy    policy
	Available []release
	// ChangesURL links a human to the upstream's release notes.
	ChangesURL string
}

// Bump is a compatible version change applied on the deps/upstream branch.
type Bump struct {
	Item string `json:"item"`
	From string `json:"from"`
	To   string `json:"to"`
}

// Review is a notice for a human: an interesting addition, or a change the
// pipeline never applies on its own.
type Review struct {
	Item    string `json:"item"`
	Version string `json:"version"` // the idempotency key with Item
	Title   string `json:"title"`
	Body    string `json:"body"`
}

// Decision is what the pipeline does about one source.
type Decision struct {
	Item    string   `json:"item"`
	Current string   `json:"current,omitempty"`
	Latest  string   `json:"latest,omitempty"`
	Summary string   `json:"summary"`
	Bump    *Bump    `json:"bump,omitempty"`
	Reviews []Review `json:"reviews,omitempty"`
}

var displayName = map[string]string{
	itemSonarQube:  "SonarQube Community Build",
	itemScanner:    "sonar-scanner-cli",
	itemRust:       "Rust",
	itemMCPServer:  "SonarQube MCP server",
	itemGoReleaser: "GoReleaser",
	itemCosign:     "cosign",
}

// decide applies s's policy. It is pure: no I/O, no clock.
func decide(s source) Decision {
	d := Decision{Item: s.Item, Current: s.Current}
	var avail []version
	byRaw := map[string]release{}
	for _, r := range s.Available {
		if v, ok := parseVersion(r.Version); ok {
			avail = append(avail, v)
			byRaw[v.raw] = r
		}
	}
	if len(avail) == 0 {
		d.Summary = "no release found upstream"
		return d
	}
	top := avail[0]
	for _, v := range avail[1:] {
		if v.compare(top) > 0 {
			top = v
		}
	}
	d.Latest = top.raw
	name := displayName[s.Item]

	if s.Policy == policyNotice {
		d.Summary = "notice the " + top.line() + " line (no pin; never bumped)"
		d.Reviews = append(d.Reviews, Review{
			Item: s.Item, Version: top.line(),
			Title: fmt.Sprintf("%s %s: interesting addition upstream", name, top.line()),
			Body:  reviewBody(s, byRaw[top.raw], "a new minor or major release", "sonarless-mcp runs its `:latest` image, so users get it with the next image pull. Read the notes for new tools or settings sonarless-mcp should expose, document or default differently (`SONARLESS_MCP_TOOLSETS`, the skill)."),
		})
		return d
	}

	cur, ok := parseVersion(s.Current)
	if !ok {
		d.Summary = fmt.Sprintf("cannot parse the pinned version %q", s.Current)
		return d
	}
	ups := newest(cur, avail)
	if len(ups) == 0 {
		d.Summary = "up to date"
		return d
	}

	var parts []string
	switch s.Policy {
	case policyImage:
		target, compatible := ups[changeMinor]
		if !compatible {
			target, compatible = ups[changePatch]
		}
		if compatible {
			d.Bump = &Bump{Item: s.Item, From: s.Current, To: target.raw}
			parts = append(parts, fmt.Sprintf("auto-bump %s -> %s (%s)", s.Current, target.raw, classify(cur, target)))
		}
		if m, ok := ups[changeMinor]; ok {
			d.Reviews = append(d.Reviews, Review{
				Item: s.Item, Version: m.line(),
				Title: fmt.Sprintf("%s %s: interesting addition upstream", name, m.line()),
				Body:  reviewBody(s, byRaw[m.raw], "a new minor release", "The pipeline bumps the pin on its own once the smoke test passes. Read the notes for features sonarless-mcp should expose or document."),
			})
			parts = append(parts, "review "+m.line()+" (addition)")
		}
		if m, ok := ups[changeMajor]; ok {
			d.Reviews = append(d.Reviews, majorReview(s, byRaw[m.raw], m))
			parts = append(parts, "review "+m.line()+" (major: human only)")
		}
	case policyToolchain:
		if p, ok := ups[changePatch]; ok {
			d.Bump = &Bump{Item: s.Item, From: s.Current, To: p.raw}
			parts = append(parts, fmt.Sprintf("auto-bump %s -> %s (patch)", s.Current, p.raw))
		}
		for _, k := range []change{changeMinor, changeMajor} {
			if m, ok := ups[k]; ok {
				d.Reviews = append(d.Reviews, Review{
					Item: s.Item, Version: m.line(),
					Title: fmt.Sprintf("%s %s: toolchain upgrade needs review", name, m.line()),
					Body:  reviewBody(s, byRaw[m.raw], "a new "+k.String()+" release", "Only patch releases of the `channel` in rust-toolchain.toml are bumped automatically. Bump it by hand (and `rust-version` in Cargo.toml) after reading the release notes, and check `cargo clippy`, the tests and the release build."),
				})
				parts = append(parts, "review "+m.line()+" ("+k.String()+": human only)")
			}
		}
	case policySigning:
		d.Reviews = append(d.Reviews, Review{
			Item: s.Item, Version: top.raw,
			Title: fmt.Sprintf("%s %s: release-signing toolchain update needs review", name, top.raw),
			Body:  reviewBody(s, byRaw[top.raw], "a newer release ("+classify(cur, top).String()+")", "This tool builds or signs the release (`.github/workflows/release.yml`), so it is never bumped automatically. Read the notes, then bump the exact version in release.yml (and ci.yml for GoReleaser) by hand."),
		})
		parts = append(parts, "review "+top.raw+" (signing: human only)")
	}
	d.Summary = strings.Join(parts, "; ")
	return d
}

func majorReview(s source, r release, m version) Review {
	name := displayName[s.Item]
	return Review{
		Item: s.Item, Version: m.line(),
		Title: fmt.Sprintf("%s %s: major upgrade needs review", name, m.line()),
		Body:  reviewBody(s, r, "a new major release", "Majors are never bumped automatically. Read the notes for breaking changes, then bump the default in `src/config.rs` and `docs/configuration.md` by hand."),
	}
}

// maxNotes bounds the release notes copied into an issue.
const maxNotes = 4000

func reviewBody(s source, r release, what, action string) string {
	var b strings.Builder
	fmt.Fprintf(&b, "%s has %s: **%s**", displayName[s.Item], what, r.Version)
	if s.Current != "" {
		fmt.Fprintf(&b, " (pinned: `%s`)", s.Current)
	}
	b.WriteString(".\n\n" + action + "\n")
	for _, link := range []string{r.URL, s.ChangesURL} {
		if link != "" {
			b.WriteString("\n- " + link)
		}
	}
	b.WriteString("\n")
	if notes := trimNotes(r.Notes, maxNotes); notes != "" {
		b.WriteString("\n<details><summary>Release notes</summary>\n\n" + notes + "\n\n</details>\n")
	}
	return b.String()
}

// trimNotes cuts notes at a line boundary to at most n bytes.
func trimNotes(notes string, n int) string {
	notes = strings.TrimSpace(strings.ReplaceAll(notes, "\r\n", "\n"))
	if len(notes) <= n {
		return notes
	}
	cut := strings.LastIndex(notes[:n], "\n")
	if cut <= 0 {
		cut = n
	}
	return strings.TrimSpace(notes[:cut]) + "\n\n…(trimmed; see the release page)"
}
