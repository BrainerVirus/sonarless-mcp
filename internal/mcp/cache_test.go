package mcp

import (
	"encoding/json"
	"os"
	"runtime"
	"sync"
	"testing"
)

// Concurrent stores (the client's tools/list, a call's schema fetch, an
// initialize) never leave the cache empty or without an entry another store
// wrote: a call reading it meanwhile must still find the tool schemas, and the
// file the next process starts from stays whole.
func TestConcurrentStoresKeepTheCacheWhole(t *testing.T) {
	s := newTestShim(t) // has tools/list cached
	path := s.cacheFile()
	const writers, rounds = 4, 200
	var wg sync.WaitGroup
	for w := 0; w < writers; w++ {
		wg.Add(1)
		go func(w int) {
			defer wg.Done()
			for i := 0; i < rounds; i++ {
				if w%2 == 0 {
					s.store("tools/list", json.RawMessage(toolsList))
				} else {
					s.store("initialize", json.RawMessage(`{"serverInfo":{"name":"fake"}}`))
				}
			}
		}(w)
	}
	done := make(chan struct{})
	go func() { wg.Wait(); close(done) }()
	for reads := 0; ; reads++ {
		// What a call in this process sees: never without the schemas.
		if toolSchema("get_component_measures", s.cached("tools/list")) == nil {
			t.Fatalf("read %d: tools/list missing from the cache while stores ran", reads)
		}
		// What another process sees: a read may fail while the file is
		// replaced (Windows locks a file being renamed over; macOS readers can
		// fail transiently), but a read that succeeds has the whole cache. On
		// Linux the rename is atomic, so a read never fails.
		c, err := readCache(path)
		switch {
		case err != nil && runtime.GOOS == "linux":
			t.Fatalf("read %d: cache file unreadable while stores ran: %v", reads, err)
		case err == nil && toolSchema("get_component_measures", c["tools/list"]) == nil:
			t.Fatalf("read %d: cache file without tools/list while stores ran", reads)
		}
		select {
		case <-done:
			forgetCache(path) // as a new process: only the file
			if s.cached("initialize") == nil || s.cached("tools/list") == nil {
				t.Fatal("the cache file lost an entry after the stores")
			}
			return
		default:
		}
	}
}

// A cache file that can't be parsed is unknown, not empty: the call finds
// nothing, and a store keeps the entries this process already knew.
func TestUnreadableCacheIsUnknownNotEmpty(t *testing.T) {
	s := newTestShim(t)
	path := s.cacheFile()
	s.store("initialize", json.RawMessage(`{"a":1}`))
	if err := os.WriteFile(path, []byte(`{"tools/list":`), 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := readCache(path); err == nil {
		t.Fatal("partial JSON read as a cache")
	}
	s.store("initialize", json.RawMessage(`{"a":2}`))
	forgetCache(path)
	if toolSchema("get_component_measures", s.cached("tools/list")) == nil {
		t.Error("a store over an unreadable file dropped tools/list")
	}
	if got := string(s.cached("initialize")); got != `{"a":2}` {
		t.Errorf("initialize = %s", got)
	}
}

func forgetCache(path string) {
	cacheMu.Lock()
	delete(cacheMem, path)
	cacheMu.Unlock()
}

// clearCache empties the cache, on disk and in memory, as on a first start.
func clearCache(s *Shim) {
	_ = os.Remove(s.cacheFile())
	forgetCache(s.cacheFile())
}
