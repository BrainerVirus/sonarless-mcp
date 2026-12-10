package clients

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// TestMain keeps every test's skill registry out of the real config dir.
func TestMain(m *testing.M) {
	dir, err := os.MkdirTemp("", "sonarless-clients-test")
	if err != nil {
		panic(err)
	}
	_ = os.Setenv("SONARLESS_HOME", dir)
	code := m.Run()
	_ = os.RemoveAll(dir)
	os.Exit(code)
}

func setVersion(t *testing.T, v string) {
	t.Helper()
	old := Version
	Version = v
	t.Cleanup(func() { Version = old })
}

// skillEnv is a fresh home and registry; the client skills dirs live under it.
func skillEnv(t *testing.T) Env {
	t.Helper()
	t.Setenv("SONARLESS_HOME", t.TempDir())
	t.Setenv("XDG_CONFIG_HOME", "")
	t.Setenv("CODEX_HOME", "")
	return Env{Home: t.TempDir(), GOOS: "linux"}
}

func writeCopy(t *testing.T, dir, version string) {
	t.Helper()
	if _, err := InstallSkillDir(dir, version); err != nil {
		t.Fatal(err)
	}
}

func copyVersion(t *testing.T, dir string) string {
	t.Helper()
	b, err := os.ReadFile(skillFile(dir))
	if err != nil {
		t.Fatal(err)
	}
	return SkillVersionOf(b)
}

func TestRenderSkillStampsVersion(t *testing.T) {
	b := RenderSkill("1.2.3")
	if got := SkillVersionOf(b); got != "1.2.3" {
		t.Fatalf("version %q in:\n%.400s", got, b)
	}
	s := string(b)
	if !strings.HasPrefix(s, "---\nname: sonarless-mcp\n") || !strings.Contains(s, "  version: \"1.2.3\"\n---\n") || !strings.Contains(s, skillMarker) {
		t.Errorf("front matter:\n%.600s", s)
	}
	if SkillVersionOf([]byte(skillMD)) != "" {
		t.Error("the unstamped skill has a version")
	}
}

// statesFixture records copies at an older, the same and a newer version
// and a deleted one.
func statesFixture(t *testing.T) (Env, map[string]string) {
	e := skillEnv(t)
	dirs := map[string]string{
		"stale":   clientByID("claude").SkillDir(e),
		"current": AgentsSkillDir(e),
		"newer":   clientByID("cursor").legacySkillDir(e),
		"missing": clientByID("opencode").legacySkillDir(e),
	}
	writeCopy(t, dirs["stale"], "1.0.0")
	writeCopy(t, dirs["current"], "2.0.0")
	writeCopy(t, dirs["newer"], "3.0.0")
	writeCopy(t, dirs["missing"], "2.0.0")
	RecordSkills(e, []string{dirs["stale"], dirs["current"], dirs["newer"], dirs["missing"]}, "1.0.0")
	if err := os.RemoveAll(filepath.Join(dirs["missing"], skillName)); err != nil {
		t.Fatal(err)
	}
	return e, dirs
}

func TestSkillCopyStates(t *testing.T) {
	e, dirs := statesFixture(t)
	reg, err := OpenSkillRegistry(e)
	if err != nil {
		t.Fatal(err)
	}
	got := map[string]string{}
	for _, c := range reg.Copies("2.0.0") {
		got[c.Dir] = c.State
		if !c.Managed {
			t.Errorf("%s not managed", c.Dir)
		}
	}
	for state, dir := range dirs {
		if got[dir] != state {
			t.Errorf("%s: state %q, want %q", dir, got[dir], state)
		}
	}
}

