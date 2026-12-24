// Command goslice is the Go side of the Blood experiment: the native engine on
// stdin and stdout, with exactly the scope of blood/main.blood and nothing else.
package main

import (
	"bufio"
	"bytes"
	"errors"
	"io"
	"net/http"
	"os"

	"github.com/BrainerVirus/sonarless-mcp/internal/mcp/native"
)

type recorder struct {
	header http.Header
	status int
	body   bytes.Buffer
}

func (r *recorder) Header() http.Header         { return r.header }
func (r *recorder) Write(b []byte) (int, error) { return r.body.Write(b) }
func (r *recorder) WriteHeader(status int)      { r.status = status }

func main() {
	url := os.Getenv("SONARLESS_URL")
	if url == "" {
		url = "http://localhost:9234"
	}
	e := &native.Engine{BaseURL: url, Version: "blood-experiment", Toolsets: os.Getenv("SONARLESS_MCP_TOOLSETS"),
		ReadOnly: os.Getenv("SONARLESS_MCP_READ_ONLY") == "true"}
	in := bufio.NewReaderSize(os.Stdin, 1<<16)
	for {
		line, err := in.ReadBytes('\n')
		if len(bytes.TrimSpace(line)) > 0 {
			req, _ := http.NewRequest(http.MethodPost, "/mcp", bytes.NewReader(line))
			req.Header.Set("Authorization", "Bearer "+os.Getenv("SONARLESS_TOKEN"))
			rec := &recorder{header: http.Header{}, status: http.StatusOK}
			e.ServeHTTP(rec, req)
			switch rec.status {
			case http.StatusUnauthorized: // the real shim refreshes the token here
				_, _ = os.Stdout.WriteString(`{"unauthorized":true}` + "\n")
			case http.StatusOK:
				_, _ = os.Stdout.Write(rec.body.Bytes())
			}
		}
		if err != nil {
			if !errors.Is(err, io.EOF) {
				os.Exit(1)
			}
			return
		}
	}
}
