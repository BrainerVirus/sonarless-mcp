#!/usr/bin/env python3
"""Sends the same calls to the Go engine and another one and compares answers and SonarQube requests.

Go is the reference. Usage: parity.py [mutated answers per case] [bloodslice|rustslice]
"""
import copy, json, random, sys
from common import OUT, Engine, Sonar

J = json.dumps
ISSUES = {"paging": {"pageIndex": 1, "pageSize": 100, "total": 1}, "issues": [
    {"key": "I1", "rule": "py:S1", "project": "p", "component": "p:a.py", "severity": "MAJOR", "status": "OPEN",
     "message": "Fix <this> & that \u2028 \u00e9 \"q\" \\ \t \u0001 \U0001f600", "cleanCodeAttribute": "CLEAR",
     "cleanCodeAttributeCategory": "INTENTIONAL", "author": "", "creationDate": "2026-01-01T00:00:00+0000",
     "textRange": {"startLine": 3, "endLine": 4, "startOffset": 0, "endOffset": 5}},
    {"key": "I2", "rule": "py:S2", "project": "p", "component": "p", "status": "OPEN", "message": "no range"}]}
MEASURES = {"component": {"key": "p", "name": "P", "qualifier": "TRK", "measures": [
    {"metric": "ncloc", "value": "42", "bestValue": False},
    {"metric": "new_coverage", "periods": [{"index": 1, "value": "80.0", "bestValue": False}]},
    {"metric": "new_lines", "period": {"index": 2, "value": "7"}}, {"metric": "x", "periods": [{"index": 3, "value": "9"}]},
    {"metric": "new_bugs"}]},
    "metrics": [{"key": "ncloc", "name": "Lines", "description": "Non commenting", "domain": "Size", "type": "INT", "hidden": False, "custom": False, "qualitative": False}]}
TREE = {"paging": {"pageIndex": 1, "pageSize": 100, "total": 3}, "components": [
    {"key": "p:a.py", "name": "a.py", "path": "src/a.py", "measures": [{"metric": m, "value": v} for m, v in [
        ("coverage", "50.0"), ("line_coverage", "60"), ("lines_to_cover", "10"), ("branch_coverage", "0.0001"),
        ("duplicated_lines", "12"), ("duplicated_blocks", "1"), ("duplicated_lines_density", "40.0")]]},
    {"key": "p:b.py", "name": "b.py", "measures": [{"metric": "coverage", "value": "33.333333333333336"}, {"metric": "duplicated_lines", "value": "0"}]},
    {"key": "p:c.py", "name": "c.py", "path": "src/c.py", "measures": []}]}
SUMMARY = {"component": {"key": "p", "measures": [{"metric": "duplicated_lines", "value": "12"}, {"metric": "duplicated_lines_density", "value": "5.1"},
                                                  {"metric": "coverage", "value": "75"}, {"metric": "lines_to_cover", "value": "20"}]}}
GATES = {"qualitygates": [{"name": "Sonar way", "isDefault": True, "isBuiltIn": True, "caycStatus": "compliant", "hasStandardConditions": False, "hasMQRConditions": False, "isAiCodeSupported": False},
                          {"id": 7, "name": "Old", "isDefault": False, "isBuiltIn": False, "conditions": [{"id": 1, "metric": "coverage", "op": "LT", "error": "80"}, {"metric": "x", "op": "GT", "error": 1.5}, {"metric": "y"}]}]}
STATUS = {"projectStatus": {"status": "ERROR", "conditions": [{"status": "ERROR", "metricKey": "new_coverage", "comparator": "LT", "errorThreshold": "80", "actualValue": "10.0"}, {"status": "OK", "metricKey": "new_violations", "errorThreshold": "0"}]}}
METRICS = {"metrics": [{"id": "9", "key": "ncloc", "type": "INT", "name": "Lines", "domain": "Size", "direction": -1, "hidden": False, "custom": False}], "total": 90, "p": 2, "ps": 1}
RULE = {"rule": {"key": "python:S1", "repo": "python", "name": "Name", "htmlDesc": "<p>x</p>", "severity": "MAJOR", "type": "CODE_SMELL", "lang": "py", "langName": "Python",
                 "impacts": [{"softwareQuality": "MAINTAINABILITY", "severity": "LOW"}], "descriptionSections": [{"key": "root_cause", "content": "<p>why</p>"}]}, "actives": []}
