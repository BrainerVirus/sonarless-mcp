// Package config loads sonarless-mcp settings from layered sources:
// built-in defaults < user config.env < project .sonarless.env < environment.
//
// Server and MCP settings are shared by every project (one SonarQube for the
// whole machine), so a project file may only set scan-related keys.
package config

import (
	"bufio"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Key describes one setting: its env name, default and whether a project
// file may override it.
type Key struct {
	Name    string
	Default string
	Project bool // settable from a project's .sonarless.env
	Help    string
	// HelpDefault, when set, stands for Default in --help (a long value).
	HelpDefault string
}

// Setting names.
const (
	Instance         = "SONARLESS_INSTANCE"
	SonarQubeVersion = "SONARLESS_SONARQUBE_VERSION"
	ServerPort       = "SONARLESS_SERVER_PORT"
	AdminUser        = "SONARLESS_ADMIN_USER"
	AdminPass        = "SONARLESS_ADMIN_PASS"
	PluginsDirKey    = "SONARLESS_PLUGINS_DIR"
	MCPPort          = "SONARLESS_MCP_PORT"
	GatewayPort      = "SONARLESS_GATEWAY_PORT"
	MCPImage         = "SONARLESS_MCP_IMAGE"
	MCPToolsets      = "SONARLESS_MCP_TOOLSETS"
	MCPReadOnly      = "SONARLESS_MCP_READ_ONLY"
	MCPJavaOpts      = "SONARLESS_MCP_JAVA_OPTS"
	MCPAppCDS        = "SONARLESS_MCP_APPCDS"
	MCPEngine        = "SONARLESS_MCP_ENGINE"
	IdleTimeoutKey   = "SONARLESS_IDLE_TIMEOUT"
	ProjectKey       = "SONARLESS_PROJECT_KEY"
	ProjectName      = "SONARLESS_PROJECT_NAME"
	Sources          = "SONARLESS_SOURCES"
	Scanner          = "SONARLESS_SCANNER"
	ScannerImage     = "SONARLESS_SCANNER_IMAGE"
	ScanTests        = "SONARLESS_SCAN_TESTS"
	FailOnGate       = "SONARLESS_FAIL_ON_GATE"
	MetricsFile      = "SONARLESS_METRICS_FILE"
	AutoUpdate       = "SONARLESS_AUTO_UPDATE"
	UpdateNotice     = "SONARLESS_UPDATE_NOTICE"
	AgentTools       = "SONARLESS_MCP_AGENT_TOOLS"
	WebHeap          = "SONARLESS_WEB_HEAP"
	CEHeap           = "SONARLESS_CE_HEAP"
	SearchHeap       = "SONARLESS_SEARCH_HEAP"
	ServerAOT        = "SONARLESS_SERVER_AOT"
)

// DefaultMCPToolsets is the MCP server's own HTTP default minus
// dependency-risks: its one tool needs SonarQube's SCA (Enterprise), so on the
// local Community server it can only fail, and it is ~7% of tools/list. The
// categories with no HTTP tools (analysis, ide, cag) are left out.
const DefaultMCPToolsets = "coverage,duplications,issues,measures,projects,quality-gates,rules,security-hotspots"

// SONARLESS_MCP_ENGINE values: the sonarqube-mcp container or the engine
// built into sonarless-mcp (the default).
const (
	EngineJava   = "java"
	EngineNative = "native"
)

// NativeToolsets are the MCP toolsets the native engine has tools for: every
// tool of DefaultMCPToolsets. internal/mcp/native's tests keep it in step.
var NativeToolsets = strings.Split(DefaultMCPToolsets, ",")

// Engine is the engine that answers the SonarQube MCP tools. A chosen
// SONARLESS_MCP_ENGINE is kept; the default is native unless
// SONARLESS_MCP_TOOLSETS asks for a toolset it has no tools for (`default`
// or empty brings back dependency-risks), which keeps the java container.
func (c *Config) Engine() string {
	if c.sources[MCPEngine] == "default" && len(c.nativeLacks()) > 0 {
		return EngineJava
	}
	return c.values[MCPEngine]
}

// Native reports whether the SonarQube MCP tools are answered in-process.
func (c *Config) Native() bool { return c.Engine() == EngineNative }

// EngineReason says why the default engine is java, or "".
func (c *Config) EngineReason() string {
	if c.sources[MCPEngine] != "default" {
		return ""
	}
	lacks := c.nativeLacks()
	if len(lacks) == 0 {
		return ""
	}
	return fmt.Sprintf("%s asks for %s, which only the java engine serves", MCPToolsets, strings.Join(lacks, ", "))
}

// nativeLacks lists the toolsets SONARLESS_MCP_TOOLSETS asks for that the
// native engine has no tools for.
func (c *Config) nativeLacks() []string {
	spec := strings.TrimSpace(c.values[MCPToolsets])
	if spec == "" || strings.EqualFold(spec, "default") {
		return []string{"dependency-risks"} // the MCP server's own default has it
	}
	var out []string
	for _, t := range strings.Split(spec, ",") {
		if t = strings.TrimSpace(t); t != "" && !slices.Contains(NativeToolsets, t) && !slices.Contains(out, t) {
			out = append(out, t)
		}
	}
	return out
}

// Keys is the full list of supported settings.
var Keys = []Key{
	{Name: SonarQubeVersion, Default: "26.12.0.136340-community", Help: "SonarQube image tag (e.g. to match your CI's server)"},
	{Name: ServerPort, Default: "9234", Help: "host port for the SonarQube web UI/API (127.0.0.1)"},
	{Name: AdminUser, Default: "admin", Help: "local admin user"},
	{Name: AdminPass, Default: "admin", Help: "local admin password"},
	{Name: PluginsDirKey, Help: "dir of extra plugin jars (default: <config dir>/plugins)"},
	{Name: MCPPort, Default: "9235", Help: "host port for the shared MCP container (127.0.0.1), java engine only"},
	{Name: GatewayPort, Default: "9233", Help: "host port of the gateway AI clients connect to directly over HTTP (127.0.0.1)"},
	{Name: MCPImage, Default: "sonarsource/sonarqube-mcp:latest", Help: "SonarQube MCP server image"},
	{Name: MCPToolsets, Default: DefaultMCPToolsets, HelpDefault: "the MCP server's own minus dependency-risks; see docs/configuration.md",
		Help: "comma-separated toolset names the MCP server enables; the value `default` (or empty) hands the choice to the MCP server"},
	{Name: MCPReadOnly, Default: "false", Help: "disable MCP write tools"},
	{Name: MCPJavaOpts, Default: "-Xmx64m -XX:+UseSerialGC -XX:TieredStopAtLevel=1 -XX:ReservedCodeCacheSize=32m -XX:MaxMetaspaceSize=128m -Xss512k", Help: "JVM options of the shared MCP server (JAVA_TOOL_OPTIONS); a small heap and C1-only JIT keep it near 200 MiB; none leaves the JVM defaults"},
	{Name: MCPEngine, Default: EngineNative, Help: "what answers the SonarQube MCP tools: native answers them inside sonarless-mcp from the SonarQube Web API, with no MCP container; java runs the sonarqube-mcp container (by default only when SONARLESS_MCP_TOOLSETS asks for a toolset native lacks)"},
	{Name: MCPAppCDS, Default: "true", Help: "start the shared MCP server from a class-data archive (AppCDS) built in the background for its image and JVM options: ready in about half the time with ~30 MiB less memory; false neither builds nor uses one"},
	{Name: IdleTimeoutKey, Default: "30m", Help: "stop server+MCP after this long unused; 0 disables"},
	{Name: WebHeap, Default: "256m", Help: "max Java heap of SonarQube's web server (SonarQube's own default is 512m)"},
	{Name: CEHeap, Default: "384m", Help: "max Java heap of SonarQube's compute engine, which processes scan reports; raise it if big projects fail with OutOfMemoryError (SonarQube's own: 512m)"},
	{Name: SearchHeap, Default: "256m", Help: "Java heap of SonarQube's Elasticsearch; it also maps index files outside the heap (SonarQube's own: 512m)"},
	{Name: ServerAOT, Default: "true", Help: "start SonarQube's web server and compute engine from JDK AOT caches each JVM writes when the server stops: restarts ready in about half the time; false neither writes nor uses them"},
	{Name: Instance, Default: "sonarless", Help: "prefix for the containers, network and volumes"},
	{Name: AgentTools, Default: "true", Help: "expose sonarless_* tools (scan, status, project, remote sync) to agents next to the SonarQube tools"},
	{Name: AutoUpdate, Default: "true", Help: "upgrade daily in the background to a signed sonarless-mcp release once it is a day old, and pull a newer MCP image"},
	{Name: UpdateNotice, Default: "true", Help: "in a terminal, say on stderr (at most once a day) when a newer sonarless-mcp release exists"},
	{Name: ProjectKey, Project: true, Help: "override the detected project key"},
	{Name: ProjectName, Project: true, Help: "override the detected project name"},
	{Name: Sources, Default: ".", Project: true, Help: "sonar.sources for CLI scans without sonar-project.properties"},
	{Name: Scanner, Project: true, Help: "force scanner: cli, maven, gradle or dotnet (auto when empty)"},
	{Name: ScannerImage, Default: "sonarsource/sonar-scanner-cli:12.5", Project: true, Help: "sonar-scanner CLI image"},
	{Name: ScanTests, Default: "false", Project: true, Help: "run tests during maven/gradle/dotnet scans (needed for coverage)"},
	{Name: FailOnGate, Default: "false", Project: true, Help: "`sonarless-mcp scan` exits 2 when the quality gate fails, for CI and scripts (like scan --fail-on-gate)"},
	{Name: MetricsFile, Default: "sonar-metrics.json", Project: true, Help: "file written by `sonarless-mcp results`"},
}

// HomeEnv moves the config and cache dirs under one directory.
const HomeEnv = "SONARLESS_HOME"

// OtherEnv lists the variables sonarless-mcp reads that are not settings:
// they come from the environment only, never from a config file.
var OtherEnv = []Key{
	{Name: HomeEnv, Help: "keep the config in this dir and the cache in its cache/ subdir instead of the OS dirs (tests, a second install)"},
	{Name: GatewayTokenEnv, Help: "the gateway token, for clients that read it from the environment (Cursor, VS Code, Codex); setup connects them directly once it is set"},
	{Name: "SONARLESS_REMOTE_TOKEN", Help: "token for `remote add` / `remote update`, instead of the hidden prompt"},
	{Name: "SONARLESS_GATEWAY_SUPERVISED", Help: "set by the login service: on a self-update the gateway exits and the service restarts it (internal)"},
	{Name: "GH_TOKEN", Help: "GitHub token for release checks and `upgrade` (5,000 API requests an hour instead of 60 per IP); without it, GITHUB_TOKEN, then the gh CLI's login"},
	{Name: "GITHUB_TOKEN", Help: "GitHub token used when GH_TOKEN is unset"},
}

// EnvHelp describes every variable sonarless-mcp reads, for the
// root command's help.
func EnvHelp() string {
	var b strings.Builder
	b.WriteString("Settings: environment, user config.env, or (marked [project]) a project's\n" +
		".sonarless.env; `sonarless-mcp config` shows the effective values.\n")
	for _, k := range Keys {
		line := "  " + k.Name + "\n      " + k.Help
		switch {
		case k.HelpDefault != "":
			line += " (default: " + k.HelpDefault + ")"
		case k.Default != "":
			line += " (default: " + k.Default + ")"
		}
		if k.Project {
			line += " [project]"
		}
		b.WriteString(line + "\n")
	}
	b.WriteString("\nOther environment variables:\n")
	for _, k := range OtherEnv {
		b.WriteString("  " + k.Name + "\n      " + k.Help + "\n")
	}
	return b.String()
}

// Config is the resolved configuration.
type Config struct {
	values  map[string]string
	sources map[string]string // key -> where the value came from

	ConfigDir string // user config dir (config.env, token)
	CacheDir  string // activity stamp, locks, tool cache, logs
}

// UserDirs returns the per-OS config and cache dirs.
func UserDirs() (configDir, cacheDir string, err error) {
	if d := os.Getenv(HomeEnv); d != "" {
		return d, filepath.Join(d, "cache"), nil
	}
	c, err := os.UserConfigDir()
	if err != nil {
		return "", "", err
	}
	k, err := os.UserCacheDir()
	if err != nil {
		return "", "", err
	}
	return filepath.Join(c, "sonarless-mcp"), filepath.Join(k, "sonarless-mcp"), nil
}

// UserConfigFile is the path of the user-level config.env.
func (c *Config) UserConfigFile() string { return filepath.Join(c.ConfigDir, "config.env") }

// PortError is an invalid port setting. It is an error, never a fallback to
// the default: a second install or a test isolated on its own ports must not
// reach the real install's.
type PortError struct {
	Name, Value, Source string
}

func (e *PortError) Error() string {
	return fmt.Sprintf("%s=%q (from %s) is not a port number (1-65535)", e.Name, e.Value, e.Source)
}

// Load resolves the configuration. projectRoot may be empty; when set, its
// .sonarless.env is applied (scan keys only). An invalid port setting from
// any source is an error (every *PortError joined); another bad value is a
// warning and its default applies.
func Load(projectRoot string) (*Config, []string, error) {
	c, warnings, problems, err := LoadForRepair(projectRoot)
	if err != nil {
		return nil, nil, err
	}
	if len(problems) > 0 {
		return nil, nil, errors.Join(problems...)
	}
	return c, warnings, nil
}

// LoadForRepair is Load for the commands that show or repair the settings
// (config, config get/set/unset, doctor): an invalid port is kept as it is
// and returned in problems instead of failing the load. Nothing may start or
// reach a server with this configuration while problems is not empty.
func LoadForRepair(projectRoot string) (c *Config, warnings []string, problems []error, err error) {
	cfgDir, cacheDir, err := UserDirs()
	if err != nil {
		return nil, nil, nil, err
	}
	c = &Config{values: map[string]string{}, sources: map[string]string{}, ConfigDir: cfgDir, CacheDir: cacheDir}

	for _, k := range Keys {
		if k.Default != "" {
			c.set(k.Name, k.Default, "default")
		}
	}

	userFile := c.UserConfigFile()
	if vals, err := ReadEnvFile(userFile); err == nil {
		for _, name := range SortedKeys(vals) {
			if _, ok := lookup(name); !ok {
				warnings = append(warnings, fmt.Sprintf("%s: unknown key %s ignored", userFile, name))
				continue
			}
			c.set(name, vals[name], userFile)
		}
	} else if !os.IsNotExist(err) {
		return nil, nil, nil, err
	}

	if projectRoot != "" {
		pf := filepath.Join(projectRoot, ".sonarless.env")
		if vals, err := ReadEnvFile(pf); err == nil {
			for _, name := range SortedKeys(vals) {
				key, ok := lookup(name)
				m := MachineWide{File: pf, Name: name, Value: vals[name]}
				switch {
				case !ok:
					warnings = append(warnings, fmt.Sprintf("%s: unknown key %s ignored", pf, name))
				case !key.Project && m.Port() && !m.ValidPort():
					// Ignored either way, but a typo meant to isolate an
					// install must not leave it on the default port.
					problems = append(problems, &PortError{Name: name, Value: vals[name], Source: pf})
				case !key.Project:
					warnings = append(warnings, m.Warning())
				default:
					c.set(name, vals[name], pf)
				}
			}
		} else if !os.IsNotExist(err) {
			return nil, nil, nil, err
		}
	}

	for _, k := range Keys {
		if v, ok := os.LookupEnv(k.Name); ok && v != "" {
			c.set(k.Name, v, "env")
		}
	}

	// A bad port is a problem, kept as it is. Any other bad value must not
	// stop every command: say so and use the default instead.
	for _, k := range Keys {
		if slices.Contains(portKeys, k.Name) {
			if v := c.values[k.Name]; !validPort(v) {
				problems = append(problems, &PortError{Name: k.Name, Value: v, Source: c.sources[k.Name]})
			}
			continue
		}
		if err := c.checkKey(k.Name); err != nil {
			def := k.Default
			if def == "" {
				def = "(none)"
			}
			warnings = append(warnings, fmt.Sprintf("%v; using the default %s", err, def))
			if k.Default != "" {
				c.set(k.Name, k.Default, "default")
			} else {
				delete(c.values, k.Name)
				delete(c.sources, k.Name)
			}
		}
	}
	return c, warnings, problems, nil
}

// MachineWide is a machine-wide setting found in a project's .sonarless.env,
// where it is ignored: one SonarQube server serves every project.
type MachineWide struct{ File, Name, Value string }

// Port reports whether m is a port setting.
func (m MachineWide) Port() bool { return slices.Contains(portKeys, m.Name) }

// ValidPort reports whether m is a port setting with a valid port.
func (m MachineWide) ValidPort() bool { return m.Port() && validPort(m.Value) }

// Warning says m is ignored and how to set it machine-wide. Only a port's
// value is repeated; another setting may hold a secret.
func (m MachineWide) Warning() string {
	switch {
	case m.Port() && !m.ValidPort():
		return fmt.Sprintf("%s: %s=%q is ignored: ports are machine-wide (one server for every project), and it is not a port number; "+
			"set one with `%s`", m.File, m.Name, m.Value, m.SetCommand())
	case m.Port():
		return fmt.Sprintf("%s: %s=%s is ignored: ports are machine-wide (one server for every project); "+
			"set it with `%s`", m.File, m.Name, m.Value, m.SetCommand())
	}
	return fmt.Sprintf("%s: %s is ignored: it is machine-wide (one server for every project); "+
		"set it with `%s`", m.File, m.Name, m.SetCommand())
}

// SetCommand sets m machine-wide, in the user config.env.
func (m MachineWide) SetCommand() string {
	v := "<value>"
	switch {
	case m.ValidPort():
		v = m.Value
	case m.Port():
		v = "<port 1-65535>"
	}
	return "sonarless-mcp config set " + m.Name + " " + v
}

// ProjectMachineWide lists the machine-wide settings in projectRoot's
// .sonarless.env, sorted by name; none when it has no such file.
func ProjectMachineWide(projectRoot string) ([]MachineWide, error) {
	pf := filepath.Join(projectRoot, ".sonarless.env")
	vals, err := ReadEnvFile(pf)
	if os.IsNotExist(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	var out []MachineWide
	for _, name := range SortedKeys(vals) {
		if key, ok := lookup(name); ok && !key.Project {
			out = append(out, MachineWide{File: pf, Name: name, Value: vals[name]})
		}
	}
	return out, nil
}

// Typed settings, checked on every load and by `config set`.
var (
	portKeys = []string{ServerPort, MCPPort, GatewayPort}
	boolKeys = []string{MCPReadOnly, MCPAppCDS, ServerAOT, AgentTools, AutoUpdate, UpdateNotice, ScanTests, FailOnGate}
	heapKeys = []string{WebHeap, CEHeap, SearchHeap}
	// scanners are the SONARLESS_SCANNER values; empty detects the build.
	scanners = []string{"cli", "maven", "gradle", "dotnet"}
)

// checkKey reports why a setting's value is unusable, or nil.
func (c *Config) checkKey(name string) error {
	v := c.values[name]
	bad := func(why string) error { return fmt.Errorf("%s=%q (from %s) %s", name, v, c.sources[name], why) }
	switch {
	case slices.Contains(portKeys, name):
		if !validPort(v) {
			return &PortError{Name: name, Value: v, Source: c.sources[name]}
		}
	case slices.Contains(boolKeys, name):
		if _, err := strconv.ParseBool(v); v != "" && err != nil {
			return bad("is not true or false")
		}
	case slices.Contains(heapKeys, name):
		if v != "" && !heapSize.MatchString(v) {
			return bad("is not a heap size such as 256m or 1g")
		}
	case name == IdleTimeoutKey:
		if d, err := c.IdleTimeout(); err != nil || d < 0 {
			return bad("is not a duration such as 30m or 1h (a bare number is minutes; 0 disables)")
		}
	case name == MCPEngine:
		if v != EngineJava && v != EngineNative {
			return bad("is not " + EngineJava + " or " + EngineNative)
		}
	case name == Scanner:
		if v != "" && !slices.Contains(scanners, v) {
			return bad("is not cli, maven, gradle or dotnet (empty detects the build)")
		}
	}
	return nil
}

func validPort(v string) bool {
	n, err := strconv.Atoi(v)
	return err == nil && n >= 1 && n <= 65535
}

func lookup(name string) (Key, bool) {
	for _, k := range Keys {
		if k.Name == name {
			return k, true
		}
	}
	return Key{}, false
}

func (c *Config) set(name, v, src string) {
	c.values[name] = v
	c.sources[name] = src
}

// Get returns a setting's value ("" if unset).
func (c *Config) Get(name string) string { return c.values[name] }

// Source returns where a setting's value came from.
func (c *Config) Source(name string) string { return c.sources[name] }

// Int returns a numeric setting.
func (c *Config) Int(name string) int {
	n, _ := strconv.Atoi(c.values[name])
	return n
}

// Bool returns a boolean setting.
func (c *Config) Bool(name string) bool {
	b, _ := strconv.ParseBool(c.values[name])
	return b
}

// IdleTimeout parses SONARLESS_IDLE_TIMEOUT; 0 means never stop.
func (c *Config) IdleTimeout() (time.Duration, error) {
	v := strings.TrimSpace(c.values[IdleTimeoutKey])
	if v == "" || v == "0" {
		return 0, nil
	}
	if n, err := strconv.Atoi(v); err == nil { // bare number = minutes
		return time.Duration(n) * time.Minute, nil
	}
	d, err := time.ParseDuration(v)
	if err != nil {
		return 0, fmt.Errorf("%s=%q (from %s): %v", IdleTimeoutKey, v, c.sources[IdleTimeoutKey], err)
	}
	return d, nil
}

// Docker resource names, all derived from SONARLESS_INSTANCE.

// ServerContainer is the SonarQube server container name.
func (c *Config) ServerContainer() string { return c.values[Instance] + "-server" }

// MCPContainer is the shared MCP container name.
func (c *Config) MCPContainer() string { return c.values[Instance] + "-mcp" }

// CDSName names the AppCDS archive volume of the shared MCP server and the
// one-off container that builds it. Not "<instance>-mcp-cds": that is the
// container of a remote named "cds".
func (c *Config) CDSName() string { return c.values[Instance] + "-cds" }

// Network is the docker network shared by server, scanners and MCP.
func (c *Config) Network() string { return c.values[Instance] }

// ServerImage is the SonarQube image for the configured version.
func (c *Config) ServerImage() string { return "sonarqube:" + c.values[SonarQubeVersion] }

// PluginsDir is the host dir of extra plugin jars, or "" if none exists.
func (c *Config) PluginsDir() string {
	d := c.values[PluginsDirKey]
	if d == "" {
		d = filepath.Join(c.ConfigDir, "plugins")
	}
	if fi, err := os.Stat(d); err == nil && fi.IsDir() {
		return d
	}
	return ""
}

// ServerURL is the SonarQube URL as seen from the host.
func (c *Config) ServerURL() string {
	return fmt.Sprintf("http://localhost:%d", c.Int(ServerPort))
}

// ServerURLInNetwork is the SonarQube URL as seen from containers on the network.
func (c *Config) ServerURLInNetwork() string {
	return fmt.Sprintf("http://%s:9000", c.ServerContainer())
}

// MCPURL is the shared MCP endpoint on the host.
func (c *Config) MCPURL() string {
	return fmt.Sprintf("http://127.0.0.1:%d/mcp", c.Int(MCPPort))
}

// Describe lists every key with its value and source, for `sonarless-mcp config`.
func (c *Config) Describe() []string {
	var out []string
	for _, k := range Keys {
		v, src := c.values[k.Name], c.sources[k.Name]
		if src == "" {
			src = "unset"
		}
		out = append(out, fmt.Sprintf("%-28s %-36s # %s", k.Name, v, src))
	}
	return out
}

// ReadEnvFile parses KEY=VALUE lines (optional `export `, quotes, # comments).
func ReadEnvFile(path string) (map[string]string, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	vals := map[string]string{}
	sc := bufio.NewScanner(f)
	for line := 1; sc.Scan(); line++ {
		s := strings.TrimSpace(strings.TrimPrefix(sc.Text(), "\ufeff")) // BOM from Windows editors
		if s == "" || strings.HasPrefix(s, "#") {
			continue
		}
		s = strings.TrimPrefix(s, "export ")
		k, v, ok := strings.Cut(s, "=")
		if !ok {
			return nil, fmt.Errorf("%s:%d: expected KEY=VALUE", path, line)
		}
		k, v = strings.TrimSpace(k), strings.TrimSpace(v)
		if len(v) > 0 && (v[0] == '"' || v[0] == '\'') {
			// Quoted: the value ends at the matching quote; anything after
			// (e.g. "# comment") is ignored, and # inside quotes is kept.
			if end := strings.IndexByte(v[1:], v[0]); end >= 0 {
				v = v[1 : end+1]
			}
		} else if i := strings.Index(v, " #"); i >= 0 {
			v = strings.TrimSpace(v[:i])
		}
		vals[k] = v
	}
	return vals, sc.Err()
}

// SortedKeys returns key names sorted, for stable output.
func SortedKeys(m map[string]string) []string {
	ks := make([]string, 0, len(m))
	for k := range m {
		ks = append(ks, k)
	}
	sort.Strings(ks)
	return ks
}

// heapSize is a Java -Xmx value: a positive number of megabytes or gigabytes.
var heapSize = regexp.MustCompile(`^[1-9][0-9]*[mMgG]$`)

// ServerJavaOpts are the SONAR_*_JAVAOPTS environment entries for the heaps
// set in the config, each replacing SonarQube's own options for that process
// (its defaults: web and compute engine -Xmx512m -Xms128m, Elasticsearch
// -Xmx512m -Xms512m -XX:MaxDirectMemorySize=256m). sonarless sets smaller
// defaults, measured on one scan (#2); each key raises its process again.
func (c *Config) ServerJavaOpts() []string {
	var out []string
	if v := c.values[WebHeap]; v != "" {
		out = append(out, "SONAR_WEB_JAVAOPTS=-Xmx"+v+" -Xms128m -XX:+HeapDumpOnOutOfMemoryError")
	}
	if v := c.values[CEHeap]; v != "" {
		out = append(out, "SONAR_CE_JAVAOPTS=-Xmx"+v+" -Xms128m -XX:+HeapDumpOnOutOfMemoryError")
	}
	if v := c.values[SearchHeap]; v != "" {
		// Elasticsearch wants its minimum and maximum heap equal.
		out = append(out, "SONAR_SEARCH_JAVAOPTS=-Xmx"+v+" -Xms"+v+" -XX:MaxDirectMemorySize=256m -XX:+HeapDumpOnOutOfMemoryError")
	}
	return out
}
