#!/usr/bin/env bash
# server-mem.sh <label> <repo-copy> <projectKey>: the RSS of each SonarQube
# JVM (launcher, Elasticsearch launcher, Elasticsearch, web, compute engine)
# idle, at its peak during a scan of a COPY of a repo, and at its peak during
# the issue-search burst of es-burst.sh, sampled every 2 s; plus the scan's
# wall time, the compute engine's time and the OutOfMemoryError / GC overhead
# lines in the logs. Run it on a server that was started for it (server-boot.sh
# with the spec label sonarless-mcp gave it, so `scan` does not recreate it).
# Source env.sh first.
set -euo pipefail
: "${PERF_DIR:?source scripts/perf/env.sh first}"
# Re-check the isolation here, not only in env.sh: never touch a real install.
case "${SONARLESS_INSTANCE:-}" in
*perftest*) ;;
*)
  echo "$(basename "$0"): SONARLESS_INSTANCE must contain perftest; source scripts/perf/env.sh first" >&2
  exit 1
  ;;
esac
case "${SONARLESS_HOME:-}" in
"$PERF_DIR"/*) ;;
*)
  echo "$(basename "$0"): SONARLESS_HOME must be under PERF_DIR; source scripts/perf/env.sh first" >&2
  exit 1
  ;;
esac
label=$1 repo=$2 key=$3
L="$PERF_DIR/logs/$label"
C="$SONARLESS_INSTANCE-server"
mkdir -p "$L"
sample() {
  docker exec "$C" sh -c '
    for p in $(pgrep java); do
      a=$(tr "\0" " " </proc/$p/cmdline)
      case "$a" in
      *CliToolLauncher*) n=escli ;; *-Des.networkaddress*) n=es ;; *WebServer*) n=web ;; *CeServer*) n=ce ;; *sonarqube.jar*) n=app ;; *) n=other ;;
      esac
      echo "$n=$(awk "/VmRSS/{printf \"%d\", \$2/1024}" /proc/$p/status)"
    done' | sort | tr '\n' ' '
  echo
}
sample >"$L/idle.txt"
(while true; do sample; sleep 2; done) >"$L/scan-rss.txt" 2>/dev/null &
sp=$!
s=$(date +%s.%N)
rc=0
"$SONARLESS_BIN" scan "$repo" >"$L/scan.out" 2>&1 || rc=$?
e=$(date +%s.%N)
sleep 4
kill "$sp" 2>/dev/null || true
wait "$sp" 2>/dev/null || true
(while true; do sample; sleep 2; done) >"$L/burst-rss.txt" 2>/dev/null &
sp=$!
"$(dirname "$0")/es-burst.sh" "$label-burst" "$key" >"$L/burst.out" 2>&1 || true
kill "$sp" 2>/dev/null || true
wait "$sp" 2>/dev/null || true
curl -s -u "${SONARLESS_ADMIN_USER:-admin}:${SONARLESS_ADMIN_PASS:-admin}" \
  "http://localhost:$SONARLESS_SERVER_PORT/api/ce/activity?ps=1" >"$L/ce-activity.json"
oom=$(docker exec "$C" sh -c 'grep -v "JVM arguments" /opt/sonarqube/logs/es.log /opt/sonarqube/logs/ce.log /opt/sonarqube/logs/web.log | grep -ciE "OutOfMemoryError|GC overhead|CircuitBreakingException" || true')
python3 -I - "$L" "$label" "$rc" "$(echo "$e - $s" | bc)" "$oom" <<'PY'
import json, re, sys
L, label, rc, wall, oom = sys.argv[1:]
def rows(f):
    return [dict((k, int(v)) for k, v in re.findall(r"(\w+)=(\d+)", l)) for l in open(f"{L}/{f}") if "=" in l]
idle = rows("idle.txt")[0]
scan, burst = rows("scan-rss.txt"), rows("burst-rss.txt")
peak = lambda rs, k: max((r.get(k, 0) for r in rs), default=0)
tasks = json.load(open(L + "/ce-activity.json")).get("tasks", [])
ce = tasks[0].get("executionTimeMs") if tasks else None
b = open(L + "/burst.out").read().strip().splitlines()
print(f"{label} rc={rc} wall_s={float(wall):.1f} ce_ms={ce} oom_lines={oom} burst=[{b[-1] if b else ''}]")
for k in ["app", "escli", "es", "web", "ce"]:
    print(f"  {k:5} idle={idle.get(k, 0)} scan_peak={peak(scan, k)} burst_peak={peak(burst, k)}")
print(f"  total idle={sum(idle.values())} scan_peak_sum={max(sum(r.values()) for r in scan)} burst_peak_sum={max(sum(r.values()) for r in burst)}")
PY