func TestSyncKeepsNewerCopyUnlessForced(t *testing.T) {
	e, dirs := statesFixture(t)
	reg, _ := OpenSkillRegistry(e)
	results, ok := reg.Sync("2.0.0")
	if !ok {
		t.Fatalf("sync failed: %+v", results)
	}
	actions := map[string]string{}
	for _, r := range results {
		actions[r.Dir] = r.Action
	}
	want := map[string]string{"stale": SyncUpdated, "current": SyncUpdated, "newer": SyncKept, "missing": SyncDropped}
	for k, a := range want {
		if actions[dirs[k]] != a {
			t.Errorf("%s copy: %q, want %q", k, actions[dirs[k]], a)
		}
	}
	if v := copyVersion(t, dirs["newer"]); v != "3.0.0" {
		t.Errorf("newer copy rewritten to %s", v)
	}
	if v := copyVersion(t, dirs["stale"]); v != "2.0.0" {
		t.Errorf("stale copy at %s", v)
	}
	if len(reg.Dirs) != 3 || reg.Synced != "2.0.0" {
		t.Errorf("registry after sync: %+v", reg)
	}
	if _, err := os.Stat(filepath.Join(dirs["missing"], skillName)); !os.IsNotExist(err) {
		t.Error("sync re-created a missing copy")
	}

	results, _ = reg.SyncForce("2.0.0")
	for _, r := range results {
		if r.Dir == dirs["newer"] && r.Action != SyncUpdated {
			t.Errorf("forced: %q", r.Action)
		}
	}
	if v := copyVersion(t, dirs["newer"]); v != "2.0.0" {
		t.Errorf("--force left the newer copy at %s", v)
	}
}

func TestRefreshNeverRewritesNewerCopy(t *testing.T) {
	e, dirs := statesFixture(t)
	setVersion(t, "2.0.0")
	if n := CountUpdated(RefreshSkills(e)); n != 0 {
		t.Errorf("refresh rewrote %d copies with a newer one present", n)
	}
	if v := copyVersion(t, dirs["newer"]); v != "3.0.0" {
		t.Errorf("refresh rewrote the newer copy to %s", v)
	}

	// Without the newer copy, a newer release rewrites the stale ones.
	if err := os.RemoveAll(filepath.Join(dirs["newer"], skillName)); err != nil {
		t.Fatal(err)
	}
	if n := CountUpdated(RefreshSkills(e)); n != 2 {
		t.Errorf("refresh rewrote %d copies, want 2", n)
	}
	if v := copyVersion(t, dirs["stale"]); v != "2.0.0" {
		t.Errorf("stale copy at %s", v)
	}
	// Same version again: nothing to do.
	if n := CountUpdated(RefreshSkills(e)); n != 0 {
		t.Errorf("second refresh rewrote %d", n)
	}
}

func TestRefreshSkipsDevBuilds(t *testing.T) {
	e := skillEnv(t)
	dir := clientByID("claude").SkillDir(e)
	writeCopy(t, dir, "1.0.0")
	setVersion(t, "dev")
	if n := CountUpdated(RefreshSkills(e)); n != 0 || copyVersion(t, dir) != "1.0.0" {
		t.Errorf("a dev build rewrote %d copies", n)
	}
}

func TestOpenAdoptsExistingCopies(t *testing.T) {
	e := skillEnv(t)
	claude, cursor := clientByID("claude").SkillDir(e), clientByID("cursor").SkillDir(e)
	writeCopy(t, claude, "1.0.0")
	writeCopy(t, cursor, "1.5.0")
	user := clientByID("codex").legacySkillDir(e)
	_ = os.MkdirAll(filepath.Join(user, skillName), 0o755)
	_ = os.WriteFile(skillFile(user), []byte("my own notes"), 0o644)

	reg, err := OpenSkillRegistry(e)
	if err != nil {
		t.Fatal(err)
	}
	if !reg.Dirty() || len(reg.Dirs) != 2 || reg.Synced != "1.5.0" {
		t.Fatalf("adopted %+v", reg)
	}
	if err := reg.Save(); err != nil {
		t.Fatal(err)
	}
	if reg, _ = OpenSkillRegistry(e); reg.Dirty() || len(reg.Dirs) != 2 {
		t.Errorf("reopened %+v", reg)
	}
}

