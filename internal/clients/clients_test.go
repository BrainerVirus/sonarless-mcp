package clients

import (
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func TestJSONSetKeepsOrderAndOtherEntries(t *testing.T) {
	f := filepath.Join(t.TempDir(), "opencode.json")
	orig := `{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "context7": { "type": "http", "url": "https://mcp.context7.com/mcp" }
  },
  "model": "x"
}`
	if err := os.WriteFile(f, []byte(orig), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := jsonSet(f, "mcp", ServerName, map[string]any{"type": "local", "command": []string{"/bin/s", "mcp"}}); err != nil {
		t.Fatal(err)
	}
	b, _ := os.ReadFile(f)
	s := string(b)
	if i, j, k := strings.Index(s, `"$schema"`), strings.Index(s, `"mcp"`), strings.Index(s, `"model"`); !(i < j && j < k) {
		t.Errorf("top-level order changed:\n%s", s)
	}
	if !strings.Contains(s, `"context7"`) || strings.Index(s, `"context7"`) > strings.Index(s, `"sonarqube"`) {
		t.Errorf("existing server lost or reordered:\n%s", s)
	}
	if fi, _ := os.Stat(f); runtime.GOOS != "windows" && fi.Mode().Perm() != 0o600 { // no unix modes on Windows
		t.Errorf("mode changed to %v", fi.Mode().Perm())
	}
	if !jsonHas(f, "mcp", ServerName) {
		t.Error("jsonHas false after set")
	}

	// Re-register replaces in place, not appends.
	_ = jsonSet(f, "mcp", ServerName, map[string]any{"type": "local"})
	b, _ = os.ReadFile(f)
	if strings.Count(string(b), `"sonarqube"`) != 1 {
		t.Errorf("duplicate entry:\n%s", b)
	}

	if err := jsonDelete(f, "mcp", ServerName); err != nil {
		t.Fatal(err)
	}
	if jsonHas(f, "mcp", ServerName) || !jsonHas(f, "mcp", "context7") {
		t.Error("delete removed the wrong entries")
	}
}

func TestJSONSetCreatesFile(t *testing.T) {
	f := filepath.Join(t.TempDir(), "nested", "mcp.json")
	if err := jsonSet(f, "mcpServers", ServerName, map[string]any{"command": "x"}); err != nil {
		t.Fatal(err)
	}
	if !jsonHas(f, "mcpServers", ServerName) {
		t.Error("not created")
	}
}

func TestJSONCRefused(t *testing.T) {
	f := filepath.Join(t.TempDir(), "mcp.json")
	_ = os.WriteFile(f, []byte("// comment\n{}"), 0o644)
	if err := jsonSet(f, "servers", ServerName, map[string]any{}); err == nil {
		t.Error("edited a file with comments")
	}
}

func TestTOML(t *testing.T) {
	f := filepath.Join(t.TempDir(), "config.toml")
	orig := "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"x\"\n"
	_ = os.WriteFile(f, []byte(orig), 0o644)
	h := "[mcp_servers.sonarqube]"

	if err := tomlReplace(f, h, h+"\ncommand = \"/a\"\nargs = [\"mcp\"]\n"); err != nil {
		t.Fatal(err)
	}
	b, _ := os.ReadFile(f)
	if !strings.HasPrefix(string(b), orig) || !strings.Contains(string(b), `command = "/a"`) {
		t.Errorf("append:\n%s", b)
	}

	// Replace in the middle keeps the following table.
	_ = os.WriteFile(f, []byte("[mcp_servers.sonarqube]\ncommand = \"/old\"\n\n[mcp_servers.other]\ncommand = \"x\"\n"), 0o644)
	_ = tomlReplace(f, h, h+"\ncommand = \"/new\"\n")
	b, _ = os.ReadFile(f)
	s := string(b)
	if strings.Contains(s, "/old") || !strings.Contains(s, "/new") || !strings.Contains(s, "[mcp_servers.other]") {
		t.Errorf("replace:\n%s", s)
	}

	_ = tomlReplace(f, h, "")
	b, _ = os.ReadFile(f)
	if strings.Contains(string(b), "sonarqube") || !strings.Contains(string(b), "[mcp_servers.other]") {
		t.Errorf("remove:\n%s", b)
	}
}

func TestDetectionNeedsExecutable(t *testing.T) {
	home := t.TempDir()
	_ = os.MkdirAll(filepath.Join(home, ".cursor"), 0o755) // config dir alone
	env := Env{Home: home, GOOS: "linux", Look: func(string) (string, error) { return "", os.ErrNotExist }}
	for _, c := range All() {
		if c.ID != "cursor" {
			continue
		}
		if c.Detected(env) {
			t.Error("cursor detected from a config dir alone")
		}
	}
	env.Look = func(n string) (string, error) {
		if n == "cursor" {
			return "/usr/bin/cursor", nil
		}
		return "", os.ErrNotExist
	}
	for _, c := range All() {
		if got := c.Detected(env); got != (c.ID == "cursor") {
			t.Errorf("%s detected = %v", c.ID, got)
		}
	}
}

func clientByID(id string) Client {
	for _, c := range All() {
		if c.ID == id {
			return c
		}
	}
	panic(id)
}

func TestForeignEntryIsKept(t *testing.T) {
	home := t.TempDir()
	env := Env{Home: home, GOOS: "linux"}
	f := filepath.Join(home, ".cursor", "mcp.json")
	_ = os.MkdirAll(filepath.Dir(f), 0o755)
	foreign := `{"mcpServers":{"sonarqube":{"command":"docker","args":["run","mcp/sonarqube"],"env":{"SONARQUBE_URL":"https://sonar.example.com"}}}}`
	_ = os.WriteFile(f, []byte(foreign), 0o644)
	c := clientByID("cursor")

	if c.Configured(env) {
		t.Fatal("someone else's sonarqube entry counted as ours")
	}
	name, err := c.Register(env, "/opt/bin/sonarless-mcp")
	if err != nil || name != AltServerName {
		t.Fatalf("Register = %q, %v; want %q", name, err, AltServerName)
	}
	if v, _ := jsonEntry(f, "mcpServers", ServerName); !strings.Contains(v, "sonar.example.com") {
		t.Errorf("foreign entry changed: %s", v)
	}
	if !c.Configured(env) {
		t.Error("not configured after register")
	}
	if name, _ := c.Register(env, "/opt/bin/sonarless-mcp"); name != AltServerName {
		t.Errorf("re-register moved to %q", name)
	}
	if err := c.Remove(env); err != nil {
		t.Fatal(err)
	}
	if _, ok := jsonEntry(f, "mcpServers", ServerName); !ok {
		t.Error("Remove deleted the foreign entry")
	}
	if _, ok := jsonEntry(f, "mcpServers", AltServerName); ok {
		t.Error("Remove left our entry")
	}
}

func TestCodexForeignEntryIsKept(t *testing.T) {
	home := t.TempDir()
	t.Setenv("CODEX_HOME", "")
	env := Env{Home: home, GOOS: "linux"}
	f := filepath.Join(home, ".codex", "config.toml")
	_ = os.MkdirAll(filepath.Dir(f), 0o755)
	_ = os.WriteFile(f, []byte("[mcp_servers.sonarqube]\ncommand = \"docker\"\n"), 0o644)
	c := clientByID("codex")
	if c.Configured(env) {
		t.Fatal("foreign entry counted as ours")
	}
	if name, err := c.Register(env, "/opt/bin/sonarless-mcp"); err != nil || name != AltServerName {
		t.Fatalf("Register = %q, %v", name, err)
	}
	_ = c.Remove(env)
	b, _ := os.ReadFile(f)
	if !strings.Contains(string(b), "[mcp_servers.sonarqube]") || strings.Contains(string(b), "sonarqube-local") {
		t.Errorf("after remove:\n%s", b)
	}
}

func TestFindSonarQubeCredentials(t *testing.T) {
	home := t.TempDir()
	t.Setenv("XDG_CONFIG_HOME", "")
	env := Env{Home: home, GOOS: "linux"}
	f := filepath.Join(home, ".config", "Code", "User", "mcp.json")
	_ = os.MkdirAll(filepath.Dir(f), 0o755)
	_ = os.WriteFile(f, []byte(`{"servers":{
	  "sonarqube":{"command":"docker","env":{"SONARQUBE_URL":"https://sonar.example.com","SONARQUBE_TOKEN":"squ_x"}},
	  "templated":{"command":"docker","env":{"SONARQUBE_URL":"https://y","SONARQUBE_TOKEN":"${input:token}"}},
	  "sonarqube-local":{"command":"/bin/sonarless-mcp","env":{"SONARQUBE_URL":"https://z","SONARQUBE_TOKEN":"t"}}}}`), 0o644)
	got := FindSonarQubeCredentials(env)
	if len(got) != 1 || got[0].URL != "https://sonar.example.com" || got[0].Token != "squ_x" || got[0].Client != "VS Code" {
		t.Errorf("got %+v", got)
	}
}

func TestSkillInstallRespectsUserSkill(t *testing.T) {
	home := t.TempDir()
	t.Setenv("XDG_CONFIG_HOME", "")
	t.Setenv("CODEX_HOME", "")
	env := Env{Home: home, GOOS: "linux"}
	claude := clientByID("claude")

	f, err := claude.InstallSkill(env)
	if err != nil || f == "" {
		t.Fatalf("install: %q %v", f, err)
	}
	b, _ := os.ReadFile(f)
	if !strings.Contains(string(b), "name: sonarless-mcp") || !strings.Contains(string(b), skillMarker) {
		t.Errorf("skill content: %.80s", b)
	}
	// An outdated copy gets refreshed when a newer release runs.
	_ = os.WriteFile(f, []byte("old "+skillMarker), 0o644)
	setVersion(t, "99.0.0")
	if n := CountUpdated(RefreshSkills(env)); n != 1 {
		t.Errorf("refreshed %d", n)
	}
	if b, _ := os.ReadFile(f); SkillVersionOf(b) != "99.0.0" {
		t.Errorf("refreshed copy is not stamped 99.0.0:\n%.200s", b)
	}
	if err := claude.RemoveSkill(env); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Dir(f)); !os.IsNotExist(err) {
		t.Error("skill dir left behind")
	}

	// A user's own skill with the same name is never touched.
	_ = os.MkdirAll(filepath.Dir(f), 0o755)
	_ = os.WriteFile(f, []byte("my own notes"), 0o644)
	if got, _ := claude.InstallSkill(env); got != "" {
		t.Error("overwrote the user's skill")
	}
	_ = claude.RemoveSkill(env)
	if b, _ := os.ReadFile(f); string(b) != "my own notes" {
		t.Error("removed the user's skill")
	}
	for _, id := range []string{"cursor", "opencode", "codex", "vscode"} {
		if d := clientByID(id).SkillDir(env); d != AgentsSkillDir(env) {
			t.Errorf("%s skill dir %s, want ~/.agents/skills", id, d)
		}
	}
}

func TestWriteThroughSymlink(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symlinks need privileges on Windows")
	}
	dir := t.TempDir()
	real := filepath.Join(dir, "dotfiles", "opencode.json")
	_ = os.MkdirAll(filepath.Dir(real), 0o755)
	_ = os.WriteFile(real, []byte(`{"mcp":{}}`), 0o644)
	link := filepath.Join(dir, "opencode.json")
	if err := os.Symlink(real, link); err != nil {
		t.Fatal(err)
	}
	if err := jsonSet(link, "mcp", ServerName, map[string]any{"type": "local"}); err != nil {
		t.Fatal(err)
	}
	if fi, _ := os.Lstat(link); fi.Mode()&os.ModeSymlink == 0 {
		t.Error("symlink replaced by a file")
	}
	if !jsonHas(real, "mcp", ServerName) {
		t.Error("managed file not updated")
	}
}

