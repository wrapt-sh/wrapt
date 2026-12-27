package flags

import (
	"context"
	"net/http"
	"net/http/httptest"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"
)

// fakeCDN serves {prefix}/sdk-example.json with ETag support and a script of
// responses (status 0 = the normal 200 with the current body).
type fakeCDN struct {
	srv    *httptest.Server
	mu     sync.Mutex
	body   []byte
	etag   string
	script []scriptedResponse
	reqs   []cdnRequest
	hang   chan struct{}
}

type scriptedResponse struct {
	status int
	body   string
	hang   bool
}

type cdnRequest struct {
	Path        string
	IfNoneMatch string
}

func newFakeCDN(t *testing.T, body []byte) *fakeCDN {
	t.Helper()
	f := &fakeCDN{body: body, etag: `"v1"`, hang: make(chan struct{})}
	f.srv = httptest.NewServer(http.HandlerFunc(f.handle))
	t.Cleanup(func() {
		close(f.hang)
		f.srv.Close()
	})
	return f
}

func (f *fakeCDN) handle(w http.ResponseWriter, r *http.Request) {
	f.mu.Lock()
	f.reqs = append(f.reqs, cdnRequest{r.URL.Path, r.Header.Get("If-None-Match")})
	var s scriptedResponse
	if len(f.script) > 0 {
		s, f.script = f.script[0], f.script[1:]
	}
	body, etag := f.body, f.etag
	f.mu.Unlock()
	if s.hang {
		select {
		case <-f.hang:
		case <-r.Context().Done():
		}
		return
	}
	if s.status != 0 && s.status != 200 {
		w.WriteHeader(s.status)
		_, _ = w.Write([]byte(s.body))
		return
	}
	if s.body != "" {
		body = []byte(s.body)
	}
	if r.Header.Get("If-None-Match") == etag && s.body == "" {
		w.WriteHeader(http.StatusNotModified)
		return
	}
	w.Header().Set("ETag", etag)
	w.Header().Set("Content-Type", "application/json")
	_, _ = w.Write(body)
}

func (f *fakeCDN) publish(body []byte, etag string) {
	f.mu.Lock()
	f.body, f.etag = body, etag
	f.mu.Unlock()
}

func (f *fakeCDN) enqueue(s ...scriptedResponse) {
	f.mu.Lock()
	f.script = append(f.script, s...)
	f.mu.Unlock()
}

func (f *fakeCDN) requests() []cdnRequest {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]cdnRequest(nil), f.reqs...)
}

func (f *fakeCDN) host() string { return f.srv.URL + "/flags/v1" }

func eventually(t *testing.T, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(2 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for %s", what)
}

func startClient(t *testing.T, cdn *fakeCDN, mod func(*Config)) *Client {
	t.Helper()
	cfg := Config{ClientKey: "sdk-example", FlagsHost: cdn.host(), PollInterval: 15 * time.Millisecond, RequestTimeout: 300 * time.Millisecond}
	if mod != nil {
		mod(&cfg)
	}
	c, err := New(context.Background(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = c.Close() })
	return c
}

func readyOK(t *testing.T, c *Client) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := c.Ready(ctx); err != nil {
		t.Fatal(err)
	}
}

func TestDeliveryFetchesAtStartAndSendsIfNoneMatch(t *testing.T) {
	cdn := newFakeCDN(t, onePayload("visitor", "visitor_id", nil))
	c := startClient(t, cdn, nil)
	readyOK(t, c)
	if !c.HasPayload() || c.PayloadVersion() != "17" {
		t.Fatalf("payload not loaded: %v %q", c.HasPayload(), c.PayloadVersion())
	}
	eventually(t, "304 polls", func() bool { return c.Stats().FetchNotModified >= 2 })
	reqs := cdn.requests()
	if reqs[0].Path != "/flags/v1/sdk-example.json" || reqs[0].IfNoneMatch != "" {
		t.Fatalf("first request %+v", reqs[0])
	}
	if reqs[1].IfNoneMatch != `"v1"` {
		t.Fatalf("second request %+v", reqs[1])
	}
	if !c.Evaluator(Identity{AnonymousID: "a"}, nil).IsOn("new-pricing") && c.Stats().FetchOK != 1 {
		t.Fatalf("stats %+v", c.Stats())
	}
}

func TestDeliveryDefaultPollIntervalIs30Seconds(t *testing.T) {
	c := newClient(t, Config{}, nil)
	if c.cfg.PollInterval != -1 {
		t.Fatal("test client has polling off")
	}
	c2, err := New(context.Background(), Config{ClientKey: "k", FlagsHost: "https://flags.example/flags/v1", HTTPClient: &http.Client{Transport: noNetwork{}}})
	if err != nil {
		t.Fatal(err)
	}
	defer c2.Close()
	if c2.cfg.PollInterval != 30*time.Second {
		t.Fatalf("default poll interval %v", c2.cfg.PollInterval)
	}
}

func TestDeliveryKeepsLastGoodOnErrors(t *testing.T) {
	cdn := newFakeCDN(t, onePayload("visitor", "visitor_id", nil))
	c := startClient(t, cdn, func(cfg *Config) { cfg.PollInterval = 10 * time.Millisecond })
	readyOK(t, c)
	if c.PayloadVersion() != "17" {
		t.Fatal("no payload")
	}
	cdn.enqueue(
		scriptedResponse{status: 500},
		scriptedResponse{hang: true}, // timeout (RequestTimeout 300 ms)
		scriptedResponse{status: 200, body: `{not json`},
		scriptedResponse{status: 200, body: `{"format":2,"features":{}}`},
	)
	eventually(t, "errors counted", func() bool {
		s := c.Stats()
		return s.FetchErrors >= 2 && s.PayloadErrors >= 2
	})
	if c.PayloadVersion() != "17" || !c.Evaluator(Identity{AnonymousID: "a"}, nil).newKeepAlive() {
		t.Fatal("the last good payload must be kept")
	}
}

