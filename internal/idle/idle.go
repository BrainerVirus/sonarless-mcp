// Package idle stops the shared SonarQube server and MCP container after a
// period without use. Activity is recorded as the mtime of a stamp file
// (touched by MCP requests and scans) plus inbound network traffic to the
// server container (web UI use). One watcher runs per machine, guarded by a
// file lock; it exits once it has stopped the containers.
package idle

import (
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/docker"
	"github.com/BrainerVirus/sonarless-mcp/internal/testmode"
	"github.com/gofrs/flock"
)

const (
	pollEvery = time.Minute
	// webTraffic is the inbound bytes per poll above which the server counts
	// as in use (someone browsing the UI or calling the API directly).
	webTraffic = 64 << 10
)

func stampFile(cfg *config.Config) string { return filepath.Join(cfg.CacheDir, "last-activity") }

// Touch records activity now.
func Touch(cfg *config.Config) {
	p := stampFile(cfg)
	now := time.Now()
	if err := os.Chtimes(p, now, now); err != nil {
		_ = os.MkdirAll(cfg.CacheDir, 0o755)
		_ = os.WriteFile(p, nil, 0o644)
	}
}

// Last returns the time of the last recorded activity (zero if never).
func Last(cfg *config.Config) time.Time {
	fi, err := os.Stat(stampFile(cfg))
	if err != nil {
		return time.Time{}
	}
	return fi.ModTime()
}

// Keepalive touches the stamp every interval until ctx ends; for long scans.
func Keepalive(ctx context.Context, cfg *config.Config) {
	Touch(cfg)
	t := time.NewTicker(pollEvery)
	defer t.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-t.C:
			Touch(cfg)
		}
	}
}

// EnsureWatcher starts the background watcher if idle stop is enabled and
// none is running. It never blocks on the watcher.
func EnsureWatcher(cfg *config.Config) error {
	timeout, _ := cfg.IdleTimeout()
	if timeout == 0 {
		return nil
	}
	if err := os.MkdirAll(cfg.CacheDir, 0o755); err != nil {
		return err
	}
	lock := flock.New(filepath.Join(cfg.CacheDir, "watcher.lock"))
	ok, err := lock.TryLock()
	if err != nil {
		return err
	}
	if !ok {
		return nil // a watcher already holds it
	}
	_ = lock.Unlock() // the child takes it; a race just means it exits early

	return Spawn(cfg, "watcher.log", "daemon")
}

// Spawn starts this executable with args as a detached background process
// (own session, no console, stdio to a log in the cache dir), so it outlives
// the MCP client that triggered it and never holds the client's pipes.
func Spawn(cfg *config.Config, logName string, args ...string) error {
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	return SpawnExe(exe, cfg, logName, args...)
}

