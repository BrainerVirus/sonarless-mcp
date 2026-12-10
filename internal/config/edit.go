package config

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// CheckValue reports whether name is a known setting, allowed in a project
// file when project is true, and whether value passes the checks Load runs.
// The value is checked against the defaults, not the files: a file that
// already holds a bad value elsewhere must not block fixing it.
func (c *Config) CheckValue(name, value string, project bool) error {
	k, ok := lookup(name)
	if !ok {
		return fmt.Errorf("unknown setting %s; `sonarless-mcp --help` lists them", name)
	}
	if project && !k.Project {
		return fmt.Errorf("%s is machine-wide (one shared server), so it can't be set per project; drop --project", name)
	}
	if value == "" {
		return nil
	}
	trial := &Config{values: map[string]string{}, sources: map[string]string{}, ConfigDir: c.ConfigDir, CacheDir: c.CacheDir}
	for _, d := range Keys {
		if d.Default != "" {
			trial.set(d.Name, d.Default, "default")
		}
	}
	trial.set(name, value, "the new value")
	return trial.checkKey(name)
}

// SetInFile sets name=value in a KEY=value file such as config.env: the
// key's existing line is replaced in place, other lines and comments are
// kept, and a missing key is appended. The file is replaced atomically.
func SetInFile(path, name, value string) error {
	return editFile(path, name, name+"="+quoteValue(value))
}

// UnsetInFile removes name's lines from the file and reports whether there
// were any.
func UnsetInFile(path, name string) (bool, error) {
	b, err := os.ReadFile(path)
	if os.IsNotExist(err) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if !strings.Contains(string(b), name) {
		return false, nil
	}
	found := false
	for _, l := range strings.Split(string(b), "\n") {
		if lineKey(l) == name {
			found = true
		}
	}
	if !found {
		return false, nil
	}
	return true, editFile(path, name, "")
}

// editFile replaces name's lines with line ("" removes them), appending line
// when the key is absent.
func editFile(path, name, line string) error {
	b, err := os.ReadFile(path)
	if err != nil && !os.IsNotExist(err) {
		return err
	}
	text := strings.ReplaceAll(string(b), "\r\n", "\n")
	var out []string
	done := false
	if text != "" {
		for _, l := range strings.Split(strings.TrimSuffix(text, "\n"), "\n") {
			if lineKey(l) != name {
				out = append(out, l)
				continue
			}
			if line != "" && !done {
				out = append(out, line)
			}
			done = true
		}
	}
	if line != "" && !done {
		out = append(out, line)
	}
	content := strings.Join(out, "\n")
	if content != "" {
		content += "\n"
	}
	mode := os.FileMode(0o644)
	if fi, err := os.Stat(path); err == nil {
		mode = fi.Mode().Perm()
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(filepath.Dir(path), ".config-*.env")
	if err != nil {
		return err
	}
	defer func() { _ = os.Remove(tmp.Name()) }() // gone after the rename
	if _, err := tmp.WriteString(content); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	if err := os.Chmod(tmp.Name(), mode); err != nil {
		return err
	}
	return os.Rename(tmp.Name(), path)
}

// lineKey returns the key a KEY=value line sets ("" for comments, blanks
// and other lines), as ReadEnvFile reads it.
func lineKey(l string) string {
	s := strings.TrimSpace(strings.TrimPrefix(l, "\ufeff"))
	if s == "" || strings.HasPrefix(s, "#") {
		return ""
	}
	k, _, ok := strings.Cut(strings.TrimPrefix(s, "export "), "=")
	if !ok {
		return ""
	}
	return strings.TrimSpace(k)
}

// quoteValue quotes a value ReadEnvFile would otherwise read differently:
// surrounding spaces, a " #" comment marker or a leading quote.
func quoteValue(v string) string {
	if v == "" || (v == strings.TrimSpace(v) && !strings.Contains(v, " #") && v[0] != '"' && v[0] != '\'') {
		return v
	}
	if !strings.Contains(v, `"`) {
		return `"` + v + `"`
	}
	return "'" + v + "'"
}