func TestCodexInlineAndCommentedEntries(t *testing.T) {
	home := t.TempDir()
	t.Setenv("CODEX_HOME", "")
	env := Env{Home: home, GOOS: "linux"}
	f := filepath.Join(home, ".codex", "config.toml")
	_ = os.MkdirAll(filepath.Dir(f), 0o755)
	c := clientByID("codex")

	_ = os.WriteFile(f, []byte("[mcp_servers]\nsonarqube = { command = \"docker\", args = [\"run\"] }\n"), 0o644)
	if name, _ := c.Register(env, "/opt/bin/sonarless-mcp"); name != AltServerName {
		t.Errorf("inline foreign entry not detected; registered as %q", name)
	}
	b, _ := os.ReadFile(f)
	if strings.Count(string(b), "[mcp_servers.sonarqube]") != 0 {
		t.Errorf("duplicate sonarqube table:\n%s", b)
	}

	_ = os.WriteFile(f, []byte("[mcp_servers.sonarqube] # ours\ncommand = \"/opt/bin/sonarless-mcp\"\nargs = [\"mcp\"]\n"), 0o644)
	if !c.Configured(env) {
		t.Error("header with a trailing comment not recognized")
	}
	if name, _ := c.Register(env, "/opt/bin/sonarless-mcp"); name != ServerName {
		t.Errorf("re-register moved to %q", name)
	}
	b, _ = os.ReadFile(f)
	if strings.Count(string(b), "mcp_servers.sonarqube") != 1 {
		t.Errorf("duplicated:\n%s", b)
	}
}

