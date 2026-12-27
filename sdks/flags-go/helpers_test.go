package flags

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"sync"
	"testing"
	"time"

	analytics "github.com/wrapt-sh/analytics-go"
)

// receiver is a fake analytics endpoint (sdks/analytics-go's receiver pattern).
type receiver struct {
	srv *httptest.Server
	mu  sync.Mutex
	msg []map[string]any
}

func newReceiver(t *testing.T) *receiver {
	t.Helper()
	r := &receiver{}
	r.srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		raw, _ := io.ReadAll(req.Body)
		var body struct {
			Batch []map[string]any `json:"batch"`
		}
		_ = json.Unmarshal(raw, &body)
		r.mu.Lock()
		r.msg = append(r.msg, body.Batch...)
		r.mu.Unlock()
		w.WriteHeader(200)
	}))
	t.Cleanup(r.srv.Close)
	return r
}

func (r *receiver) messages() []map[string]any {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]map[string]any(nil), r.msg...)
}

type quietLogger struct{}

func (quietLogger) Logf(string, ...interface{})   {}
func (quietLogger) Errorf(string, ...interface{}) {}

func newAnalytics(t *testing.T, r *receiver) *analytics.Client {
	t.Helper()
	a, err := analytics.New("wk_test_example", analytics.Config{
		Host: r.srv.URL, Interval: 10 * time.Millisecond, Release: "1.0.0",
		Environment: "test", Namespace: "shop", Logger: quietLogger{},
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = a.Close() })
	return a
}

// flush sends everything queued and returns the exposure messages received.
func flush(t *testing.T, a *analytics.Client, r *receiver) []map[string]any {
	t.Helper()
	// Let the analytics pump hand every message to its transport before
	// Flush swaps the transport (a Flush racing a hand-off is analytics-go's
	// business, not ours).
	eventually(t, "analytics queue", func() bool { return a.Stats().Queued == 0 })
	time.Sleep(40 * time.Millisecond)
	if err := a.Flush(context.Background()); err != nil {
		t.Fatal(err)
	}
	var out []map[string]any
	for _, m := range r.messages() {
		if m["event"] == "experiment_exposure" {
			out = append(out, m)
		}
	}
	return out
}

// payload builders -----------------------------------------------------------

type obj = map[string]any

// expRule builds a two-arm experiment rule; unit is the hash attribute.
func expRule(key, hashAttr string, extra obj) obj {
	r := obj{
		"key": key, "seed": "0123456789abcdef", "hashVersion": 2, "hashAttribute": hashAttr,
		"variations": []any{false, true}, "weights": []any{0.5, 0.5}, "coverage": 1.0,
		"meta": []any{obj{"key": "A"}, obj{"key": "B"}},
	}
	for k, v := range extra {
		r[k] = v
	}
	return r
}

func payload(features, experiments obj) []byte {
	b, err := json.Marshal(obj{
		"format": 1, "client_key": "sdk-example", "kind": "server", "payload_version": "17",
		"features": features, "experiments": experiments,
	})
	if err != nil {
		panic(err)
	}
	return b
}

func entry(unit string, phase int) obj {
	return obj{"id": "0190aaaa-0000-7000-8000-000000000001", "unit_type": unit, "phase": phase}
}

// onePayload: flag "new-pricing" with experiment AB-1 on the given unit.
func onePayload(unit, hashAttr string, extra obj) []byte {
	return payload(
		obj{"new-pricing": obj{"defaultValue": false, "rules": []any{expRule("AB-1", hashAttr, extra)}}},
		obj{"AB-1": entry(unit, 2)},
	)
}

// newClient builds a Client without network delivery and loads raw as payload.
func newClient(t *testing.T, cfg Config, raw []byte) *Client {
	t.Helper()
	if cfg.ClientKey == "" {
		cfg.ClientKey = "sdk-example"
	}
	if cfg.FlagsHost == "" {
		cfg.FlagsHost = "https://flags.example/flags/v1"
	}
	cfg.PollInterval = -1 // no background polling in unit tests
	if cfg.HTTPClient == nil {
		cfg.HTTPClient = &http.Client{Transport: noNetwork{}}
	}
	c, err := New(context.Background(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = c.Close() })
	if raw != nil {
		if err := c.setPayload(raw); err != nil {
			t.Fatal(err)
		}
	}
	return c
}

// A uuid with a fixed bucket for the 0123456789abcdef seed is not needed:
// tests search for ids with the wanted variation through the public API.
func idFor(t *testing.T, c *Client, want string, anon bool) string {
	t.Helper()
	for i := 0; i < 5000; i++ {
		id := "unit-" + itoa(i)
		var ev *Evaluator
		if anon {
			ev = c.newEval(Identity{AnonymousID: id}, nil, false, "server", nil)
		} else {
			ev = c.newEval(Identity{UserID: id}, nil, false, "server", nil)
		}
		if v, ok := ev.GetVariant("AB-1"); ok && v == want {
			return id
		}
	}
	t.Fatalf("no id for variation %s", want)
	return ""
}

func itoa(i int) string {
	b, _ := json.Marshal(i)
	return string(b)
}

func analyticsConsent(analyticsValue string) *analytics.Consent {
	return &analytics.Consent{Analytics: analyticsValue}
}

func analyticsGroup(userID, groupID string) analytics.Group {
	return analytics.Group{UserID: userID, GroupID: groupID}
}

// noNetwork fails every request at once: unit tests load payloads directly.
type noNetwork struct{}

func (noNetwork) RoundTrip(*http.Request) (*http.Response, error) {
	return nil, errNoNetwork
}

var errNoNetwork = errors.New("no network in this test")