// SpawnExe is Spawn for a given executable: a long-lived process whose own
// binary was replaced (self-update) passes the path it was started from.
func SpawnExe(exe string, cfg *config.Config, logName string, args ...string) error {
	if testmode.Active() {
		if TestSpawn != nil {
			return TestSpawn(exe, logName, args...)
		}
		if isSelf(exe) {
			return fmt.Errorf("refusing to spawn the test binary (%s %s) from %s: set idle.TestSpawn or replace the caller's spawner",
				filepath.Base(exe), strings.Join(args, " "), spawnCaller())
		}
	}
	if err := os.MkdirAll(cfg.CacheDir, 0o755); err != nil {
		return err
	}
	logf, err := os.OpenFile(filepath.Join(cfg.CacheDir, logName), os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o644)
	if err != nil {
		return err
	}
	defer logf.Close()
	cmd := exec.Command(exe, args...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = nil, logf, logf
	detach(cmd)
	return start(cmd)
}

// TestSpawn, when a test sets it, replaces every detached spawn. Without it
// a test binary refuses to spawn itself: the child would re-run the suite,
// which spawns again. Production never sets it.
var TestSpawn func(exe, logName string, args ...string) error

// isSelf reports whether exe is the running binary.
func isSelf(exe string) bool {
	self, err := os.Executable()
	if err != nil {
		return true // unknown: treat as self
	}
	if self == exe {
		return true
	}
	a, err1 := os.Stat(self)
	b, err2 := os.Stat(exe)
	return err1 == nil && err2 == nil && os.SameFile(a, b)
}

// spawnCaller names the function that asked for the spawn
// ("mcp.EnsureGateway"), for the refusal.
func spawnCaller() string {
	pcs := make([]uintptr, 16)
	frames := runtime.CallersFrames(pcs[:runtime.Callers(2, pcs)])
	for {
		f, more := frames.Next()
		name := f.Function[strings.LastIndex(f.Function, "/")+1:]
		if name != "idle.Spawn" && name != "idle.SpawnExe" {
			return name
		}
		if !more {
			return "unknown"
		}
	}
}

// start starts a detached cmd and reaps it when it exits, so a long-lived
// spawner (the MCP shim) never keeps an exited daemon as a <defunct> child.
func start(cmd *exec.Cmd) error {
	if err := cmd.Start(); err != nil {
		return err
	}
	go func() { _ = cmd.Wait() }()
	return nil
}

// Watch runs the watcher loop in the foreground (the `daemon` command).
// stop is called once the idle timeout passes.
func Watch(ctx context.Context, cfg *config.Config, containers []string, stop func(context.Context) error, log io.Writer) error {
	timeout, _ := cfg.IdleTimeout()
	if timeout == 0 {
		return nil
	}
	lock := flock.New(filepath.Join(cfg.CacheDir, "watcher.lock"))
	ok, err := lock.TryLock()
	if err != nil || !ok {
		return err // another watcher owns the job
	}
	defer lock.Unlock()
	fmt.Fprintf(log, "%s watcher started (pid %d, idle timeout %s)\n", time.Now().Format(time.RFC3339), os.Getpid(), timeout)

	server := containers[0]
	lastRx := int64(-1)
	if Last(cfg).IsZero() {
		Touch(cfg)
	}
	for {
		anyRunning := false
		for _, name := range containers {
			if c, err := docker.Inspect(ctx, name); err == nil && c.Running() {
				anyRunning = true
			}
		}
		if !anyRunning {
			fmt.Fprintf(log, "%s nothing running; watcher exiting\n", time.Now().Format(time.RFC3339))
			return nil
		}
		if rx, err := inboundBytes(ctx, server); err == nil {
			if lastRx >= 0 && rx-lastRx > webTraffic {
				Touch(cfg)
			}
			lastRx = rx
		}
		if idle := time.Since(Last(cfg)); idle >= timeout {
			fmt.Fprintf(log, "%s idle for %s; stopping %s\n", time.Now().Format(time.RFC3339), idle.Round(time.Second), strings.Join(containers, ", "))
			return stop(ctx)
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(pollEvery):
		}
	}
}

// inboundBytes reads the container's received bytes from `docker stats`.
func inboundBytes(ctx context.Context, name string) (int64, error) {
	out, err := docker.Run(ctx, "stats", "--no-stream", "--format", "{{.NetIO}}", name)
	if err != nil {
		return 0, err
	}
	in, _, _ := strings.Cut(out, "/")
	return parseSize(strings.TrimSpace(in))
}

// parseSize parses docker's human sizes: "1.5kB", "3.2MB", "12B", "1GiB".
func parseSize(s string) (int64, error) {
	units := []struct {
		suffix string
		mult   float64
	}{{"KiB", 1 << 10}, {"MiB", 1 << 20}, {"GiB", 1 << 30}, {"TiB", 1 << 40},
		{"kB", 1e3}, {"KB", 1e3}, {"MB", 1e6}, {"GB", 1e9}, {"TB", 1e12}, {"B", 1}}
	for _, u := range units {
		if strings.HasSuffix(s, u.suffix) {
			f, err := strconv.ParseFloat(strings.TrimSuffix(s, u.suffix), 64)
			if err != nil {
				return 0, err
			}
			return int64(f * u.mult), nil
		}
	}
	return 0, fmt.Errorf("unknown size %q", s)
}
