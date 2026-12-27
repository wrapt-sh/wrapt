package analytics

import (
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"sort"
	"strconv"
	"sync"
	"testing"
	"time"
)

// scripted is one canned response; after the script is exhausted the
// receiver answers 200.
type scripted struct {
	status     int
	retryAfter int
}

type recorded struct {
	Path    string
	Method  string
	User    string
	Pass    string
	HasAuth bool
	At      time.Time
	Body    map[string]any
	Batch   []map[string]any
}

type receiver struct {
	t      *testing.T
	srv    *httptest.Server
	mu     sync.Mutex
	script []scripted
	reqs   []recorded
	gate   chan struct{} // when non-nil, handlers block until it is closed
}

func newReceiver(t *testing.T, script ...scripted) *receiver {
	t.Helper()
	r := &receiver{t: t, script: script}
	r.srv = httptest.NewServer(http.HandlerFunc(r.handle))
	t.Cleanup(r.srv.Close)
	return r
}

func (r *receiver) handle(w http.ResponseWriter, req *http.Request) {
	raw, _ := io.ReadAll(req.Body)
	rec := recorded{Path: req.URL.Path, Method: req.Method, At: time.Now()}
	rec.User, rec.Pass, rec.HasAuth = req.BasicAuth()
	_ = json.Unmarshal(raw, &rec.Body)
	if b, ok := rec.Body["batch"].([]any); ok {
		for _, m := range b {
			rec.Batch = append(rec.Batch, m.(map[string]any))
		}
	}
	r.mu.Lock()
	gate := r.gate
	var s scripted
	if len(r.script) > 0 {
		s, r.script = r.script[0], r.script[1:]
	} else {
		s = scripted{status: 200}
	}
	r.reqs = append(r.reqs, rec)
	r.mu.Unlock()
	if gate != nil {
		<-gate
	}
	if s.retryAfter > 0 {
		w.Header().Set("Retry-After", strconv.Itoa(s.retryAfter))
	}
	w.WriteHeader(s.status)
}

func (r *receiver) url() string { return r.srv.URL }

func (r *receiver) requests() []recorded {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]recorded(nil), r.reqs...)
}

// messages returns every received message in arrival order.
func (r *receiver) messages() []map[string]any {
	var out []map[string]any
	for _, q := range r.requests() {
		out = append(out, q.Batch...)
	}
	return out
}

func (r *receiver) ids() []string {
	var ids []string
	for _, m := range r.messages() {
		ids = append(ids, m["messageId"].(string))
	}
	sort.Strings(ids)
	return ids
}

func waitFor(t *testing.T, d time.Duration, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(d)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for %s", what)
}

// testConfig is a fast config pointing at the receiver.
func testConfig(r *receiver) Config {
	return Config{
		Host:        r.url(),
		Interval:    20 * time.Millisecond,
		Release:     "1.2.3",
		Environment: "test",
		Namespace:   "shop",
		Logger:      silentLogger{},
	}
}

type silentLogger struct{}

func (silentLogger) Logf(string, ...interface{})   {}
func (silentLogger) Errorf(string, ...interface{}) {}

func mustClient(t *testing.T, cfg Config) *Client {
	t.Helper()
	c, err := New("wk_test_key", cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = c.Close() })
	return c
}
