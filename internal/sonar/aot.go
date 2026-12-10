package sonar

// JDK AOT caches (JEP 483, 514, 515) for SonarQube's web server and compute
// engine, measured in docs/performance.md. Each JVM of a start without a
// cache runs in training mode (-XX:AOTCacheOutput) and writes its cache when
// it exits, that is when the server stops (an idle stop, `stop`); the next
// start maps it (-XX:AOTCache). The choice is made inside the container at
// every start by a wrapper around the image's entrypoint, so a cache never
// needs a recreated container and a start never waits for one. Elasticsearch
// gets none: it patches java.base, which turns class-data sharing off.
//
// The caches live in the server's data volume, named by a key of the image
// and the JVM options; the wrapper removes any other. The JVM checks a cache
// against itself (JDK, options, class path, jar times) and, with
// -XX:+VerifySharedSpaces, its checksum, and runs without it when it does not
// fit. After each start sonarless-mcp checks that the web server mapped the
// cache it was offered; a rejected cache is removed so the next stop trains
// again, and a second rejection in a row turns the caches off for a day.

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"strings"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/docker"
)

const (
	// aotDir holds the caches, in the data volume (per SonarQube version).
	aotDir = "/opt/sonarqube/data/sonarless-aot"
	// aotKeyEnv carries the cache key into the container.
	aotKeyEnv = "SQ_AOT_KEY"
	// aotStopTimeout is the container's docker stop grace period. A training
	// JVM writes its cache as it exits (about 5 s for the compute engine and
	// 13 s for the web server, one after the other); Docker's default 10 s
	// would kill the dump, and SonarQube's own graceful stop as well.
	aotStopTimeout = "120"
	// aotOffFor is how long a cache the JVM rejected twice in a row is left
	// off; aotScript and checkAOT both use it.
	aotOffFor = 24 * time.Hour
)

// AOT cache states, as `status` reports them.
const (
	AOTDisabled = "disabled" // SONARLESS_SERVER_AOT=false
	AOTTraining = "training" // no cache yet: the JVMs write one when the server stops
	AOTUsed     = "used"     // the running web server mapped its cache
	AOTOff      = "off"      // rejected twice in a row: off for a day
	AOTUnknown  = "unknown"  // the server is not running or could not be read
)

// aotKey names the caches of one image and one set of web and compute
// engine options: a cache only fits the JVM and jars it was written by.
func aotKey(imageID string, opts []string) string {
	id := strings.TrimPrefix(imageID, "sha256:")
	if len(id) > 12 {
		id = id[:12]
	}
	h := sha256.Sum256([]byte(id + "\x00" + strings.Join(opts, "\x00")))
	return hex.EncodeToString(h[:6])
}

// aotScript wraps the image's entrypoint (bash, like the image's own). For
// each of web and ce it maps a cache that exists, or trains one, through
// SonarQube's SONAR_<PROCESS>_JAVAADDITIONALOPTS. It first removes everything
// in the dir but this key's caches and markers: other keys' caches and the
// .config files a killed training leaves. <key>.off (two rejections in a row)
// turns both off for aotOffFor.
const aotScript = `set -u
d=${AOT_DIR:-` + aotDir + `} k=$` + aotKeyEnv + `
if mkdir -p "$d" 2>/dev/null; then
  for f in "$d"/* "$d"/.[!.]*; do
    [ -e "$f" ] || continue
    case "${f##*/}" in "$k-web.aot" | "$k-ce.aot" | "$k.off" | "$k.rejected") ;; *) rm -rf "$f" ;; esac
  done
  if [ -e "$d/$k.off" ] && [ -n "$(find "$d/$k.off" -mmin +1440 2>/dev/null)" ]; then
    rm -f "$d/$k.off" "$d/$k.rejected"
  fi
  if [ ! -e "$d/$k.off" ]; then
    for p in web ce; do
      f="$d/$k-$p.aot"
      if [ -s "$f" ]; then
        o="-XX:AOTCache=$f -XX:+VerifySharedSpaces"
      else
        rm -f "$f"
        o="-XX:AOTCacheOutput=$f"
      fi
      if [ "$p" = web ]; then export SONAR_WEB_JAVAADDITIONALOPTS="$o"; else export SONAR_CE_JAVAADDITIONALOPTS="$o"; fi
    done
  fi
fi
exec ${AOT_ENTRYPOINT:-/opt/sonarqube/docker/entrypoint.sh}
`

