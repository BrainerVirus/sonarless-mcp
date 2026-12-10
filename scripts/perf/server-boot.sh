#!/usr/bin/env bash
# server-boot.sh <label> <restarts> [docker run args...] [-- command...]:
# recreate the perftest SonarQube container the way sonarless-mcp creates it
# (same network, port, volumes) plus the given docker run args (say
# -e SONAR_WEB_JAVAADDITIONALOPTS=...), wait for /api/system/status UP, then
# stop and start it <restarts> times, timing `docker start` to UP each time
# (the restart after an idle stop). After each UP it waits 20 s and records the
# RSS of the launcher and the Elasticsearch, web and compute-engine JVMs.
# Anything after `--` replaces the image's command (the launcher's java line).
# Prints one line per start and the medians. Source env.sh first.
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
label=$1 restarts=$2
shift 2
runargs=() cmd=()
while [ $# -gt 0 ]; do
  if [ "$1" = -- ]; then
    shift
    cmd=("$@")
    break
  fi
  runargs+=("$1")
  shift
done
L="$PERF_DIR/logs/$label"
C="$SONARLESS_INSTANCE-server"
V="${SONARLESS_SONARQUBE_VERSION:-26.6.0.123539-community}"
heaps=(-e "SONAR_WEB_JAVAOPTS=-Xmx${SONARLESS_WEB_HEAP:-256m} -Xms128m -XX:+HeapDumpOnOutOfMemoryError"
  -e "SONAR_CE_JAVAOPTS=-Xmx${SONARLESS_CE_HEAP:-384m} -Xms128m -XX:+HeapDumpOnOutOfMemoryError"
  -e "SONAR_SEARCH_JAVAOPTS=-Xmx${SONARLESS_SEARCH_HEAP:-256m} -Xms${SONARLESS_SEARCH_HEAP:-256m} -XX:MaxDirectMemorySize=256m -XX:+HeapDumpOnOutOfMemoryError")
mkdir -p "$L"
url="http://localhost:$SONARLESS_SERVER_PORT/api/system/status"

# waitup prints the seconds from $1 (date +%s.%N) to status UP.
waitup() {
  local t0=$1 i
  for i in $(seq 1 2400); do
    if curl -s -m 2 "$url" 2>/dev/null | grep -q '"status":"UP"'; then
      echo "$(date +%s.%N) - $t0" | bc
      return 0
    fi
    sleep 0.25
  done
  echo "not UP after 600 s" >&2
  return 1
}

# rss prints the RSS in MiB of the launcher, es, web and ce JVMs.
rss() {
  docker exec "$C" sh -c '
    for p in $(pgrep java); do
      a=$(tr "\0" " " </proc/$p/cmdline)
      case "$a" in
      *CliToolLauncher*) n=escli ;; *-Des.networkaddress*) n=es ;; *WebServer*) n=web ;; *CeServer*) n=ce ;; *sonarqube.jar*) n=app ;; *) n=other ;;
      esac
      echo "$n=$(awk "/VmRSS/{printf \"%d\", \$2/1024}" /proc/$p/status)"
    done' | sort | tr '\n' ' '
}

docker rm -fv "$C" >/dev/null 2>&1 || true
t0=$(date +%s.%N)
docker run -d --name "$C" --network "$SONARLESS_INSTANCE" \
  -p "127.0.0.1:$SONARLESS_SERVER_PORT:9000" \
  -v "$C-$V-data:/opt/sonarqube/data" -v "$C-$V-extensions:/opt/sonarqube/extensions" -v "$C-$V-logs:/opt/sonarqube/logs" \
  "${heaps[@]}" "${runargs[@]}" "sonarqube:$V" "${cmd[@]}" >/dev/null
up=$(waitup "$t0")
sleep 20
echo "$label create up_s=$up $(rss)" | tee "$L/boot.txt"
for i in $(seq 1 "$restarts"); do
  docker stop -t 60 "$C" >/dev/null
  t0=$(date +%s.%N)
  docker start "$C" >/dev/null
  up=$(waitup "$t0")
  sleep 20
  echo "$label restart$i up_s=$up $(rss)" | tee -a "$L/boot.txt"
done
python3 -I - "$L/boot.txt" <<'PY'
import re, statistics, sys
rows = [l for l in open(sys.argv[1]) if " restart" in l]
if rows:
    keys = ["up_s", "app", "escli", "es", "web", "ce"]
    vals = {k: [float(m.group(1)) for l in rows for m in [re.search(r"\b%s=([\d.]+)" % k, l)] if m] for k in keys}
    print(" ".join(f"median_{k}={statistics.median(v):.1f}" + (f"({min(v):.1f}-{max(v):.1f})" if k == "up_s" else "")
                   for k, v in vals.items() if v))
PY
