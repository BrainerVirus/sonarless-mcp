package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
)

// parserFile is the parser in a world's harness: outside its bin, so it is
// never on PATH, and named like the real binary, whose help prints its name.
var parserFile = filepath.Join("parse-only", "sonarless-mcp"+exeSuffix())

func exeSuffix() string {
	if runtime.GOOS == "windows" {
		return ".exe"
	}
	return ""
}

// buildParser compiles the fake's parser into dst: the app with its parse-only
// feature, which prints what it understood of a command line and runs nothing
// (src/cli/parse_only.rs).
func buildParser(root, dst string) error {
	if err := buildApp(root, dst, "parse-only"); err != nil {
		return err
	}
	// Another build in the target dir may have replaced the binary before it was
	// copied, and the real one would run the model's commands. --version runs
	// nothing in either, and only the parser answers it as JSON.
	if _, err := parseArgv(dst, []string{"--version"}); err != nil {
		return fmt.Errorf("not the parse-only build: %w", err)
	}
	return nil
}

// buildApp compiles the Rust sonarless-mcp of the repo at root into dst. The
// build has its own target dir, so it never replaces the target/debug binary.
func buildApp(root, dst string, features ...string) error {
	target := os.Getenv("CARGO_TARGET_DIR")
	if target == "" {
		target = filepath.Join(root, "target")
	}
	target, err := filepath.Abs(filepath.Join(target, "bench"))
	if err != nil {
		return err
	}
	args := []string{"build", "--quiet", "--locked", "--target-dir", target}
	for _, f := range features {
		args = append(args, "--features", f)
	}
	cmd := exec.Command("cargo", args...)
	cmd.Dir = root // rust-toolchain.toml applies from here
	// The app's own checks report its warnings; here they would only bury the output.
	cmd.Env = append(os.Environ(), "SONARLESS_BUILD_VERSION="+fakeVersion, "CARGO_BUILD_WARNINGS=allow")
	cmd.Stdout, cmd.Stderr = os.Stderr, os.Stderr
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("cargo build: %w", err)
	}
	if err := os.MkdirAll(filepath.Dir(dst), 0o750); err != nil {
		return err
	}
	return copyFile(filepath.Join(target, "debug", "sonarless-mcp"+exeSuffix()), dst, 0o700)
}