func TestRepoCopyIsManual(t *testing.T) {
	e := skillEnv(t)
	repo := filepath.Join(e.Home, "src", "app")
	_ = os.MkdirAll(filepath.Join(repo, ".git"), 0o755)
	dir := filepath.Join(repo, ".claude", "skills")
	writeCopy(t, dir, "1.0.0")
	if ManagedSkillDir(e, dir) {
		t.Error("a copy in a git work tree is managed")
	}
	if !ManagedSkillDir(e, filepath.Join(e.Home, "skills")) {
		t.Error("a copy under home outside a repo is not managed")
	}
	RecordSkills(e, []string{dir}, "1.0.0")
	reg, _ := OpenSkillRegistry(e)
	results, _ := reg.Sync("2.0.0")
	if len(results) != 1 || results[0].Action != SyncManual || copyVersion(t, dir) != "1.0.0" {
		t.Errorf("sync touched the repo copy: %+v", results)
	}
}

func TestUninstallRefusesForeignSkill(t *testing.T) {
	dir := t.TempDir()
	_ = os.MkdirAll(filepath.Join(dir, skillName), 0o755)
	_ = os.WriteFile(skillFile(dir), []byte("my own notes"), 0o644)
	if _, err := UninstallSkillDir(dir); !isForeign(err) {
		t.Errorf("err %v", err)
	}
	if _, err := InstallSkillDir(dir, "1.0.0"); !isForeign(err) {
		t.Errorf("install err %v", err)
	}
	if b, _ := os.ReadFile(skillFile(dir)); string(b) != "my own notes" {
		t.Error("touched the user's skill")
	}
}

// Windows CI checks SKILL.md out with CRLF line endings, and the embedded
// text keeps them: the copy must still carry its version stamp.
func TestRenderSkillStampsACRLFCheckout(t *testing.T) {
	orig := skillMD
	t.Cleanup(func() { skillMD = orig })
	skillMD = strings.ReplaceAll(strings.ReplaceAll(orig, "\r\n", "\n"), "\n", "\r\n")
	out := RenderSkill("1.2.3")
	if got := SkillVersionOf(out); got != "1.2.3" {
		t.Fatalf("version %q in a CRLF checkout's copy", got)
	}
	if strings.Contains(string(out), "\r") {
		t.Error("the copy keeps CR characters")
	}
}

func TestOpenAdoptsUnrecordedCopiesLater(t *testing.T) {
	e := skillEnv(t)
	claude := clientByID("claude").SkillDir(e)
	agents := filepath.Join(e.Home, ".agents", "skills")
	writeCopy(t, claude, "1.0.0")
	RecordSkills(e, []string{claude}, "1.0.0")
	// A copy the registry never recorded: `npx skills add`, or a dir an
	// older sonarless-mcp did not know.
	writeCopy(t, agents, "0.8.1")
	// A user's own skill of the same name is never adopted.
	user := clientByID("opencode").legacySkillDir(e)
	_ = os.MkdirAll(filepath.Join(user, skillName), 0o755)
	_ = os.WriteFile(skillFile(user), []byte("my own notes"), 0o644)

	reg, err := OpenSkillRegistry(e)
	if err != nil {
		t.Fatal(err)
	}
	if !reg.Dirty() || len(reg.Dirs) != 2 || reg.Synced != "1.0.0" {
		t.Fatalf("opened %+v", reg)
	}

	// The same version that synced the registry still brings the adopted
	// stale copy up to date, and records it.
	setVersion(t, "1.0.0")
	if n := CountUpdated(RefreshSkills(e)); n != 2 {
		t.Errorf("refresh rewrote %d copies, want 2", n)
	}
	if v := copyVersion(t, agents); v != "1.0.0" {
		t.Errorf("adopted copy at %s", v)
	}
	if reg, _ = OpenSkillRegistry(e); reg.Dirty() || len(reg.Dirs) != 2 {
		t.Errorf("reopened %+v", reg)
	}
	if b, _ := os.ReadFile(skillFile(user)); string(b) != "my own notes" {
		t.Errorf("user skill changed: %q", b)
	}

	// A deleted copy is forgotten, never adopted or re-created again.
	if err := os.RemoveAll(filepath.Join(agents, skillName)); err != nil {
		t.Fatal(err)
	}
	setVersion(t, "1.1.0")
	RefreshSkills(e)
	if _, err := os.Stat(skillFile(agents)); !os.IsNotExist(err) {
		t.Error("refresh re-created a deleted copy")
	}
	if reg, _ = OpenSkillRegistry(e); len(reg.Dirs) != 1 || reg.Synced != "1.1.0" {
		t.Errorf("after the deletion: %+v", reg)
	}
}