// aotProbe runs in the started container: it prints the state of the web
// server's cache. With a cache on disk the web server (up by now) must map it.
const aotProbe = `d=` + aotDir + ` k=$` + aotKeyEnv + `
[ -e "$d/$k.off" ] && { echo off; exit 0; }
[ -s "$d/$k-web.aot" ] || { echo training; exit 0; }
if grep -l -F "$d/$k-web.aot" /proc/[0-9]*/maps >/dev/null 2>&1; then echo used; else echo rejected; fi
`

// aotOn reports whether the server container uses the AOT caches.
func (s *Server) aotOn() bool { return s.Cfg.Bool(config.ServerAOT) }

// aotRunArgs are the docker run arguments before the image (key, stop grace
// period, entrypoint) and after it (the wrapper script), nil with the caches off.
func (s *Server) aotRunArgs(ctx context.Context) (before, after []string) {
	if !s.aotOn() {
		return nil, nil
	}
	id := docker.ImageID(ctx, s.Cfg.ServerImage())
	if id == "" { // not pulled yet: the run pulls it, and the tag stands for it
		id = s.Cfg.ServerImage()
	}
	before = []string{"--stop-timeout", aotStopTimeout,
		"-e", aotKeyEnv + "=" + aotKey(id, s.Cfg.ServerJavaOpts()),
		"--entrypoint", "bash"}
	return before, []string{"-c", aotScript}
}

// aotSpec joins the container spec: turning the caches on or off, or a new
// wrapper, recreates the container (data kept).
func (s *Server) aotSpec() string {
	if !s.aotOn() {
		return ""
	}
	h := sha256.Sum256([]byte(aotScript))
	return "aot-" + hex.EncodeToString(h[:4])
}

// aotState reads the running server's cache state ("" with the caches off).
func (s *Server) aotState(ctx context.Context) string {
	if !s.aotOn() {
		return ""
	}
	out, status, err := docker.Exec(ctx, s.name(), "sh", "-c", aotProbe)
	if err != nil || status != 0 {
		return AOTUnknown
	}
	return strings.TrimSpace(out)
}

// checkAOT runs after the server is UP. A cache on disk that the web server
// did not map was rejected by its JVM: it is removed, so the next stop trains
// again, and a second rejection in a row turns the caches off for a day.
// A mapped cache clears the rejection mark.
func (s *Server) checkAOT(ctx context.Context) {
	var script string
	switch s.aotState(ctx) {
	case AOTUsed:
		script = `rm -f "` + aotDir + `/$` + aotKeyEnv + `.rejected"`
	case "rejected":
		script = `d=` + aotDir + ` k=$` + aotKeyEnv + `
rm -f "$d/$k-web.aot" "$d/$k-ce.aot"
if [ -e "$d/$k.rejected" ]; then touch "$d/$k.off"; else touch "$d/$k.rejected"; fi`
		s.logf("SonarQube's web server did not use its AOT cache; it is written again when the server stops (%s)", config.ServerAOT)
	default:
		return
	}
	_, _, _ = docker.Exec(ctx, s.name(), "sh", "-c", script)
}

// AOTStatus describes the running server's AOT caches for `status`.
func (s *Server) AOTStatus(ctx context.Context) string {
	if !s.aotOn() {
		return AOTDisabled + ": " + config.ServerAOT + "=false"
	}
	c, err := docker.Inspect(ctx, s.name())
	if err != nil || !c.Running() {
		return AOTUnknown + ": the server is not running"
	}
	if c.Labels[LabelSpec] != s.spec() {
		return AOTUnknown + ": the server runs with other settings; the next start recreates it"
	}
	switch st := s.aotState(ctx); st {
	case AOTUsed:
		return AOTUsed
	case AOTTraining:
		return AOTTraining + ": the web server and compute engine write their caches when the server stops; used from the next start"
	case AOTOff:
		return AOTOff + fmt.Sprintf(": the JVM rejected the cache twice in a row; tried again after %s", aotOffFor)
	case "rejected":
		return "rejected: the web server did not map its cache; written again at the next stop"
	default:
		return AOTUnknown
	}
}
