// A small web server, with Go's standard library only. Run it with `go run .`, then open http://localhost:3002.
package main

import (
	"encoding/json"
	"fmt"
	"log"
	"net/http"
	"sync/atomic"
)

const port = 3002

// How many times the page was shown.
var visits atomic.Int64

func main() {
	http.HandleFunc("GET /{$}", func(w http.ResponseWriter, r *http.Request) {
		n := visits.Add(1)
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		fmt.Fprint(w, page(n))
	})
	http.HandleFunc("GET /api/hello", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(map[string]any{"message": "Hello from Go", "visits": visits.Load()})
	})
	fmt.Printf("Listening on http://localhost:%d\n", port)
	log.Fatal(http.ListenAndServe(fmt.Sprintf("0.0.0.0:%d", port), nil))
}

func page(visits int64) string {
	return fmt.Sprintf(`<!doctype html>
<meta charset="utf-8">
<title>Hello from Go</title>
<style>body { font: 16px/1.5 system-ui, sans-serif; max-width: 40rem; margin: 3rem auto; padding: 0 1rem }</style>
<h1>Hello from Go</h1>
<p>A Go program, running in the machine in your browser, made this page. Times shown: %d.</p>
<p>The same as JSON: <a href="/api/hello">/api/hello</a></p>
`, visits)
}
