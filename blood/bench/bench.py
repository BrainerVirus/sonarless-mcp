#!/usr/bin/env python3
"""Compares the Go, Blood and Rust engines: size, startup, memory, latency and CPU, in alternating runs."""
import json, os, statistics, sys, time
from common import OUT, Engine, Sonar

RUNS = int(sys.argv[1]) if len(sys.argv) > 1 else 15
TICK = os.sysconf("SC_CLK_TCK")


def issues(n):
    return json.dumps({"paging": {"pageIndex": 1, "pageSize": n, "total": n}, "issues": [
        {"key": f"AZ{i:020d}", "rule": "typescript:S3776", "severity": "CRITICAL", "component": f"proj:src/app/module{i % 40}/file{i}.ts", "project": "proj",
         "line": i, "hash": "d41d8cd98f00b204e9800998ecf8427e", "textRange": {"startLine": i, "endLine": i, "startOffset": 4, "endOffset": 31}, "flows": [],
         "status": "OPEN", "message": f"Refactor this function to reduce its Cognitive Complexity from {i} to the 15 \"allowed\".", "effort": "12min", "debt": "12min",
         "author": "dev@example.com", "tags": ["brain-overload"], "creationDate": "2026-01-01T00:00:00+0000", "updateDate": "2026-01-01T00:00:00+0000", "type": "CODE_SMELL",
         "scope": "MAIN", "quickFixAvailable": False, "messageFormattings": [], "codeVariants": [], "cleanCodeAttribute": "FOCUSED", "cleanCodeAttributeCategory": "ADAPTABLE",
         "impacts": [{"softwareQuality": "MAINTAINABILITY", "severity": "HIGH"}], "issueStatus": "OPEN", "prioritizedRule": False} for i in range(1, n + 1)], "components": [], "facets": []})


GATE = json.dumps({"projectStatus": {"status": "OK", "conditions": [{"status": "OK", "metricKey": f"m{i}", "comparator": "GT", "errorThreshold": "0", "actualValue": "0"} for i in range(4)]}})
GATE_PATH, ISSUE_PATH = "/api/qualitygates/project_status", "/api/issues/search"
VARIANTS = {"go": ("goslice", {}), "go GOGC=20": ("goslice", {"GOGC": "20"}), "blood": ("bloodslice", {}), "rust": ("rustslice", {})}


def cpu(engine):
    with open(f"/proc/{engine.proc.pid}/stat") as f:
        fields = f.read().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / TICK * 1e3


def timed(engine, tool, args, n):
    out, before = [], cpu(engine)
    for _ in range(n):
        t = time.perf_counter()
        reply = engine.call(tool, args)
        out.append((time.perf_counter() - t) * 1e3)
        assert b'"isError":false' in reply, reply[:300]
    return statistics.median(out), (cpu(engine) - before) / n


def run(binary, env, sonar, small, big):
    r = {}
    t = time.perf_counter()
    e = Engine(f"{OUT}/{binary}", sonar.url, **env)
    e.rpc("initialize", {"protocolVersion": "2025-06-18"})
    r["initialize answered (ms)"] = (time.perf_counter() - t) * 1e3
    e.rpc("tools/list")
    sonar.set(small)
    e.call("get_project_quality_gate_status", {"projectKey": "p"})
    r["private memory after first call (MiB)"] = e.private()
    r["RSS after first call (MiB)"] = e.status("VmRSS") / 1024
    r["small call (ms)"], r["small call CPU (ms)"] = timed(e, "get_project_quality_gate_status", {"projectKey": "p"}, 2000)
    sonar.set(big)
    r["500-issue call (ms)"], r["500-issue call CPU (ms)"] = timed(e, "search_sonar_issues_in_projects", {"projectKeys": ["p"], "pageSize": 500}, 300)
    r["private memory after session (MiB)"] = e.private()
    r["RSS after session (MiB)"] = e.status("VmRSS") / 1024
    r["peak RSS (MiB)"] = e.status("VmHWM") / 1024
    r["threads"] = e.status("Threads")
    e.close()
    return r


def main():
    sonar = Sonar()
    small = {GATE_PATH: {"status": 200, "body": GATE}}
    big = {ISSUE_PATH: {"status": 200, "body": issues(500)}}
    print(f"500-issue answer: {len(big[ISSUE_PATH]['body']) / 1024:.0f} KiB; {RUNS} alternating runs, median (min to max)\n")
    results = {v: [] for v in VARIANTS}
    for _ in range(RUNS):
        for name, (binary, env) in VARIANTS.items():
            results[name].append(run(binary, env, sonar, small, big))
    sonar.close()
    print("| | " + " | ".join(VARIANTS) + " |\n|---|" + "---|" * len(VARIANTS))
    print("| binary (MiB) | " + " | ".join(f"{os.path.getsize(f'{OUT}/{b}') / 2**20:.2f}" for b, _ in VARIANTS.values()) + " |")
    for k in results["go"][0]:
        cells = []
        for v in VARIANTS:
            xs = [r[k] for r in results[v]]
            cells.append(f"{statistics.median(xs):.3g} ({min(xs):.3g} to {max(xs):.3g})")
        print(f"| {k} | " + " | ".join(cells) + " |")


main()