RANGE = {"startLine": 14, "endLine": 14, "startOffset": 11, "endOffset": 22}
HOTSPOTS = {"paging": {"pageIndex": 1, "pageSize": 100, "total": 1}, "hotspots": [{"key": "H1", "component": "p:a.py", "project": "p", "securityCategory": "weak-cryptography", "vulnerabilityProbability": "LOW",
            "status": "TO_REVIEW", "line": 14, "message": "m", "author": "", "creationDate": "d", "updateDate": "u", "textRange": RANGE, "flows": [], "ruleKey": "python:S4790"}]}
HOTSPOT = {"key": "H1", "component": {"key": "p:a.py", "qualifier": "FIL"}, "project": {"key": "p"}, "rule": {"key": "python:S4790", "name": "Hash", "securityCategory": "weak-cryptography", "vulnerabilityProbability": "LOW", "riskDescription": "r"},
           "status": "TO_REVIEW", "line": 14, "message": "m", "creationDate": "d", "updateDate": "u", "textRange": RANGE, "comment": [{"key": "c"}], "comments": [{"key": "c", "login": "l", "htmlText": "h", "markdown": "m", "updatable": True, "createdAt": "d"}],
           "canChangeStatus": True, "flows": [{"locations": [{"component": "p:a.py", "msg": "here"}, {"textRange": RANGE}]}, {}]}
DUPS = {"duplications": [{"blocks": [{"from": 1, "size": 17, "_ref": "2"}, {"from": 3, "size": 17, "_ref": "1"}, {"from": 5, "size": 1, "_ref": "9"}]}],
        "files": {"2": {"key": "p:b.py", "name": "b.py"}, "1": {"key": "p:a.py", "name": "a.py"}}}
LINES = {"sources": [{"line": 1, "code": "x"}, {"line": 2, "code": "x", "lineHits": 3, "conditions": 4, "coveredConditions": 2}, {"line": 3, "code": "x", "lineHits": 0, "conditions": 2}, {"line": 4, "code": "x", "lineHits": 1}]}
BRANCHES = {"branches": [{"name": "main", "isMain": True, "status": {"qualityGateStatus": "OK"}, "analysisDate": "d", "branchId": "b1"}, {"name": "dev", "isMain": False, "status": {"qualityGateStatus": "WEIRD"}, "branchId": "b2"}]}
PRS = {"pullRequests": [{"key": "12", "title": "Fix", "branch": "fix", "base": "main"}]}
PROJECTS = {"paging": {"pageIndex": 1, "pageSize": 500, "total": 501}, "components": [{"key": "p", "name": "P", "qualifier": "TRK", "project": "p"}]}

COMP, TREE_PATH = "/api/measures/component", "/api/measures/component_tree"
ok = lambda path, body: {path: {"status": 200, "body": J(body)}}
bad = lambda path, status, body="": {path: {"status": status, "body": body}}
both = {**ok(COMP, SUMMARY), **ok(TREE_PATH, TREE)}
ISSUE_PATH = "/api/issues/search"

