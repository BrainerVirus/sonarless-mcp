package remote

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// SetProjectKey saves that the workspace project localKey is remoteKey on
// the remote name; remoteKey == localKey (or "") removes the mapping.
func SetProjectKey(cfg *config.Config, name, localKey, remoteKey string) error {
	unlock, err := sonar.LockFile(cfg.CacheDir, "remotes.lock")
	if err != nil {
		return err
	}
	defer unlock()
	rs, err := Load(cfg)
	if err != nil {
		return err
	}
	for i := range rs {
		if rs[i].Name != name {
			continue
		}
		if remoteKey == "" || remoteKey == localKey {
			delete(rs[i].Projects, localKey)
		} else {
			if rs[i].Projects == nil {
				rs[i].Projects = map[string]string{}
			}
			rs[i].Projects[localKey] = remoteKey
		}
		return save(cfg, rs)
	}
	return fmt.Errorf("no remote named %q", name)
}

// --- when a project was last synced from a remote ---

// Sync times are state, not settings: they live in the cache dir, so
// remotes.json (kept in dotfiles, watched by running MCP sessions) doesn't
// change on every sync.
func syncFile(cfg *config.Config) string { return filepath.Join(cfg.CacheDir, "remote-syncs.json") }

func loadSyncs(cfg *config.Config) map[string]map[string]time.Time {
	out := map[string]map[string]time.Time{}
	if b, err := os.ReadFile(syncFile(cfg)); err == nil {
		_ = json.Unmarshal(b, &out)
	}
	return out
}

// MarkSynced records that the workspace project localKey was just synced
// from the remote name.
func MarkSynced(cfg *config.Config, name, localKey string, at time.Time) error {
	unlock, err := sonar.LockFile(cfg.CacheDir, "remotes.lock")
	if err != nil {
		return err
	}
	defer unlock()
	all := loadSyncs(cfg)
	if all[name] == nil {
		all[name] = map[string]time.Time{}
	}
	all[name][localKey] = at.UTC()
	b, _ := json.MarshalIndent(all, "", "  ")
	tmp := syncFile(cfg) + ".tmp"
	if err := os.WriteFile(tmp, append(b, '\n'), 0o644); err != nil {
		return err
	}
	return os.Rename(tmp, syncFile(cfg))
}

// LastSynced is when the workspace project localKey was last synced from
// the remote name (zero: never).
func LastSynced(cfg *config.Config, name, localKey string) time.Time {
	return loadSyncs(cfg)[name][localKey]
}

// --- finding the project on a remote ---

// MaxProjects bounds how many of a remote's projects are listed to find a
// close key (ten pages of 500).
const MaxProjects = 5000

// MaxSuggestions is how many close keys a hint names.
const MaxSuggestions = 5

// How a Resolution found the key.
const (
	FoundMapped  = "mapped"  // the saved mapping (remote sync --key)
	FoundSame    = "same"    // the remote knows the detected key itself
	FoundMatched = "matched" // the only strong match among the remote's projects
)

// Resolution is where a workspace project is on a remote.
type Resolution struct {
	Key   string // key to use there; "" when not found
	Found string // one of the Found* constants when Key is set
	// Suggestions are the closest keys there, best first, when Key is "" (or
	// the saved mapping is gone).
	Suggestions []string
	// MappedMissing is the saved key, when the remote doesn't know it (any more).
	MappedMissing string
	// Truncated: the remote has more than MaxProjects projects; the rest
	// weren't compared.
	Truncated bool
}

// Resolve finds the workspace project on a remote: the saved mapping (key),
// else localKey, else the only strong match among the remote's projects
// (see Match). dir is the project directory's name, a second hint.
func Resolve(ctx context.Context, c *sonar.Client, mapped, localKey, dir string) (Resolution, error) {
	var res Resolution
	if mapped != "" && mapped != localKey {
		ok, err := c.HasProject(ctx, mapped)
		if err != nil {
			return res, err
		}
		if ok {
			return Resolution{Key: mapped, Found: FoundMapped}, nil
		}
		res.MappedMissing = mapped
	}
	ok, err := c.HasProject(ctx, localKey)
	if err != nil {
		return res, err
	}
	if ok {
		return Resolution{Key: localKey, Found: FoundSame, MappedMissing: res.MappedMissing}, nil
	}
	refs, truncated, err := projects(ctx, c)
	if err != nil {
		return res, err
	}
	res.Truncated = truncated
	strong, near := Match(refs, localKey, dir)
	if len(strong) == 1 && res.MappedMissing == "" {
		res.Key, res.Found = strong[0], FoundMatched
		return res, nil
	}
	res.Suggestions = append(strong, near...)
	if len(res.Suggestions) > MaxSuggestions {
		res.Suggestions = res.Suggestions[:MaxSuggestions]
	}
	return res, nil
}

