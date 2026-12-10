package mcp

import (
	"encoding/json"
	"sync"
	"testing"
)

// Concurrent stores (the client's tools/list, a call's schema fetch, an
// initialize) never leave the cache empty or without an entry another store
// wrote: a call reading it meanwhile must still find the tool schemas.
func TestConcurrentStoresKeepTheCacheWhole(t *testing.T) {
	s := newTestShim(t) // has tools/list cached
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
		if toolSchema("get_component_measures", s.cached("tools/list")) == nil {
			t.Fatalf("read %d: tools/list missing from the cache while stores ran", reads)
		}
		select {
		case <-done:
			if s.cached("initialize") == nil {
				t.Fatal("initialize missing from the cache after the stores")
			}
			return
		default:
		}
	}
}