func TestGivenClaudeCodeWhenItsEntryIsReadThenTheConfigFileIsReadAndNoCommandRuns(t *testing.T) {
	for _, tc := range []struct {
		name, configDir, body string
		want                  string // "" = no entry of ours
	}{
		{"ours", "", `{"mcpServers":{"sonarqube":{"command":"/opt/bin/sonarless-mcp","args":["mcp"]}}}`, "/opt/bin/sonarless-mcp"},
		{"ours under the alternate name", "", `{"mcpServers":{"sonarqube":{"type":"http","url":"https://sonar.example"},"sonarqube-local":{"type":"http","url":"http://127.0.0.1:9233/sonarless-mcp"}}}`, "127.0.0.1:9233"},
		{"foreign only", "", `{"mcpServers":{"sonarqube":{"command":"docker"}}}`, ""},
		{"no file", "", "", ""},
		{"CLAUDE_CONFIG_DIR", "cfg", `{"mcpServers":{"sonarqube":{"command":"/cfg/sonarless-mcp"}}}`, "/cfg/sonarless-mcp"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			home := t.TempDir()
			dir := home
			t.Setenv("CLAUDE_CONFIG_DIR", "")
			if tc.configDir != "" {
				dir = filepath.Join(home, tc.configDir)
				t.Setenv("CLAUDE_CONFIG_DIR", dir)
			}
			if tc.body != "" {
				_ = os.MkdirAll(dir, 0o755)
				if err := os.WriteFile(filepath.Join(dir, ".claude.json"), []byte(tc.body), 0o600); err != nil {
					t.Fatal(err)
				}
			}
			env := Env{Home: home, GOOS: "linux",
				Look: func(n string) (string, error) { return "/usr/bin/" + n, nil },
				Run: func(name string, args ...string) (string, error) {
					t.Errorf("ran %s %v: reading the entry must not run the claude CLI", name, args)
					return "", os.ErrNotExist
				}}
			v, ok := clientByID("claude").Entry(env)
			if ok != (tc.want != "") || !strings.Contains(v, tc.want) {
				t.Errorf("Entry = %q, %v; want %q", v, ok, tc.want)
			}
		})
	}
}

func TestGivenOurEntryNextToAForeignOneWhenEntryIsReadThenItReturnsOursOnly(t *testing.T) {
	home := t.TempDir()
	t.Setenv("CODEX_HOME", "")
	env := Env{Home: home, GOOS: "linux"}
	for _, id := range []string{"cursor", "codex"} {
		c := clientByID(id)
		if _, ok := c.Entry(env); ok {
			t.Fatalf("%s: an entry before any registration", id)
		}
		if _, err := c.Register(env, "/opt/bin/sonarless-mcp"); err != nil {
			t.Fatal(err)
		}
		if v, ok := c.Entry(env); !ok || !strings.Contains(v, "/opt/bin/sonarless-mcp") {
			t.Errorf("%s: Entry = %q, %v", id, v, ok)
		}
	}
	f := filepath.Join(home, ".cursor", "mcp.json")
	_ = os.WriteFile(f, []byte(`{"mcpServers":{"sonarqube":{"command":"docker"}}}`), 0o644)
	if v, ok := clientByID("cursor").Entry(env); ok {
		t.Errorf("a foreign entry read as ours: %q", v)
	}
}
