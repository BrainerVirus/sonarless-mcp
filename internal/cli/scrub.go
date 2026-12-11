package cli

import (
	"fmt"
	"net"
	"net/netip"
	"regexp"
	"slices"
	"strings"

	"github.com/BrainerVirus/sonarless-mcp/internal/update"
)

// scrubber removes what identifies the user, the machine, the company or a
// secret from text that is about to leave the machine (a feedback issue).
// It errs on the side of removing too much: the user sees the result before
// anything is sent.
type scrubber struct {
	secrets  []string          // exact secret values: tokens, passwords
	projects []string          // project roots, longest first
	keys     []string          // project keys and names
	home     string            // home directory
	user     string            // login name
	hosts    []string          // this machine's host names
	remotes  []string          // remote names (replaced in the doctor report only)
	urls     map[string]string // URL host -> <remote-N>
}

// scrubInput is what the scrubber knows about this machine.
type scrubInput struct {
	Home, User, Hostname string
	Secrets              []string
	ProjectRoots         []string
	ProjectKeys          []string
	RemoteNames          []string
	RemoteHosts          []string // hosts of the remote URLs, numbered first
}

// publicHosts are hosts a URL may keep: they identify nobody.
var publicHosts = []string{"localhost", "127.0.0.1", "::1", "github.com", "api.github.com", "docs.docker.com"}

// ownWords are never scrubbed as a project key: a project named like the
// tool would erase the report.
var ownWords = []string{"sonarless", "sonarless-mcp", "sonarqube", "sonar", "local", "main", "mcp"}