CASES = [
    ("search_my_sonarqube_projects", {"q": "web & caf\u00e9 +~*"}, ok("/api/components/search", PROJECTS)),
    ("search_my_sonarqube_projects", {}, {}),
    ("search_my_sonarqube_projects", {"pageSize": 501}, {}),
    ("search_my_sonarqube_projects", {"pageIndex": 3, "pageSize": 2, "q": "  "}, ok("/api/components/search", PROJECTS)),
    ("search_sonar_issues_in_projects", {"projectKeys": ["p"], "files": ["p:a.py"], "severities": ["HIGH", "LOW"], "issueStatuses": ["OPEN"], "inNewCodePeriod": False, "pageSize": 5, "branch": "dev"}, ok(ISSUE_PATH, ISSUES)),
    ("search_sonar_issues_in_projects", {"projectKeys": ["p"], "inNewCodePeriod": True, "tags": ["a", " "], "issueKey": ["I1"], "impactSoftwareQualities": ["SECURITY"], "pullRequest": "3"}, ok(ISSUE_PATH, ISSUES)),
    ("search_sonar_issues_in_projects", {"inNewCodePeriod": True}, {}),
    ("change_sonar_issue_status", {"key": "I1", "status": "falsepositive", "comment": "not a bug & fine"}, {**ok("/api/issues/do_transition", {}), **ok("/api/issues/add_comment", {})}),
    ("change_sonar_issue_status", {"key": "I1", "status": "accept", "comment": "c"}, {**ok("/api/issues/do_transition", {}), **bad("/api/issues/add_comment", 400, J({"errors": [{"msg": "too long"}, {"msg": "b"}]}))}),
    ("change_sonar_issue_status", {"key": "I1", "status": "accept", "comment": "c"}, {**ok("/api/issues/do_transition", {}), **bad("/api/issues/add_comment", 401)}),
    ("get_project_quality_gate_status", {"projectKey": "p", "pullRequest": "12"}, ok("/api/qualitygates/project_status", STATUS)),
    ("get_project_quality_gate_status", {"projectId": "id", "branch": "b"}, {}),
    ("get_project_quality_gate_status", {}, {}),
    ("list_quality_gates", {}, ok("/api/qualitygates/list", GATES)),
    ("list_quality_gates", {}, bad("/api/qualitygates/list", 401)),
    ("get_component_measures", {"projectKey": "p", "metricKeys": ["ncloc", "new_coverage", "new_bugs"]}, ok(COMP, MEASURES)),
    ("get_component_measures", {"projectKey": "p"}, ok(COMP, {})),
    ("get_component_measures", {"projectKey": "p", "branch": "b", "pullRequest": "1"}, {}),
    ("search_metrics", {"pageIndex": 2, "pageSize": 1}, ok("/api/metrics/search", METRICS)),
    ("search_metrics", {"pageSize": 2.5}, {}),
    ("search_metrics", {"pageSize": 99999999999}, {}),
    ("show_rule", {"key": "python:S1"}, ok("/api/rules/show", RULE)),
    ("show_rule", {"key": "python:NOPE"}, {}),
    ("show_rule", {"key": " "}, {}),
    ("search_security_hotspots", {"projectKey": "p", "status": "TO_REVIEW", "onlyMine": False, "files": ["src/a.py"]}, ok("/api/hotspots/search", HOTSPOTS)),
    ("search_security_hotspots", {"hotspotKeys": ["H1", "H2"], "resolution": "SAFE", "sinceLeakPeriod": True}, ok("/api/hotspots/search", {})),
    ("search_security_hotspots", {}, {}),
    ("show_security_hotspot", {"hotspotKey": "H1"}, ok("/api/hotspots/show", HOTSPOT)),
    ("change_security_hotspot_status", {"hotspotKey": "H1", "status": "REVIEWED", "resolution": "SAFE", "comment": "ok"}, bad("/api/hotspots/change_status", 204)),
    ("change_security_hotspot_status", {"hotspotKey": "H1", "status": "TO_REVIEW", "resolution": "SAFE"}, {}),
    ("change_security_hotspot_status", {"hotspotKey": "H1", "status": "REVIEWED"}, {}),
    ("change_security_hotspot_status", {"hotspotKey": "H1", "status": "TO_REVIEW"}, bad("/api/hotspots/change_status", 403, J({"errors": [{"msg": "Insufficient privileges"}]}))),
    ("change_security_hotspot_status", {"hotspotKey": "H1", "status": "TO_REVIEW"}, bad("/api/hotspots/change_status", 403, "no")),
    ("change_security_hotspot_status", {"hotspotKey": "H1", "status": "TO_REVIEW"}, bad("/api/hotspots/change_status", 400, J({"message": "nope"}))),
    ("get_duplications", {"key": "p:b.py"}, ok("/api/duplications/show", DUPS)),
    ("search_duplicated_files", {"projectKey": "p"}, both),
    ("search_duplicated_files", {"projectKey": "p"}, {**ok(COMP, SUMMARY), **ok(TREE_PATH, {**TREE, "paging": {"total": 1200}})}),
    ("search_duplicated_files", {"projectKey": "p", "pageIndex": 2}, both),
    ("search_duplicated_files", {"projectKey": "p", "pageIndex": 0}, both),
    ("search_duplicated_files", {"projectKey": "p", "pageSize": 0}, both),
    ("get_file_coverage_details", {"key": "p:src/a.py"}, ok("/api/sources/lines", LINES)),
    ("get_file_coverage_details", {"key": "nokey"}, ok("/api/sources/lines", {"sources": []})),
    ("get_file_coverage_details", {"key": "p:gone.py"}, {}),
    ("search_files_by_coverage", {"projectKey": "p", "maxCoverage": 60, "pageSize": 900}, both),
    ("search_files_by_coverage", {"projectKey": "p"}, both),
    ("search_files_by_coverage", {"projectKey": "p", "maxCoverage": 101}, {}),
    ("list_branches", {"projectKey": "p"}, ok("/api/project_branches/list", BRANCHES)),
    ("list_pull_requests", {"projectKey": "p"}, ok("/api/project_pull_requests/list", PRS)),
    ("list_pull_requests", {"projectKey": "p"}, bad("/api/project_pull_requests/list", 500, "oops")),
    # Arguments the schema rejects before the tool runs.
    ("change_sonar_issue_status", {"status": "nope", "x": 1, "comment": {}}, {}),
    ("search_sonar_issues_in_projects", {"pageSize": "5", "inNewCodePeriod": "yes", "projectKeys": "x", "tags": [1, True], "foo": 1}, {}),
    ("search_sonar_issues_in_projects", {"severities": ["BAD", "LOW", "X"], "impactSoftwareQualities": ["Z"]}, {}),
    ("change_sonar_issue_status", None, {}),
    ("search_metrics", {"pageSize": None}, {}),
    ("list_quality_gates", {"a": 1, "b": 2}, {}),
    ("no_such_tool", {}, {}),
]


