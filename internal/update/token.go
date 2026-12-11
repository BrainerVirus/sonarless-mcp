package update

import (
	"bytes"
	"context"
	"os"
	"os/exec"
	"strings"
	"sync"
	"time"
)

// TokenEnv and GitHubTokenEnv name the variables a GitHub token is read
// from, in that order. A token raises the REST API's limit from 60 requests
// an hour per IP address to 5,000 per account; any account can read public
// releases.
const (
	TokenEnv       = "GH_TOKEN"
	GitHubTokenEnv = "GITHUB_TOKEN"
)

// ghTimeout bounds `gh auth token`: a token is a convenience, never a wait.
const ghTimeout = time.Second

// DefaultToken returns the GitHub token for api.github.com: $GH_TOKEN, else
// $GITHUB_TOKEN, else the GitHub CLI's (asked once per process), else ""
// (unauthenticated). The token is only ever sent to the REST API root, never
// logged or printed.
func DefaultToken(ctx context.Context) string {
	return ResolveToken(ctx, os.Getenv, cachedGHToken)
}

// ResolveToken picks the token: GH_TOKEN, then GITHUB_TOKEN from getenv,
// then gh; blank values are skipped and gh is asked only when both are.
func ResolveToken(ctx context.Context, getenv func(string) string, gh func(context.Context) string) string {
	for _, k := range []string{TokenEnv, GitHubTokenEnv} {
		if t := strings.TrimSpace(getenv(k)); t != "" {
			return t
		}
	}
	if gh == nil {
		return ""
	}
	return gh(ctx)
}

var ghCache struct {
	sync.Mutex
	done  bool
	token string
}

// cachedGHToken is GHToken asked once per process; an answer cut short by
// ctx is not kept.
func cachedGHToken(ctx context.Context) string {
	ghCache.Lock()
	defer ghCache.Unlock()
	if ghCache.done {
		return ghCache.token
	}
	t := GHToken(ctx)
	if ctx.Err() == nil {
		ghCache.done, ghCache.token = true, t
	}
	return t
}

// GHToken returns the token of the GitHub CLI's github.com login
// (`gh auth token --hostname github.com`), or "" when gh is not installed,
// not logged in, or takes longer than a second. Its output is never shown.
func GHToken(ctx context.Context) string {
	gh, err := exec.LookPath("gh")
	if err != nil {
		return ""
	}
	ctx, cancel := context.WithTimeout(ctx, ghTimeout)
	defer cancel()
	cmd := exec.CommandContext(ctx, gh, "auth", "token", "--hostname", "github.com")
	var out bytes.Buffer
	cmd.Stdout = &out
	cmd.WaitDelay = 500 * time.Millisecond // a child left holding stdout must not stall us
	if err := cmd.Run(); err != nil {
		return ""
	}
	t := strings.TrimSpace(out.String())
	if t == "" || strings.ContainsAny(t, " \t\r\n") {
		return ""
	}
	return t
}