func newScrubber(in scrubInput) *scrubber {
	s := &scrubber{home: strings.TrimRight(in.Home, `/\`), user: in.User, urls: map[string]string{}}
	for _, v := range in.Secrets {
		if v = strings.TrimSpace(v); len(v) >= 4 && !slices.Contains(s.secrets, v) {
			s.secrets = append(s.secrets, v)
		}
	}
	for _, r := range in.ProjectRoots {
		if r = strings.TrimRight(r, `/\`); r != "" && r != s.home && len(r) > 1 {
			s.projects = append(s.projects, r)
		}
	}
	slices.SortFunc(s.projects, func(a, b string) int { return len(b) - len(a) })
	for _, k := range in.ProjectKeys {
		if len(k) >= 3 && !slices.Contains(s.keys, k) && !slices.Contains(ownWords, strings.ToLower(k)) {
			s.keys = append(s.keys, k)
		}
	}
	// The short name: hostName also takes the domain that follows it.
	if h := in.Hostname; h != "" && !slices.Contains(publicHosts, strings.ToLower(h)) {
		if short, _, _ := strings.Cut(h, "."); short != "" {
			s.hosts = append(s.hosts, short)
		}
	}
	for _, n := range in.RemoteNames {
		if n != "" {
			s.remotes = append(s.remotes, n)
		}
	}
	for _, h := range in.RemoteHosts {
		s.urlHost(h)
	}
	return s
}

// urlHost is the placeholder for a non-public host, numbered in order of
// first sight.
func (s *scrubber) urlHost(host string) string {
	host = strings.ToLower(strings.Trim(host, "[]"))
	if host == "" || slices.Contains(publicHosts, host) {
		return ""
	}
	if p, ok := s.urls[host]; ok {
		return p
	}
	p := fmt.Sprintf("<remote-%d>", len(s.urls)+1)
	s.urls[host] = p
	return p
}

var (
	urlPattern = regexp.MustCompile(`(?i)\b([a-z][a-z0-9+.-]*)://([^/\s"'<>()\[\]]*(?:\[[0-9a-f:]+\][^/\s"'<>()]*)?)([^\s"'<>()]*)`)
	// scpRemote and email take Unicode letters and digits and use no \b
	// (ASCII-only in Go): the leftmost match takes the whole user part.
	scpRemote      = regexp.MustCompile(`([\p{L}\p{N}._-]+)@([\p{L}\p{N}](?:[\p{L}\p{N}.-]*[\p{L}\p{N}])?):([\p{L}\p{N}~._/-][^\s"'<>()]*)`)
	sonarToken     = regexp.MustCompile(`\b(?:squ|sqa|sqp)_[A-Za-z0-9]+`)
	githubToken    = regexp.MustCompile(`\b(?:gh[pousr]_[A-Za-z0-9]{16,}|github_pat_[A-Za-z0-9_]{20,})`)
	bearer         = regexp.MustCompile(`(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]{8,}`)
	secretAssign   = regexp.MustCompile(`(?i)\b([a-z_]*(?:token|password|passwd|secret|api[_-]?key)[a-z_]*)(["']?\s*[=:]\s*["']?)([^\s"',}]+)`)
	longOpaque     = regexp.MustCompile(`\b[A-Za-z0-9_-]{32,}\b`)
	email          = regexp.MustCompile(`[\p{L}\p{N}._%+-]+@[\p{L}\p{N}-]+(?:\.[\p{L}\p{N}-]+)*\.\p{L}[\p{L}\p{N}-]*`)
	ipv4           = regexp.MustCompile(`(^|[^0-9.])(\d{1,3}(?:\.\d{1,3}){3})($|[^0-9])`)
	ipv6           = regexp.MustCompile(`(^|[^0-9A-Za-z:])([0-9A-Fa-f]{0,4}(?::[0-9A-Fa-f]{0,4}){2,7}(?:(?:\.\d{1,3}){3})?(?:%[A-Za-z0-9_.-]+)?)($|[^0-9A-Za-z:])`) // a dotted tail: ::ffff:192.0.2.1
	hasDigitLetter = func(s string) bool {
		return strings.ContainsAny(s, "0123456789") && strings.ContainsAny(strings.ToLower(s), "abcdefghijklmnopqrstuvwxyz")
	}
)

// notSecret are values after "token:", "password=" and the like that are
// prose or settings, never a credential: HTTP verbs, auth schemes, empty
// markers. Any other value is replaced, even a plain word.
var notSecret = map[string]bool{
	"get": true, "post": true, "put": true, "patch": true, "delete": true, "head": true, "options": true,
	"bearer": true, "basic": true,
	"true": true, "false": true, "null": true, "nil": true, "none": true, "empty": true, "unset": true,
	"missing": true, "invalid": true, "expired": true, "required": true,
}

// githubPath keeps a path on a public host, unless it names a GitHub
// repository other than sonarless-mcp's (a company's organization).
func githubPath(host, path, lead string) string {
	host = strings.ToLower(host)
	if host != "github.com" && host != "api.github.com" {
		return path
	}
	if strings.Trim(path, "/") == "" || strings.Contains(strings.ToLower(path), strings.ToLower(update.Repo)) {
		return path
	}
	return lead + "<repo>"
}

// word replaces whole-word occurrences of old: not inside a longer name
// (letters, digits, _ and - continue a word).
func word(text, old, repl string) string { return bounded(text, old, repl, `A-Za-z0-9_-`) }

// name replaces old wherever no letter or digit touches it, so a user or
// host name is also found inside a mangled path ("-home-alice-src").
func name(text, old, repl string) string { return bounded(text, old, repl, `A-Za-z0-9`) }

// hostName replaces a host name, in any case, with whatever domain follows
// it: the short name also finds the FQDN the text spells out.
func hostName(text, host, repl string) string {
	return boundedRe(text, `(?i:`+regexp.QuoteMeta(host)+`)(?:\.[A-Za-z0-9-]+)*`, repl, `A-Za-z0-9`)
}

func bounded(text, old, repl, wordChars string) string {
	if old == "" {
		return text
	}
	return boundedRe(text, `(?i:`+regexp.QuoteMeta(old)+`)`, repl, wordChars)
}

// boundedRe replaces pattern where no wordChars character touches it.
func boundedRe(text, pattern, repl, wordChars string) string {
	re := regexp.MustCompile(`(^|[^` + wordChars + `])` + pattern + `($|[^` + wordChars + `])`)
	repl = "${1}" + strings.ReplaceAll(repl, "$", "$$") + "${2}"
	// Matches share no boundary character, so run twice for adjacent ones.
	for range 2 {
		text = re.ReplaceAllString(text, repl)
	}
	return text
}

// Scrub returns text with secrets, URLs of private hosts, project paths and
// keys, the home directory, the user and host names, e-mail addresses and
// private IP addresses replaced by placeholders.
func (s *scrubber) Scrub(text string) string {
	for _, v := range s.secrets {
		text = strings.ReplaceAll(text, v, "<token>")
	}
	text = sonarToken.ReplaceAllString(text, "<token>")
	text = githubToken.ReplaceAllString(text, "<token>")
	text = bearer.ReplaceAllString(text, "$1 <token>")
	text = secretAssign.ReplaceAllStringFunc(text, func(m string) string {
		sub := secretAssign.FindStringSubmatch(m)
		if strings.HasPrefix(sub[3], "<") || strings.HasPrefix(sub[3], "$") || notSecret[strings.ToLower(sub[3])] {
			return m // a placeholder, a variable reference or a plain word ("the token: GET api/…")
		}
		return sub[1] + sub[2] + "<secret>"
	})
	text = urlPattern.ReplaceAllStringFunc(text, func(m string) string {
		sub := urlPattern.FindStringSubmatch(m)
		hostport := sub[2]
		if i := strings.LastIndex(hostport, "@"); i >= 0 {
			hostport = hostport[i+1:] // credentials in the URL
		}
		host := hostport
		if h, _, err := net.SplitHostPort(hostport); err == nil {
			host = h
		}
		if p := s.urlHost(host); p != "" {
			return p // the whole URL: its path can name the company too
		}
		return sub[1] + "://" + hostport + githubPath(host, sub[3], "/")
	})
	// Before e-mail addresses: user@host:path is a git remote, not an
	// address. One kept on a public host is set aside until the end, so the
	// e-mail rule does not take its user@host.
	var kept []string
	text = scpRemote.ReplaceAllStringFunc(text, func(m string) string {
		sub := scpRemote.FindStringSubmatch(m)
		if p := s.urlHost(sub[2]); p != "" {
			return p
		}
		kept = append(kept, sub[1]+"@"+sub[2]+":"+githubPath(sub[2], sub[3], ""))
		return fmt.Sprintf("\x00%d\x00", len(kept)-1)
	})

	// Before the hosts: an address whose domain is a numbered host goes
	// whole, not as its local part plus <remote-N>.
	text = email.ReplaceAllString(text, "<email>")
	hosts := make([]string, 0, len(s.urls))
	for h := range s.urls {
		hosts = append(hosts, h)
	}
	slices.SortFunc(hosts, func(a, b string) int { return len(b) - len(a) }) // git.corp.io before corp.io
	for _, h := range hosts {
		text = word(text, h, s.urls[h])
	}
	text = scrubIPs(text, ipv6)
	text = scrubIPs(text, ipv4)
	for _, r := range s.projects {
		text = replacePath(text, r, "<project>")
	}
	if s.home != "" {
		text = replacePath(text, s.home, "~")
	}
	// The project's directory in a path of another form: another OS, a
	// mount, a client's mangled "-home-alice-work-app".
	for _, r := range s.projects {
		base := r[strings.LastIndexAny(r, `/\`)+1:]
		if len(base) >= 3 && !slices.Contains(ownWords, strings.ToLower(base)) {
			text = regexp.MustCompile(`([/\\-])(?i:`+regexp.QuoteMeta(base)+`)($|[^A-Za-z0-9_])`).ReplaceAllString(text, "${1}<project>${2}")
		}
	}
	for _, k := range s.keys {
		text = word(text, k, "<project-key>")
	}
	for _, h := range s.hosts {
		if len(h) >= 2 {
			text = hostName(text, h, "<host>")
		}
	}
	if len(s.user) >= 2 {
		text = name(text, s.user, "<user>")
	}
	text = longOpaque.ReplaceAllStringFunc(text, func(m string) string {
		if hasDigitLetter(m) {
			return "<secret>"
		}
		return m
	})
	for i, k := range kept {
		text = strings.Replace(text, fmt.Sprintf("\x00%d\x00", i), k, 1)
	}
	return text
}

// scrubIPs replaces each address re finds (group 2, between boundary
// groups 1 and 3) that parses as one, except loopback and unspecified ones,
// which identify nobody.
func scrubIPs(text string, re *regexp.Regexp) string {
	// Matches share no boundary character, so run twice for adjacent ones.
	for range 2 {
		text = re.ReplaceAllStringFunc(text, func(m string) string {
			sub := re.FindStringSubmatch(m)
			a, err := netip.ParseAddr(sub[2])
			if err != nil || a.IsLoopback() || a.IsUnspecified() {
				return m
			}
			return sub[1] + "<ip>" + sub[3]
		})
	}
	return text
}

// ScrubReport scrubs a doctor report, where remote names are identifiers
// too (in user-written text a remote name such as "work" is an ordinary
// word and stays).
func (s *scrubber) ScrubReport(text string) string {
	text = s.Scrub(text)
	for i, n := range s.remotes {
		text = word(text, n, fmt.Sprintf("<remote-name-%d>", i+1))
	}
	return text
}

// replacePath replaces dir in text, in any case (Windows and macOS paths
// ignore it), also written with the other slash and JSON-escaped (doubled
// backslashes), as JSON shows Windows paths.
func replacePath(text, dir, repl string) string {
	forms := []string{dir, strings.ReplaceAll(dir, `\`, `/`), strings.ReplaceAll(dir, `\`, `\\`)}
	repl = strings.ReplaceAll(repl, "$", "$$")
	for _, f := range forms {
		if f != "" {
			text = regexp.MustCompile(`(?i)`+regexp.QuoteMeta(f)).ReplaceAllString(text, repl)
		}
	}
	return text
}
