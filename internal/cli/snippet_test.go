package cli

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/clients"
)

// The stdio snippets embed the binary's path as a JSON string (json.Marshal,
// quotes included), so a path with quotes, backslashes, $ or spaces cannot
// break out of it: each snippet still parses and names the same path.
func TestClientSnippetsQuoteTheBinaryPath(t *testing.T) {
	exes := []string{
		`/home/a b/bin/sonarless-mcp`,
		`C:\Users\x"y\sonarless-mcp.exe`,
		`/opt/it's $(rm -rf ~)/"sonarless" & <mcp>`,
	}
	d := clients.Direct{Exe: "x", URL: "http://127.0.0.1:9233/mcp", TokenFile: "/t", TokenEnv: "SONARLESS_MCP_TOKEN"}
	for _, exe := range exes {
		for _, client := range []string{"opencode", "cursor", "vscode", "codex"} {
			s, err := clientSnippet(client, exe, d)
			if err != nil {
				t.Fatal(err)
			}
			stdio := s[strings.Index(s, "Or the stdio bridge"):]
			body := stdio[strings.Index(stdio, "\n")+1:]
			body = body[strings.Index(body, "\n")+1:] // past "Add to <file>:"
			var got string
			switch client {
			case "opencode": // a member of "mcp": wrap it in an object
				var v struct {
					Sonarqube struct{ Command []string } `json:"sonarqube"`
				}
				if err := json.Unmarshal([]byte("{"+body+"}"), &v); err != nil || len(v.Sonarqube.Command) == 0 {
					t.Fatalf("%s %q: not JSON (%v):\n%s", client, exe, err, body)
				}
				got = v.Sonarqube.Command[0]
			case "cursor", "vscode":
				var v struct {
					MCPServers struct {
						Sonarqube struct{ Command string } `json:"sonarqube"`
					} `json:"mcpServers"`
				}
				if err := json.Unmarshal([]byte(body), &v); err != nil {
					t.Fatalf("%s %q: not JSON (%v):\n%s", client, exe, err, body)
				}
				got = v.MCPServers.Sonarqube.Command
			case "codex": // TOML basic strings take the escapes json.Marshal writes
				line := strings.SplitN(strings.SplitN(body, "command = ", 2)[1], "\n", 2)[0]
				if err := json.Unmarshal([]byte(line), &got); err != nil {
					t.Fatalf("%s %q: bad string %s (%v)", client, exe, line, err)
				}
			}
			if got != exe {
				t.Errorf("%s: command %q, want %q", client, got, exe)
			}
		}
	}
}