def mutate(rng, body):
    """Changes one random place: drops it, nulls it, or gives it another value."""
    body = copy.deepcopy(body)
    spots = []

    def walk(v):
        for k in list(v if isinstance(v, dict) else range(len(v))):
            spots.append((v, k))
            if isinstance(v[k], (dict, list)):
                walk(v[k])

    walk(body)
    if spots:
        v, k = rng.choice(spots)
        how = rng.randrange(6)
        if how == 0:
            del v[k]
        else:
            v[k] = [None, "0", rng.choice(["1e7", "12345678.9", "-3", "", "abc", " 5"]), rng.randrange(-5, 5000), [], True][how]
    return body


def refused(reply):
    """The engine could not decode SonarQube's answer."""
    try:
        return reply["result"]["isError"] and "unexpected answer from" in reply["result"]["content"][0]["text"]
    except (KeyError, TypeError):
        return False


def main():
    rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 0
    pair = ("goslice", sys.argv[2] if len(sys.argv) > 2 else "bloodslice")
    sonar = Sonar()
    engines = [Engine(f"{OUT}/{b}", sonar.url) for b in pair]
    checks = failures = strictness = 0

    def compare(what, ask, answers):
        nonlocal checks, failures, strictness
        got = []
        for e in engines:
            sonar.set(answers)
            reply = json.loads(ask(e) or "null")
            got.append((reply, sonar.log()))
        checks += 1
        if got[0] == got[1] or (refused(got[0][0]) and refused(got[1][0]) and got[0][1] == got[1][1]):
            return  # equal, or both refuse the answer (in their decoder's own words)
        if what.endswith("mutated") and (refused(got[0][0]) or refused(got[1][0])):
            strictness += 1  # e.g. Go checks every field it declares, Blood the ones it reads
        else:
            failures += 1
            if failures <= 12:
                print(f"DIFF {what}\n  answers {J(answers)[:500]}\n  go    {J(got[0])[:420]}\n  other {J(got[1])[:420]}")

    for version in ("2024-11-05", "2025-06-18", "2025-11-25", "1999-01-01"):
        compare("initialize", lambda e: e.rpc("initialize", {"protocolVersion": version}), {})
    compare("tools/list", lambda e: e.rpc("tools/list"), {})
    compare("ping", lambda e: e.rpc("ping", id="a"), {})
    compare("unknown method", lambda e: e.rpc("nope"), {})
    rng = random.Random(1)
    for tool, args, answers in CASES:
        compare(f"{tool} {J(args)}", lambda e: e.call(tool, args), answers)
        for _ in range(rounds):
            path = rng.choice(list(answers) or [None])
            try:
                body = json.loads(answers[path]["body"])
            except (KeyError, ValueError):
                break
            changed = {**answers, path: {**answers[path], "body": J(mutate(rng, body))}}
            compare(f"{tool} {J(args)} mutated", lambda e: e.call(tool, args), changed)
    for spec, read_only in (("issues,rules", ""), ("Default", "true"), (" coverage ", "true")):
        both_engines = [Engine(f"{OUT}/{b}", sonar.url, SONARLESS_MCP_TOOLSETS=spec, SONARLESS_MCP_READ_ONLY=read_only) for b in pair]
        checks += 1
        a, b = (json.loads(e.rpc("tools/list")) for e in both_engines)
        if a != b:
            failures += 1
            print("DIFF toolsets", spec, read_only)
        for e in both_engines:
            e.close()
    for e in engines:
        e.close()
    sonar.close()
    print(f"{checks} comparisons, {failures} differences, {strictness} malformed answers only one engine refused")
    sys.exit(failures > 0)


main()
