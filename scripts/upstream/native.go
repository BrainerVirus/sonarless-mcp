package main

import (
	"encoding/json"
	"fmt"
	"path/filepath"
	"regexp"
	"strings"
)

// Where the native engine keeps what it mirrors, relative to the repo root.
var (
	nativeFile      = filepath.Join("src", "native", "mod.rs")
	nativeToolsFile = filepath.Join("src", "native", "tools.json")
)

var (
	reUpstreamVersion = regexp.MustCompile(`const UPSTREAM_VERSION: &str = "([^"]+)";`)
	reDefaultToolsets = regexp.MustCompile(`const DEFAULT_MCP_TOOLSETS: &str =\s*"([^"]+)";`)
)

// nativeEngine is what the native engine of a checkout serves.
type nativeEngine struct {
	Tools   []json.RawMessage // tools.json, verbatim
	Version string            // the sonarqube-mcp release it was captured from
	// Toolsets is the default SONARLESS_MCP_TOOLSETS, comma-separated: what the
	// java engine gets by default, so a toolset sonarless-mcp leaves out
	// (dependency-risks) is no drift. The native engine has tools for all of them.
	Toolsets string
}

func (n nativeEngine) toolsets() []string { return strings.Split(n.Toolsets, ",") }

// readNative reads the native engine's constants and tools from the repo at root.
func readNative(root string) (nativeEngine, error) {
	var n nativeEngine
	src, err := readFile(root, nativeFile)
	if err != nil {
		return n, err
	}
	if n.Version, err = find(reUpstreamVersion, src, "sonarqube-mcp version", nativeFile); err != nil {
		return n, err
	}
	cfg, err := readFile(root, configFile)
	if err != nil {
		return n, err
	}
	if n.Toolsets, err = find(reDefaultToolsets, cfg, "default toolsets", configFile); err != nil {
		return n, err
	}
	tools, err := readFile(root, nativeToolsFile)
	if err != nil {
		return n, err
	}
	if err := json.Unmarshal([]byte(tools), &n.Tools); err != nil {
		return n, fmt.Errorf("%s: %w", nativeToolsFile, err)
	}
	return n, nil
}
