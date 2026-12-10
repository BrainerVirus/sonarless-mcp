package remote

import (
	"context"
	"sync"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// ProjectsTTL is how long a remote's project list (up to MaxProjects, up to
// ten requests) is reused for key lookups and hints.
const ProjectsTTL = 5 * time.Minute

var now = time.Now // the cache's clock; tests move it

// projectList is one remote's cached project list.
type projectList struct {
	at        time.Time // when refs was listed; zero: never
	refs      []sonar.ProjectRef
	truncated bool
	loading   chan struct{} // closed when the running listing ends; nil when none runs
}

var (
	listsMu sync.Mutex
	lists   = map[string]*projectList{}
)

// listKey identifies a remote by URL and credentials: another token may see
// other projects. It lives only in this process's memory.
func listKey(c *sonar.Client) string { return c.BaseURL + "\x00" + c.User + "\x00" + c.Pass }

// projects lists the remote's projects, reusing a listing younger than
// ProjectsTTL. Concurrent callers share one listing; a failed listing is not
// kept, so the next caller tries again.
func projects(ctx context.Context, c *sonar.Client) ([]sonar.ProjectRef, bool, error) {
	key := listKey(c)
	for {
		listsMu.Lock()
		l := lists[key]
		if l == nil {
			l = &projectList{}
			lists[key] = l
		}
		if !l.at.IsZero() && now().Sub(l.at) < ProjectsTTL {
			refs, truncated := l.refs, l.truncated
			listsMu.Unlock()
			return refs, truncated, nil
		}
		if l.loading == nil {
			done := make(chan struct{})
			l.loading = done
			listsMu.Unlock()
			refs, truncated, err := c.Projects(ctx, MaxProjects)
			listsMu.Lock()
			if err == nil {
				l.at, l.refs, l.truncated = now(), refs, truncated
			}
			l.loading = nil
			close(done)
			listsMu.Unlock()
			return refs, truncated, err
		}
		wait := l.loading
		listsMu.Unlock()
		select {
		case <-wait: // listed (or failed): look again
		case <-ctx.Done():
			return nil, false, ctx.Err()
		}
	}
}

// ForgetProjects drops the remote's cached project list, so the next lookup
// lists it again (e.g. after a key it named is gone).
func ForgetProjects(c *sonar.Client) {
	listsMu.Lock()
	defer listsMu.Unlock()
	if l := lists[listKey(c)]; l != nil {
		l.at = time.Time{}
	}
}