func (e *Evaluator) newKeepAlive() bool { _, ok := e.c.snap.Load().experiments["AB-1"]; return ok }

func TestDeliveryDefaultsBeforeAnyPayloadAndAfterFirstFailure(t *testing.T) {
	cdn := newFakeCDN(t, nil)
	cdn.enqueue(scriptedResponse{status: 503}, scriptedResponse{status: 503}, scriptedResponse{status: 503})
	c := startClient(t, cdn, func(cfg *Config) { cfg.PollInterval = time.Hour })
	readyOK(t, c) // returns after the first attempt, even though it failed
	if c.HasPayload() {
		t.Fatal("no payload expected")
	}
	ev := c.Evaluator(Identity{UserID: "u"}, nil)
	if ev.IsOn("new-pricing") || ev.GetValue("new-pricing", "fallback") != "fallback" {
		t.Fatal("defaults before any payload")
	}
	if c.Stats().FetchErrors != 1 {
		t.Fatalf("stats %+v", c.Stats())
	}
}

func TestReadyReturnsAfterFirstAttemptNotBefore(t *testing.T) {
	cdn := newFakeCDN(t, onePayload("visitor", "visitor_id", nil))
	cdn.enqueue(scriptedResponse{hang: true})
	c := startClient(t, cdn, func(cfg *Config) { cfg.PollInterval = time.Hour; cfg.RequestTimeout = 150 * time.Millisecond })
	ctx, cancel := context.WithTimeout(context.Background(), 40*time.Millisecond)
	defer cancel()
	if err := c.Ready(ctx); err == nil {
		t.Fatal("Ready must wait for the first attempt")
	}
	readyOK(t, c) // after the timeout the attempt is over
	if c.HasPayload() || c.Stats().FetchErrors != 1 {
		t.Fatalf("stats %+v", c.Stats())
	}
}

func TestKillSwitchPublishedOnTheCDNTakesEffectAfterTheNextPoll(t *testing.T) {
	cdn := newFakeCDN(t, onePayload("visitor", "visitor_id", nil))
	c := startClient(t, cdn, nil)
	readyOK(t, c)
	id := idFor(t, c, "B", true)
	if !c.Evaluator(Identity{AnonymousID: id}, nil).IsOn("new-pricing") {
		t.Fatal("B is on before the kill switch")
	}
	killed := payload(
		obj{"new-pricing": obj{"defaultValue": false, "rules": []any{obj{"force": false}, expRule("AB-1", "visitor_id", nil)}}},
		obj{"AB-1": entry("visitor", 2)},
	)
	cdn.publish(killed, `"v2"`)
	eventually(t, "kill switch", func() bool {
		return !c.Evaluator(Identity{AnonymousID: id}, nil).IsOn("new-pricing")
	})
	eventually(t, "conditional requests with the new etag", func() bool {
		reqs := cdn.requests()
		return reqs[len(reqs)-1].IfNoneMatch == `"v2"`
	})
}

func TestCloseStopsPollingWithoutLeakingGoroutines(t *testing.T) {
	cdn := newFakeCDN(t, onePayload("visitor", "visitor_id", nil))
	before := runtime.NumGoroutine()
	c, err := New(context.Background(), Config{ClientKey: "sdk-example", FlagsHost: cdn.host(), PollInterval: 5 * time.Millisecond})
	if err != nil {
		t.Fatal(err)
	}
	readyOK(t, c)
	_ = c.Close()
	_ = c.Close() // idempotent
	n := len(cdn.requests())
	time.Sleep(60 * time.Millisecond)
	if got := len(cdn.requests()); got != n {
		t.Fatalf("polled after Close: %d -> %d", n, got)
	}
	cdn.srv.CloseClientConnections()
	eventually(t, "goroutines", func() bool { return runtime.NumGoroutine() <= before+2 })
}

func TestContextCancelStopsPolling(t *testing.T) {
	cdn := newFakeCDN(t, onePayload("visitor", "visitor_id", nil))
	ctx, cancel := context.WithCancel(context.Background())
	c, err := New(ctx, Config{ClientKey: "sdk-example", FlagsHost: cdn.host(), PollInterval: 5 * time.Millisecond})
	if err != nil {
		t.Fatal(err)
	}
	readyOK(t, c)
	cancel()
	<-c.done
	if !c.HasPayload() {
		t.Fatal("payload stays after the context ends")
	}
}

func TestNewValidatesConfig(t *testing.T) {
	if _, err := New(context.Background(), Config{FlagsHost: "https://flags.example/flags/v1"}); err == nil {
		t.Fatal("ClientKey required")
	}
	if _, err := New(context.Background(), Config{ClientKey: "k"}); err == nil {
		t.Fatal("FlagsHost required")
	}
	if _, err := New(context.Background(), Config{ClientKey: "k", FlagsHost: "https://flags.example", PolicyKeys: map[string]string{"k1": "!!"}}); err == nil || !strings.Contains(err.Error(), "k1") {
		t.Fatalf("bad policy key: %v", err)
	}
}