// Suggest lists the keys on a remote closest to key (and dir), best first;
// for a hint after a call with a key the remote doesn't know. The project
// list is shared with Resolve and reused for ProjectsTTL.
func Suggest(ctx context.Context, c *sonar.Client, key, dir string) ([]string, error) {
	refs, _, err := projects(ctx, c)
	if err != nil {
		return nil, err
	}
	strong, near := Match(refs, key, dir)
	out := append(strong, near...)
	if len(out) > MaxSuggestions {
		out = out[:MaxSuggestions]
	}
	return out, nil
}

// minStrongLen is the shortest normalized form a strong match may rest on,
// so "ui" or "app" never auto-picks a project.
const minStrongLen = 4

// nearScore is the lowest similarity (0..1) a suggestion needs.
const nearScore = 0.6

// Match compares a remote's projects with the workspace's detected key and
// directory name. A project is a strong match when, ignoring case and
// everything but letters and digits, its key, the last ":"-segment of its
// key (Maven/Gradle "group:artifact") or its name equals the detected key,
// its last segment or the directory name, and that form has at least
// minStrongLen characters. Near matches (not strong) score at least
// nearScore on edit-distance similarity or containment; both lists are
// best first. Only a single strong match is ever used without asking.
func Match(refs []sonar.ProjectRef, key, dir string) (strong, near []string) {
	want := forms(key, lastSegment(key), dir)
	type scored struct {
		key   string
		score float64
	}
	var ns []scored
	for _, r := range refs {
		have := forms(r.Key, lastSegment(r.Key), r.Name)
		best, exact := 0.0, false
		for _, h := range have {
			for _, w := range want {
				if h == w && len(h) >= minStrongLen {
					exact = true
				}
				best = max(best, similarity(h, w))
			}
		}
		switch {
		case exact:
			strong = append(strong, r.Key)
		case best >= nearScore:
			ns = append(ns, scored{r.Key, best})
		}
	}
	sort.Strings(strong)
	sort.SliceStable(ns, func(i, j int) bool {
		if ns[i].score != ns[j].score {
			return ns[i].score > ns[j].score
		}
		return ns[i].key < ns[j].key
	})
	for _, s := range ns {
		near = append(near, s.key)
	}
	return strong, near
}

// forms normalizes and dedupes names: lowercase letters and digits only.
func forms(names ...string) []string {
	var out []string
	seen := map[string]bool{}
	for _, n := range names {
		var b strings.Builder
		for _, r := range strings.ToLower(n) {
			if (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') {
				b.WriteRune(r)
			}
		}
		if s := b.String(); s != "" && !seen[s] {
			seen[s] = true
			out = append(out, s)
		}
	}
	return out
}

func lastSegment(key string) string {
	if i := strings.LastIndex(key, ":"); i >= 0 {
		return key[i+1:]
	}
	return key
}

// similarity is 1 - edit distance / longer length; a form of at least
// minStrongLen characters contained in the other scores at least 0.75.
func similarity(a, b string) float64 {
	if a == b {
		return 1
	}
	if len(a) > maxKeyLen || len(b) > maxKeyLen {
		return 0
	}
	longer := max(len(a), len(b))
	s := 1 - float64(levenshtein(a, b))/float64(longer)
	short, long := a, b
	if len(short) > len(long) {
		short, long = long, short
	}
	if len(short) >= minStrongLen && strings.Contains(long, short) {
		s = max(s, 0.75)
	}
	return s
}

// maxKeyLen is SonarQube's limit on a project key
// (ComponentKeys.MAX_COMPONENT_KEY_LENGTH). A remote's answer can
// hold longer strings; they are never a close match, and comparing one
// would cost memory and quadratic time for nothing.
const maxKeyLen = 400

// levenshtein is the edit distance of a and b, or the longer length (no
// similarity) when either is longer than maxKeyLen.
func levenshtein(a, b string) int {
	if len(a) > maxKeyLen || len(b) > maxKeyLen {
		return max(len(a), len(b))
	}
	prev := make([]int, len(b)+1)
	cur := make([]int, len(b)+1)
	for j := range prev {
		prev[j] = j
	}
	for i := 1; i <= len(a); i++ {
		cur[0] = i
		for j := 1; j <= len(b); j++ {
			cost := 1
			if a[i-1] == b[j-1] {
				cost = 0
			}
			cur[j] = min(prev[j]+1, cur[j-1]+1, prev[j-1]+cost)
		}
		prev, cur = cur, prev
	}
	return prev[len(b)]
}

// NotFound says that key isn't on the remote name, with the closest keys
// there; callers add how to fix it.
func NotFound(name, key string, res Resolution) string {
	var b strings.Builder
	fmt.Fprintf(&b, "project %q is not on server %q", key, name)
	if res.MappedMissing != "" {
		fmt.Fprintf(&b, " (nor is its saved key %q)", res.MappedMissing)
	}
	if len(res.Suggestions) > 0 {
		fmt.Fprintf(&b, "; closest keys there: %s", strings.Join(res.Suggestions, ", "))
	} else {
		b.WriteString("; no similar key there")
	}
	if res.Truncated {
		fmt.Fprintf(&b, " (only its first %d projects were compared)", MaxProjects)
	}
	return b.String()
}
