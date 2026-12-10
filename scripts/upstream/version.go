package main

import (
	"strconv"
	"strings"
)

// version is a dotted numeric version: 26.6.0.123539, 12.4, 1.27.4. The first
// three parts are major, minor and patch; a fourth (SonarQube's build number)
// only breaks ties.
type version struct {
	parts [4]int
	raw   string
}

// parseVersion reads "v1.2.3", "go1.27.4", "26.6.0.123539-community" or
// "12.4". The suffix after the first '-' or '_' is ignored, so callers filter
// tag shapes before parsing. ok is false for anything else.
func parseVersion(s string) (version, bool) {
	raw := s
	s = strings.TrimPrefix(strings.TrimPrefix(s, "go"), "v")
	if i := strings.IndexAny(s, "-_"); i >= 0 {
		s = s[:i]
	}
	fields := strings.Split(s, ".")
	if len(fields) < 2 || len(fields) > 4 {
		return version{}, false
	}
	var v version
	for i, f := range fields {
		n, err := strconv.Atoi(f)
		if err != nil || n < 0 || f == "" {
			return version{}, false
		}
		v.parts[i] = n
	}
	v.raw = raw
	return v, true
}

func (v version) major() int { return v.parts[0] }
func (v version) minor() int { return v.parts[1] }
func (v version) patch() int { return v.parts[2] }

// short renders major.minor.patch, e.g. 26.12.0 for 26.12.0.136340-community.
func (v version) short() string {
	return strconv.Itoa(v.major()) + "." + strconv.Itoa(v.minor()) + "." + strconv.Itoa(v.patch())
}

// line renders major.minor, the key of a feature line (review notices).
func (v version) line() string { return strconv.Itoa(v.major()) + "." + strconv.Itoa(v.minor()) }

func (v version) compare(o version) int {
	for i := range v.parts {
		switch {
		case v.parts[i] < o.parts[i]:
			return -1
		case v.parts[i] > o.parts[i]:
			return 1
		}
	}
	return 0
}

// change is how far a newer version moved from the current one.
type change int

const (
	changeNone change = iota
	changePatch
	changeMinor
	changeMajor
)

func (c change) String() string {
	return [...]string{"none", "patch", "minor", "major"}[c]
}

// classify says how next differs from cur; changeNone when next is not newer.
func classify(cur, next version) change {
	switch {
	case next.compare(cur) <= 0:
		return changeNone
	case next.major() != cur.major():
		return changeMajor
	case next.minor() != cur.minor():
		return changeMinor
	default:
		return changePatch
	}
}

// newest picks, from candidates, the newest version per kind of change
// relative to cur: the newest patch of cur's line, the newest minor of cur's
// major, and the newest overall when its major is newer.
func newest(cur version, candidates []version) map[change]version {
	out := map[change]version{}
	for _, c := range candidates {
		k := classify(cur, c)
		if k == changeNone {
			continue
		}
		if best, ok := out[k]; !ok || c.compare(best) > 0 {
			out[k] = c
		}
	}
	return out
}
