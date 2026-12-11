package config

import (
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/testenv"
)

func setup(t *testing.T, user, project string) string {
	t.Helper()
	home := t.TempDir()
	t.Setenv("SONARLESS_HOME", home)
	for _, k := range Keys { // isolate from the developer's environment
		t.Setenv(k.Name, "")
	}
	if user != "" {
		if err := os.WriteFile(filepath.Join(home, "config.env"), []byte(user), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	proj := t.TempDir()
	if project != "" {
		if err := os.WriteFile(filepath.Join(proj, ".sonarless.env"), []byte(project), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	return proj
}

func TestLayering(t *testing.T) {
	proj := setup(t,
		"# pinned to CI\nexport SONARLESS_SONARQUBE_VERSION=\"26.4.0.121862-community\"\nSONARLESS_SERVER_PORT=9300 # comment\nSONARLESS_INSTANCE=work\nDOCKER_SONAR_SERVER=old\n",
		"SONARLESS_PROJECT_KEY=from_project\nSONARLESS_SERVER_PORT=1111\n")
	t.Setenv(ScanTests, "true")

	c, warnings, err := Load(proj)
	if err != nil {
		t.Fatal(err)
	}
	checks := map[string]string{
		ServerPort: "9300", // project file may not move the shared server
		ProjectKey: "from_project",
		ScanTests:  "true",
		AdminUser:  "admin",
	}
	for k, want := range checks {
		if got := c.Get(k); got != want {
			t.Errorf("%s = %q (from %s), want %q", k, got, c.Source(k), want)
		}
	}
	if got := c.ServerImage(); got != "sonarqube:26.4.0.121862-community" {
		t.Errorf("ServerImage = %q", got)
	}
	if c.ServerContainer() != "work-server" || c.MCPContainer() != "work-mcp" || c.Network() != "work" {
		t.Errorf("names: %s %s %s", c.ServerContainer(), c.MCPContainer(), c.Network())
	}
	joined := strings.Join(warnings, "\n")
	if !strings.Contains(joined, "unknown key DOCKER_SONAR_SERVER") || !strings.Contains(joined, "SONARLESS_SERVER_PORT=1111 is ignored: ports are machine-wide") {
		t.Errorf("warnings = %v", warnings)
	}
}

func TestIdleTimeout(t *testing.T) {
	for in, want := range map[string]time.Duration{"0": 0, "45": 45 * time.Minute, "1h30m": 90 * time.Minute} {
		setup(t, IdleTimeoutKey+"="+in+"\n", "")
		c, _, err := Load("")
		if err != nil {
			t.Fatal(err)
		}
		if got, _ := c.IdleTimeout(); got != want {
			t.Errorf("%q -> %s, want %s", in, got, want)
		}
	}
}

// A bad value in a file or the environment must not stop every command: Load
// says so and falls back to the default. Ports are the exception (below).
func TestBadValuesWarnAndFallBack(t *testing.T) {
	cases := []struct{ name, value, want string }{
		{MCPReadOnly, "yes please", "is not true or false"},
		{AutoUpdate, "maybe", "is not true or false"},
		{ScanTests, "on", "is not true or false"},
		{IdleTimeoutKey, "soon", "is not a duration"},
		{IdleTimeoutKey, "-5m", "is not a duration"},
		{CEHeap, "lots", "is not a heap size such as 256m or 1g"},
		{MCPEngine, "graal", "is not java or native"},
		{Scanner, "ant", "is not cli, maven, gradle or dotnet"},
	}
	for _, tc := range cases {
		t.Run(tc.name+"="+tc.value, func(t *testing.T) {
			setup(t, tc.name+"="+tc.value+"\n", "")
			c, warnings, err := Load("")
			if err != nil {
				t.Fatalf("Load failed: %v", err)
			}
			k, _ := lookup(tc.name)
			wantSource := "default"
			if k.Default == "" {
				wantSource = "" // unset, as if the line were not there
			}
			if got := c.Get(tc.name); got != k.Default || c.Source(tc.name) != wantSource {
				t.Errorf("%s = %q from %s, want the default %q", tc.name, got, c.Source(tc.name), k.Default)
			}
			joined := strings.Join(warnings, "\n")
			if !strings.Contains(joined, tc.name+"=\""+tc.value+"\"") || !strings.Contains(joined, tc.want) || !strings.Contains(joined, "using the default") {
				t.Errorf("warnings = %q, want one naming %s=%q, %q and the default", warnings, tc.name, tc.value, tc.want)
			}
		})
	}
	t.Run("from the environment", func(t *testing.T) {
		setup(t, "", "")
		t.Setenv(CEHeap, "lots")
		c, warnings, err := Load("")
		if err != nil || c.Get(CEHeap) != "384m" || !strings.Contains(strings.Join(warnings, "\n"), "(from env)") {
			t.Errorf("heap %q, warnings %q, err %v", c.Get(CEHeap), warnings, err)
		}
	})
	t.Run("good values pass", func(t *testing.T) {
		setup(t, ServerPort+"=1\n"+MCPPort+"=65535\n"+MCPReadOnly+"=TRUE\n"+FailOnGate+"=0\n"+IdleTimeoutKey+"=0\n"+Scanner+"=gradle\n", "")
		c, warnings, err := Load("")
		if err != nil || len(warnings) != 0 || c.Int(ServerPort) != 1 || c.Int(MCPPort) != 65535 || !c.Bool(MCPReadOnly) || c.Get(Scanner) != "gradle" {
			t.Errorf("warnings %q, err %v", warnings, err)
		}
	})
}

// An invalid port is an error, never a fallback to the default: a test or a
// second install isolated on its own ports must not reach the real one's.
func TestBadPortIsAnErrorNeverTheDefault(t *testing.T) {
	cases := []struct{ name, value, where string }{
		{ServerPort, "99999", "env"},
		{MCPPort, "abc", "env"},
		{GatewayPort, "0", "env"},
		{ServerPort, "-1", "user"},
		{GatewayPort, "70000", "user"},
		{MCPPort, "9x35", "project"},
	}
	for _, tc := range cases {
		t.Run(tc.where+" "+tc.name+"="+tc.value, func(t *testing.T) {
			var user, proj string
			switch tc.where {
			case "user":
				user = tc.name + "=" + tc.value + "\n"
			case "project":
				proj = tc.name + "=" + tc.value + "\n"
			}
			root := setup(t, user, proj)
			if tc.where == "env" {
				t.Setenv(tc.name, tc.value)
			}
			wantSource := map[string]string{
				"env":     "(from env)",
				"user":    "(from " + filepath.Join(os.Getenv("SONARLESS_HOME"), "config.env") + ")",
				"project": "(from " + filepath.Join(root, ".sonarless.env") + ")",
			}[tc.where]

			c, _, err := Load(root)
			if err == nil {
				t.Fatalf("Load accepted %s=%q: %s=%q from %s", tc.name, tc.value, tc.name, c.Get(tc.name), c.Source(tc.name))
			}
			for _, want := range []string{tc.name + "=\"" + tc.value + "\"", wantSource, "is not a port number (1-65535)"} {
				if !strings.Contains(err.Error(), want) {
					t.Errorf("error %q does not name %q", err, want)
				}
			}
			if strings.Contains(err.Error(), "using the default") {
				t.Errorf("error %q falls back to the default", err)
			}

			// The repair path still loads, keeps the bad value as it is
			// (never the default) and reports the same problem.
			c, _, problems, err := LoadForRepair(root)
			if err != nil {
				t.Fatalf("LoadForRepair: %v", err)
			}
			if len(problems) != 1 || !strings.Contains(problems[0].Error(), tc.name+"=\""+tc.value+"\"") {
				t.Errorf("problems = %v", problems)
			}
			if tc.where != "project" && c.Get(tc.name) != tc.value {
				t.Errorf("%s = %q, want the bad value %q kept", tc.name, c.Get(tc.name), tc.value)
			}
		})
	}
	t.Run("a good port in a project file is still only a warning", func(t *testing.T) {
		root := setup(t, "", ServerPort+"=9300\n")
		if _, warnings, err := Load(root); err != nil || !strings.Contains(strings.Join(warnings, "\n"), "machine-wide") {
			t.Errorf("warnings %q, err %v", warnings, err)
		}
	})
}

// A valid port in a project's .sonarless.env is ignored (one server serves
// every project); the warning names the file and the setting and says how to
// set it machine-wide.
func TestProjectMachineWide(t *testing.T) {
	root := setup(t, "", "SONARLESS_PROJECT_KEY=acme\n"+MCPPort+"=9400\n"+ServerPort+"=9300\n"+GatewayPort+"=nope\n"+WebHeap+"=1g\n")
	pf := filepath.Join(root, ".sonarless.env")

	got, err := ProjectMachineWide(root)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, m := range got {
		names = append(names, m.Name)
		if m.File != pf {
			t.Errorf("%s: File = %q, want %q", m.Name, m.File, pf)
		}
	}
	if want := []string{GatewayPort, MCPPort, ServerPort, WebHeap}; !slices.Equal(names, want) {
		t.Fatalf("names = %v, want %v", names, want)
	}
	if !got[1].Port() || !got[1].ValidPort() || got[0].ValidPort() || got[3].Port() {
		t.Errorf("port flags wrong: %+v", got)
	}
	w := got[2].Warning()
	for _, want := range []string{pf, ServerPort + "=9300", "ignored", "ports are machine-wide", "sonarless-mcp config set " + ServerPort + " 9300"} {
		if !strings.Contains(w, want) {
			t.Errorf("warning %q lacks %q", w, want)
		}
	}

	if _, _, err := Load(root); err == nil {
		t.Fatal("an invalid port in the project file must still stop the load")
	}
	_, warnings, problems, err := LoadForRepair(root)
	if err != nil || len(problems) != 1 {
		t.Fatalf("problems %v, err %v", problems, err)
	}
	if joined := strings.Join(warnings, "\n"); !strings.Contains(joined, "config set "+MCPPort+" 9400") || !strings.Contains(joined, "config set "+ServerPort+" 9300") {
		t.Errorf("warnings = %q", warnings)
	}

	none, err := ProjectMachineWide(t.TempDir())
	if err != nil || len(none) != 0 {
		t.Errorf("no project file: %v, %v", none, err)
	}
}

func TestEnvFileQuirks(t *testing.T) {
	f := filepath.Join(t.TempDir(), "config.env")
	_ = os.WriteFile(f, []byte("\ufeffSONARLESS_ADMIN_USER=bob\r\nSONARLESS_ADMIN_PASS=\"s3c#ret\" # local only\nSONARLESS_INSTANCE='x y' \nSONARLESS_SOURCES=src # main code\n"), 0o644)
	v, err := ReadEnvFile(f)
	if err != nil {
		t.Fatal(err)
	}
	want := map[string]string{"SONARLESS_ADMIN_USER": "bob", "SONARLESS_ADMIN_PASS": "s3c#ret", "SONARLESS_INSTANCE": "x y", "SONARLESS_SOURCES": "src"}
	for k, w := range want {
		if v[k] != w {
			t.Errorf("%s = %q, want %q", k, v[k], w)
		}
	}
}

func TestServerJavaOpts(t *testing.T) {
	setup(t, WebHeap+"=256m\n"+SearchHeap+"=1G\n", "")
	c, _, err := Load("")
	if err != nil {
		t.Fatal(err)
	}
	got := strings.Join(c.ServerJavaOpts(), "|")
	want := "SONAR_WEB_JAVAOPTS=-Xmx256m -Xms128m -XX:+HeapDumpOnOutOfMemoryError|" +
		"SONAR_CE_JAVAOPTS=-Xmx384m -Xms128m -XX:+HeapDumpOnOutOfMemoryError|" +
		"SONAR_SEARCH_JAVAOPTS=-Xmx1G -Xms1G -XX:MaxDirectMemorySize=256m -XX:+HeapDumpOnOutOfMemoryError"
	if got != want {
		t.Errorf("got  %s\nwant %s", got, want)
	}

	// Defaults measured on one scan (sonarless-mcp#2): about 23% less memory, same scan time.
	setup(t, "", "")
	c, _, err = Load("")
	if err != nil {
		t.Fatal(err)
	}
	got = strings.Join(c.ServerJavaOpts(), "|")
	want = "SONAR_WEB_JAVAOPTS=-Xmx256m -Xms128m -XX:+HeapDumpOnOutOfMemoryError|" +
		"SONAR_CE_JAVAOPTS=-Xmx384m -Xms128m -XX:+HeapDumpOnOutOfMemoryError|" +
		"SONAR_SEARCH_JAVAOPTS=-Xmx256m -Xms256m -XX:MaxDirectMemorySize=256m -XX:+HeapDumpOnOutOfMemoryError"
	if got != want {
		t.Errorf("defaults: got  %s\nwant %s", got, want)
	}

	for _, bad := range []string{"256", "lots", "0m", "256m -Xss1m"} {
		setup(t, CEHeap+"="+bad+"\n", "")
		if c, warnings, _ := Load(""); c.Get(CEHeap) != "384m" || len(warnings) != 1 {
			t.Errorf("%s=%q accepted: %q, warnings %q", CEHeap, bad, c.Get(CEHeap), warnings)
		}
	}
}

func TestMCPJavaOpts(t *testing.T) {
	// The lean default, measured on 80 tool calls (sonarless-mcp#2): 315 -> 208 MiB, same latency.
	setup(t, "", "")
	c, _, err := Load("")
	if err != nil {
		t.Fatal(err)
	}
	want := "-Xmx64m -XX:+UseSerialGC -XX:TieredStopAtLevel=1 -XX:ReservedCodeCacheSize=32m -XX:MaxMetaspaceSize=128m -Xss512k"
	if got := c.Get(MCPJavaOpts); got != want {
		t.Errorf("default = %q, want %q", got, want)
	}
	setup(t, MCPJavaOpts+"=-Xmx256m\n", "")
	if c, _, _ = Load(""); c.Get(MCPJavaOpts) != "-Xmx256m" {
		t.Errorf("override = %q", c.Get(MCPJavaOpts))
	}
	setup(t, MCPJavaOpts+"=none\n", "")
	if c, _, _ = Load(""); c.Get(MCPJavaOpts) != "none" {
		t.Errorf("none = %q", c.Get(MCPJavaOpts))
	}
}

// The toolsets help must not read as an issues command to an agent that
// greps --help for "issue": the default list stays in the docs.
func TestToolsetsHelpOmitsTheList(t *testing.T) {
	for _, line := range strings.Split(EnvHelp(), "\n") {
		if strings.Contains(strings.ToLower(line), "issue") {
			t.Errorf("--help line mentions issues: %q", line)
		}
	}
	if !strings.Contains(EnvHelp(), MCPToolsets) {
		t.Errorf("%s missing from --help", MCPToolsets)
	}
}

func TestMCPEngine(t *testing.T) {
	setup(t, "", "")
	c, _, err := Load("")
	if err != nil || c.Get(MCPEngine) != EngineNative || c.Engine() != EngineNative || !c.Native() || c.EngineReason() != "" {
		t.Fatalf("default engine = %q effective %q native=%v (%v), want native", c.Get(MCPEngine), c.Engine(), c.Native(), err)
	}
	t.Setenv(MCPEngine, "java")
	if c, _, err = Load(""); err != nil || c.Native() || c.Engine() != EngineJava {
		t.Errorf("java not selected: %v", err)
	}
	t.Setenv(MCPEngine, "graal")
	if c, warnings, err := Load(""); err != nil || !c.Native() || !strings.Contains(strings.Join(warnings, "\n"), "is not java or native; using the default native") {
		t.Errorf("unknown engine accepted: %v %q", err, warnings)
	}
}

// The default engine is native only while it can serve every toolset asked
// for; a toolset with no native tools (or `default`, which brings back
// dependency-risks) keeps the java container. A chosen engine is kept.
func TestDefaultEngineFallsBackToJavaForToolsetsNativeLacks(t *testing.T) {
	for _, tc := range []struct {
		engine, toolsets, want, reason string
	}{
		{"", "", EngineJava, "dependency-risks"},
		{"", "default", EngineJava, "dependency-risks"},
		{"", "issues,sources", EngineJava, "sources"},
		{"", "issues, rules", EngineNative, ""},
		{"", DefaultMCPToolsets, EngineNative, ""},
		{EngineNative, "issues,sources", EngineNative, ""},
		{EngineJava, "issues", EngineJava, ""},
	} {
		setup(t, "", "")
		t.Setenv(MCPEngine, tc.engine)
		if tc.toolsets != "" {
			t.Setenv(MCPToolsets, tc.toolsets)
		} else {
			// empty in config.env hands the choice to the MCP server
			if err := os.WriteFile(filepath.Join(os.Getenv("SONARLESS_HOME"), "config.env"), []byte(MCPToolsets+"=\n"), 0o644); err != nil {
				t.Fatal(err)
			}
		}
		c, _, err := Load("")
		if err != nil {
			t.Fatal(err)
		}
		if got := c.Engine(); got != tc.want || c.Native() != (tc.want == EngineNative) {
			t.Errorf("engine %q toolsets %q: engine %s native=%v, want %s", tc.engine, tc.toolsets, got, c.Native(), tc.want)
		}
		if r := c.EngineReason(); (tc.reason == "") != (r == "") || !strings.Contains(r, tc.reason) {
			t.Errorf("engine %q toolsets %q: reason %q, want one naming %q", tc.engine, tc.toolsets, r, tc.reason)
		}
	}
}

func TestTestenvBlocksEveryDefaultPort(t *testing.T) {
	blocked := map[string]bool{}
	for _, p := range testenv.DefaultPorts {
		blocked[p] = true
	}
	for _, k := range Keys {
		if strings.HasSuffix(k.Name, "_PORT") && !blocked[k.Default] {
			t.Errorf("%s defaults to %s, missing from testenv.DefaultPorts", k.Name, k.Default)
		}
	}
}
