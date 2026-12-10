package cli

import (
	"bytes"
	"errors"
	"strings"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/mcp/native"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
)

// SONARLESS_MCP_ENGINE picks what answers the tools for every backend: the
// MCP containers (java) or the in-process engine (native), never both.
func TestShimBackendsEngine(t *testing.T) {
	for _, engine := range []string{config.EngineJava, config.EngineNative} {
		t.Run(engine, func(t *testing.T) {
			t.Setenv("SONARLESS_HOME", t.TempDir())
			t.Setenv(config.MCPEngine, engine)
			t.Setenv(config.MCPToolsets, "issues")
			t.Setenv(config.MCPReadOnly, "true")
			e, err := load("", false)
			if err != nil {
				t.Fatal(err)
			}
			if _, err := remote.Add(e.cfg, remote.Remote{Name: "work", URL: "https://sonar.example.com", Branch: "develop"}, "tok"); err != nil {
				t.Fatal(err)
			}
			backends, err := shimBackends(e)
			if err != nil || len(backends) != 2 {
				t.Fatalf("backends %d, %v", len(backends), err)
			}
			for _, b := range backends {
				switch engine {
				case config.EngineJava:
					if b.Engine != nil || b.MCPURL == "" {
						t.Errorf("%s: engine %v, MCP URL %q; want the container", b.Name, b.Engine, b.MCPURL)
					}
				case config.EngineNative:
					ne, ok := b.Engine.(*native.Engine)
					if !ok || b.MCPURL != "" {
						t.Fatalf("%s: engine %T, MCP URL %q; want native and no container", b.Name, b.Engine, b.MCPURL)
					}
					if ne.BaseURL != b.APIURL || ne.Toolsets != "issues" || !ne.ReadOnly {
						t.Errorf("%s: engine %+v, want URL %s, toolsets and read-only from the config", b.Name, ne, b.APIURL)
					}
				}
			}
			if backends[1].Branch != "develop" || !backends[1].Remote {
				t.Errorf("remote lost its settings: %+v", backends[1])
			}
		})
	}
}

func TestStatusShowsEngine(t *testing.T) {
	for engine, line := range map[string]string{
		config.EngineJava:   "engine  java: the SonarQube MCP container answers the tools",
		config.EngineNative: "engine  native: sonarless-mcp answers the SonarQube MCP tools (no MCP container)",
	} {
		t.Setenv("SONARLESS_HOME", t.TempDir())
		t.Setenv(config.MCPEngine, engine)
		e, err := load("", false)
		if err != nil {
			t.Fatal(err)
		}
		r := collectStatus(t.Context(), e, errors.New("docker is not running"))
		if r.Engine != engine {
			t.Errorf("status engine = %q, want %q", r.Engine, engine)
		}
		var out bytes.Buffer
		printStatus(&out, r)
		if !strings.Contains(out.String(), line) {
			t.Errorf("%s status lacks %q:\n%s", engine, line, out.String())
		}
	}
}