func TestSyncNeverLowersSynced(t *testing.T) {
	e := skillEnv(t)
	dir := clientByID("claude").SkillDir(e)
	writeCopy(t, dir, "1.0.0")
	RecordSkills(e, []string{dir}, "2.0.0")
	reg, _ := OpenSkillRegistry(e)
	if _, ok := reg.Sync("1.5.0"); !ok || reg.Synced != "2.0.0" {
		t.Errorf("Synced = %q, want 2.0.0", reg.Synced)
	}
	if _, ok := reg.SyncForce("1.5.0"); !ok || reg.Synced != "1.5.0" {
		t.Errorf("forced Synced = %q, want 1.5.0", reg.Synced)
	}
}

func TestInstallRetiresLegacyCopy(t *testing.T) {
	e := skillEnv(t)
	setVersion(t, "2.0.0")
	codex, cursor := clientByID("codex"), clientByID("cursor")
	writeCopy(t, codex.legacySkillDir(e), "1.0.0") // ~/.codex/skills: Codex no longer reads it
	RecordSkills(e, []string{codex.legacySkillDir(e)}, "1.0.0")
	user := cursor.legacySkillDir(e) // a user's own skill of the same name
	_ = os.MkdirAll(filepath.Join(user, skillName), 0o755)
	_ = os.WriteFile(skillFile(user), []byte("my own notes"), 0o644)

	for _, c := range []Client{codex, cursor} {
		if f, err := c.InstallSkill(e); err != nil || f != skillFile(AgentsSkillDir(e)) {
			t.Fatalf("%s: installed %q, %v", c.ID, f, err)
		}
	}
	if _, err := os.Stat(skillFile(codex.legacySkillDir(e))); !os.IsNotExist(err) {
		t.Error("the legacy ~/.codex/skills copy is still there")
	}
	if b, _ := os.ReadFile(skillFile(user)); string(b) != "my own notes" {
		t.Errorf("user skill changed: %q", b)
	}
	reg, _ := OpenSkillRegistry(e)
	if len(reg.Dirs) != 1 || reg.Dirs[0] != AgentsSkillDir(e) {
		t.Errorf("recorded %v, want only ~/.agents/skills", reg.Dirs)
	}
}

func TestRemoveKeepsSharedCopyForOtherClients(t *testing.T) {
	e := skillEnv(t)
	e.Look = func(string) (string, error) { return "", os.ErrNotExist }
	e.Run = func(string, ...string) (string, error) { return "", os.ErrNotExist }
	setVersion(t, "2.0.0")
	codex := clientByID("codex")
	if _, err := codex.InstallSkill(e); err != nil {
		t.Fatal(err)
	}
	// Grok Build (Cursor) is still configured and reads ~/.agents/skills too.
	cfg := filepath.Join(e.Home, ".cursor", "mcp.json")
	_ = os.MkdirAll(filepath.Dir(cfg), 0o755)
	_ = os.WriteFile(cfg, []byte(`{"mcpServers":{"sonarqube":{"command":"/bin/sonarless-mcp","args":["mcp"]}}}`), 0o644)
	if !clientByID("cursor").Configured(e) {
		t.Fatal("fixture: cursor not configured")
	}
	if err := codex.RemoveSkill(e); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(skillFile(AgentsSkillDir(e))); err != nil {
		t.Error("removed the shared copy another client still reads")
	}
	_ = os.Remove(cfg)
	if err := codex.RemoveSkill(e); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(skillFile(AgentsSkillDir(e))); !os.IsNotExist(err) {
		t.Error("kept the shared copy with no client left")
	}
}
