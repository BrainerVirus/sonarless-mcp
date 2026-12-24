// Command fakesonar is a SonarQube stand-in for the Blood experiment. PUT
// /__set takes {"/api/path": {"status": 200, "body": "..."}} and clears the
// log; GET /__log returns the requests since. It prints its address.
package main

import (
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"sync"
)

type answer struct {
	Status int    `json:"status"`
	Body   string `json:"body"`
}

func main() {
	var mu sync.Mutex
	answers := map[string]answer{}
	log := []string{}
	h := func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		mu.Lock()
		defer mu.Unlock()
		switch r.URL.Path {
		case "/__set":
			answers = map[string]answer{}
			log = []string{}
			_ = json.Unmarshal(body, &answers)
			return
		case "/__log":
			_ = json.NewEncoder(w).Encode(log)
			return
		}
		if len(log) < 1000 {
			log = append(log, fmt.Sprintf("%s %s %s %s %s", r.Method, r.URL.RequestURI(), body, r.Header.Get("Authorization"), r.Header.Get("Content-Type")))
		}
		a, ok := answers[r.URL.Path]
		if !ok {
			a.Status = http.StatusNotFound
		}
		w.Header().Set("Content-Type", "application/json")
		if a.Status != 0 {
			w.WriteHeader(a.Status)
		}
		_, _ = io.WriteString(w, a.Body)
	}
	l, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		panic(err)
	}
	fmt.Println(l.Addr())
	panic(http.Serve(l, http.HandlerFunc(h)))
}
