package mcp

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/idle"
)

// fakeScans makes runningScans report a scan of project while running is true.
func fakeScans(t *testing.T, project string, running *atomic.Bool) {
	t.Helper()
	oldRun, oldWait, oldPoll := runningScans, scanWait, scanPoll
	t.Cleanup(func() { runningScans, scanWait, scanPoll = oldRun, oldWait, oldPoll })
	scanPoll = 5 * time.Millisecond
	started := time.Now()
	runningScans = func(*config.Config) []idle.Proc {
		if !running.Load() {
			return nil
		}
		return []idle.Proc{{Kind: idle.KindScan, Project: project, Started: started, State: idle.ScanScanning}}
	}
}

// localAnswering points the local backend at a fake MCP server, runs
// onCall (if any) as each call arrives, and counts the calls.
func localAnswering(t *testing.T, s *Shim, onCall func()) *atomic.Int32 {
	t.Helper()
	var calls atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var m message
		_ = json.NewDecoder(r.Body).Decode(&m)
		calls.Add(1)
		if onCall != nil {
			onCall()
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"jsonrpc":"2.0","id":`+string(m.ID)+`,"result":{"content":[{"type":"text","text":"measures"}]}}`)
	}))
	t.Cleanup(srv.Close)
	b := s.local()
	b.MCPURL, b.APIURL = srv.URL, srv.URL
	b.Ensure = func(context.Context) error { return nil }
	b.Token = func(context.Context, bool) (string, error) { return "t", nil }
	b.ready.Store(true)
	b.checked.Store(time.Now().UnixNano())
	return &calls
}

func callText(t *testing.T, s *Shim, params string) string {
	t.Helper()
	s.http = &http.Client{}
	s.booted = make(chan struct{})
	close(s.booted)
	var got []message
	s.handle(context.Background(), message{JSONRPC: "2.0", ID: json.RawMessage("3"), Method: "tools/call",
		Params: json.RawMessage(params)}, func(m message) { got = append(got, m) })
	if len(got) != 1 {
		t.Fatalf("answers %+v", got)
	}
	return string(got[0].Result)
}

func TestCallAboutAProjectBeingScannedWaitsForTheScan(t *testing.T) {
	// Given a scan of the workspace's project that ends shortly
	s := newTestShim(t)
	var running atomic.Bool
	running.Store(true)
	var duringScan atomic.Bool
	localAnswering(t, s, func() { duringScan.Store(running.Load()) })
	fakeScans(t, "acme_web", &running)
	go func() {
		time.Sleep(60 * time.Millisecond)
		running.Store(false)
	}()
	// When the agent asks about the project in the same turn
	got := callText(t, s, `{"name":"get_component_measures","arguments":{}}`)
	// Then the call reaches SonarQube only after the scan ended, without a note
	if duringScan.Load() {
		t.Error("the call reached SonarQube while the scan was still running")
	}
	if strings.Contains(got, "still running") {
		t.Errorf("note on a fresh answer: %s", got)
	}
}

func TestCallDuringALongScanSaysTheAnswerIsFromThePreviousAnalysis(t *testing.T) {
	// Given a scan of the project that outlasts the wait
	s := newTestShim(t)
	localAnswering(t, s, nil)
	var running atomic.Bool
	running.Store(true)
	fakeScans(t, "acme_web", &running)
	scanWait = 30 * time.Millisecond
	// When the agent asks about it
	start := time.Now()
	got := callText(t, s, `{"name":"get_component_measures","arguments":{"projectKey":"acme_web"}}`)
	// Then it gets the answer after the bounded wait, with a note not to poll
	if time.Since(start) < scanWait {
		t.Errorf("answered after %s, before the wait ended", time.Since(start))
	}
	if !strings.Contains(got, "measures") || !strings.Contains(got, "still running") || !strings.Contains(got, "instead of polling") {
		t.Errorf("answer = %s", got)
	}
}

func TestCallAboutAnotherProjectDoesNotWaitForAScan(t *testing.T) {
	// Given a scan of another project that never ends
	s := newTestShim(t)
	calls := localAnswering(t, s, nil)
	var running atomic.Bool
	running.Store(true)
	fakeScans(t, "other", &running)
	scanWait = 5 * time.Second
	// When the agent asks about its own project
	start := time.Now()
	got := callText(t, s, `{"name":"get_component_measures","arguments":{}}`)
	// Then it is answered at once
	if time.Since(start) > time.Second || calls.Load() != 1 || strings.Contains(got, "still running") {
		t.Errorf("took %s, sent %d, answer %s", time.Since(start), calls.Load(), got)
	}
}
