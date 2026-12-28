package flags

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"reflect"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	analytics "github.com/wrapt-sh/analytics-go"
)

const policyDir = "../conformance/vectors/flags/policy/"

func TestPolicyConformanceVectors(t *testing.T) {
	var pub map[string]string
	readJSON(t, policyDir+"public-keys.json", &pub)
	var cases []struct {
		Name     string   `json:"name"`
		Segments []string `json:"jws_segments"`
		Now      int64    `json:"now"`
		Expect   struct {
			OK     bool            `json:"ok"`
			Policy json.RawMessage `json:"policy"`
			Reason string          `json:"reason"`
		} `json:"expect"`
	}
	readJSON(t, policyDir+"cases.json", &cases)
	keys, err := buildKeyring(pub)
	if err != nil {
		t.Fatal(err)
	}
	if len(cases) < 20 {
		t.Fatalf("%d cases", len(cases))
	}
	for _, tc := range cases {
		t.Run(tc.Name, func(t *testing.T) {
			p, err := verifyPolicy(strings.Join(tc.Segments, "."), keys, time.Unix(tc.Now, 0))
			if tc.Expect.OK {
				if err != nil {
					t.Fatal(err)
				}
				var want policy
				if err := json.Unmarshal(tc.Expect.Policy, &want); err != nil {
					t.Fatal(err)
				}
				if !reflect.DeepEqual(*p, want) {
					t.Fatalf("policy %+v, want %+v", *p, want)
				}
				return
			}
			pe, ok := err.(*policyError)
			if !ok || pe.reason != tc.Expect.Reason {
				t.Fatalf("error %v, want reason %s", err, tc.Expect.Reason)
			}
		})
	}
}

// The mode of a country value (modes.json), through the header of a request,
// in every consent state.
func TestPolicyModeConformanceVectors(t *testing.T) {
	var cases []struct {
		Name   string `json:"name"`
		Policy struct {
			DefaultMode string            `json:"default_mode"`
			Modes       map[string]string `json:"modes"`
		} `json:"policy"`
		Country *string        `json:"country"`
		Mode    analytics.Mode `json:"mode"`
	}
	readJSON(t, policyDir+"modes.json", &cases)
	if len(cases) < 40 {
		t.Fatalf("%d cases", len(cases))
	}
	for _, tc := range cases {
		t.Run(tc.Name, func(t *testing.T) {
			now := time.Now()
			s := newSigner(t, "k1")
			modes := obj{}
			for cc, m := range tc.Policy.Modes {
				modes[cc] = m
			}
			c := policyClient(t, newFakePolicy(t, s.policy(t, now.Add(time.Hour), tc.Policy.DefaultMode, modes)), s, &now)
			visit := func(cookies map[string]string) (*Visitor, bool) {
				req := request("/pricing", "", cookies, nil)
				if tc.Country != nil {
					req.Header.Set("CloudFront-Viewer-Country", *tc.Country)
				}
				rec := httptest.NewRecorder()
				v, err := c.Visitor(rec, req, nil)
				if err != nil {
					t.Fatal(err)
				}
				if v.Mode != tc.Mode {
					t.Fatalf("mode %s, want %s", v.Mode, tc.Mode)
				}
				return v, cookieNamed(rec, "_hx_id") != nil
			}
			full := tc.Mode == analytics.Full
			if v, issued := visit(nil); v.Enrolled != full || issued != full {
				t.Errorf("undecided: enrolled %v, issued %v, want %v", v.Enrolled, issued, full)
			}
			// an identifier from before is ignored where it could not be issued now
			if v, issued := visit(map[string]string{"_hx_id": goodID}); (v.VisitorID == goodID) != full || issued {
				t.Errorf("existing id: %q, issued %v", v.VisitorID, issued)
			}
			// the visitor's own decision counts in every mode
			if v, issued := visit(consent("1")); !v.Enrolled || !issued {
				t.Errorf("agreed: enrolled %v, issued %v", v.Enrolled, issued)
			}
			if v, issued := visit(merge(consent("0"), map[string]string{"_hx_id": goodID})); v.Enrolled || issued {
				t.Errorf("refused: enrolled %v, issued %v", v.Enrolled, issued)
			}
		})
	}
}

func readJSON(t *testing.T, path string, into any) {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(b, into); err != nil {
		t.Fatal(err)
	}
}

// signer signs policies with a runtime key.
type signer struct {
	kid  string
	priv ed25519.PrivateKey
	pub  string
}

func newSigner(t *testing.T, kid string) *signer {
	t.Helper()
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return &signer{kid: kid, priv: priv, pub: base64.RawURLEncoding.EncodeToString(pub)}
}

func (s *signer) sign(t *testing.T, header, payload any) string {
	t.Helper()
	h, _ := json.Marshal(header)
	p, _ := json.Marshal(payload)
	in := base64.RawURLEncoding.EncodeToString(h) + "." + base64.RawURLEncoding.EncodeToString(p)
	return in + "." + base64.RawURLEncoding.EncodeToString(ed25519.Sign(s.priv, []byte(in)))
}

func (s *signer) policy(t *testing.T, expires time.Time, defaultMode string, modes obj) string {
	return s.sign(t, obj{"alg": "EdDSA", "kid": s.kid}, obj{
		"version": 1, "issued_at": expires.Add(-24 * time.Hour).Unix(), "expires_at": expires.Unix(),
		"default_mode": defaultMode, "modes": modes, "consent_cookie": "_hx_consent",
	})
}

// fakePolicy serves a scripted policy document at /_hx/policy.
type fakePolicy struct {
	srv   *httptest.Server
	mu    sync.Mutex
	body  string
	code  int
	delay time.Duration
	hits  atomic.Int64
}

func newFakePolicy(t *testing.T, body string) *fakePolicy {
	f := &fakePolicy{body: body, code: 200}
	f.srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		f.hits.Add(1)
		f.mu.Lock()
		body, code, delay := f.body, f.code, f.delay
		f.mu.Unlock()
		if r.URL.Path != "/_hx/policy" {
			w.WriteHeader(404)
			return
		}
		time.Sleep(delay)
		w.Header().Set("Content-Type", "application/jose")
		w.WriteHeader(code)
		_, _ = w.Write([]byte(body))
	}))
	t.Cleanup(f.srv.Close)
	return f
}

func (f *fakePolicy) set(body string, code int) {
	f.mu.Lock()
	f.body, f.code = body, code
	f.mu.Unlock()
}

func policyClient(t *testing.T, f *fakePolicy, s *signer, now *time.Time) *Client {
	return newClient(t, Config{APIHost: f.srv.URL, PolicyKeys: map[string]string{s.kid: s.pub},
		HTTPClient: &http.Client{Timeout: time.Second}, Now: func() time.Time { return *now }}, nil)
}

func TestPolicyModesCountryAndDefault(t *testing.T) {
	now := time.Date(2026, 10, 27, 12, 0, 0, 0, time.UTC)
	s := newSigner(t, "k1")
	f := newFakePolicy(t, s.policy(t, now.Add(24*time.Hour), "full", obj{"DE": "consent_required", "FR": "exempt_measurement"}))
	c := policyClient(t, f, s, &now)
	ctx := context.Background()
	for country, want := range map[string]analytics.Mode{"DE": "consent_required", "FR": "exempt_measurement", "US": "full", "": "consent_required"} {
		if m, _ := c.modeFor(ctx, country); m != want {
			t.Errorf("%q: %s, want %s", country, m, want)
		}
	}
	if f.hits.Load() != 1 {
		t.Fatalf("%d fetches, want 1 (cached)", f.hits.Load())
	}
}

func TestPolicyCacheOneHourAndNeverPastExpiry(t *testing.T) {
	now := time.Date(2026, 10, 27, 12, 0, 0, 0, time.UTC)
	s := newSigner(t, "k1")
	f := newFakePolicy(t, s.policy(t, now.Add(30*time.Minute), "full", obj{}))
	c := policyClient(t, f, s, &now)
	ctx := context.Background()
	c.modeFor(ctx, "US")
	now = now.Add(29 * time.Minute)
	c.modeFor(ctx, "US")
	if f.hits.Load() != 1 {
		t.Fatalf("fetches %d", f.hits.Load())
	}
	f.set(s.policy(t, now.Add(48*time.Hour), "consent_required", obj{}), 200)
	now = now.Add(2 * time.Minute) // past the first policy's expires_at
	if m, _ := c.modeFor(ctx, "US"); m != "consent_required" || f.hits.Load() != 2 {
		t.Fatalf("mode %s, fetches %d", m, f.hits.Load())
	}
	now = now.Add(59 * time.Minute) // valid for 48 h, but cached for an hour only
	c.modeFor(ctx, "US")
	if f.hits.Load() != 2 {
		t.Fatalf("fetches %d", f.hits.Load())
	}
	now = now.Add(2 * time.Minute)
	c.modeFor(ctx, "US")
	if f.hits.Load() != 3 {
		t.Fatalf("fetches %d", f.hits.Load())
	}
}

func TestPolicyFailedRefreshKeepsValidPolicyElseFailsClosed(t *testing.T) {
	now := time.Date(2026, 10, 27, 12, 0, 0, 0, time.UTC)
	s := newSigner(t, "k1")
	f := newFakePolicy(t, s.policy(t, now.Add(5*time.Hour), "full", obj{}))
	c := policyClient(t, f, s, &now)
	ctx := context.Background()
	if m, _ := c.modeFor(ctx, "US"); m != "full" {
		t.Fatalf("mode %s", m)
	}
	f.set("", 500)
	now = now.Add(2 * time.Hour) // cache is stale, policy still valid
	if m, _ := c.modeFor(ctx, "US"); m != "full" {
		t.Fatalf("a failed refresh must keep the valid policy, got %s", m)
	}
	if c.Stats().PolicyErrors != 1 {
		t.Fatalf("stats %+v", c.Stats())
	}
	hits := f.hits.Load()
	c.modeFor(ctx, "US")
	c.modeFor(ctx, "US")
	if f.hits.Load() != hits {
		t.Fatal("retries must be paused after a failure")
	}
	now = now.Add(4 * time.Hour) // policy expired, refresh still failing
	if m, _ := c.modeFor(ctx, "US"); m != "consent_required" {
		t.Fatalf("expired policy must fail closed, got %s", m)
	}
}

func TestPolicyFailsClosedWithoutAnyValidPolicy(t *testing.T) {
	now := time.Date(2026, 10, 27, 12, 0, 0, 0, time.UTC)
	s := newSigner(t, "k1")
	cases := map[string]string{
		"wrong key":   newSigner(t, "k1").policy(t, now.Add(time.Hour), "full", obj{}),
		"expired":     s.policy(t, now.Add(-time.Second), "full", obj{}),
		"not a jws":   "hello",
		"unknown kid": newSigner(t, "k9").policy(t, now.Add(time.Hour), "full", obj{}),
		"wrong alg":   s.sign(t, obj{"alg": "HS256", "kid": "k1"}, obj{"expires_at": now.Add(time.Hour).Unix()}),
		"bad mode":    s.policy(t, now.Add(time.Hour), "weird", obj{}),
		"empty":       "",
	}
	for name, body := range cases {
		f := newFakePolicy(t, body)
		c := policyClient(t, f, s, &now)
		if m, _ := c.modeFor(context.Background(), "US"); m != "consent_required" {
			t.Errorf("%s: mode %s", name, m)
		}
		if c.Stats().PolicyErrors == 0 {
			t.Errorf("%s: error not counted", name)
		}
	}
	c := newClient(t, Config{}, nil) // no APIHost and no PolicyURL
	if m, _ := c.modeFor(context.Background(), "US"); m != "consent_required" {
		t.Fatalf("mode %s", m)
	}
}

func TestPolicySingleFlight(t *testing.T) {
	now := time.Date(2026, 10, 27, 12, 0, 0, 0, time.UTC)
	s := newSigner(t, "k1")
	f := newFakePolicy(t, s.policy(t, now.Add(time.Hour), "full", obj{}))
	f.delay = 100 * time.Millisecond
	c := policyClient(t, f, s, &now)
	var wg sync.WaitGroup
	for i := 0; i < 20; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			c.modeFor(context.Background(), "US")
		}()
	}
	wg.Wait()
	if f.hits.Load() != 1 {
		t.Fatalf("%d fetches, want 1", f.hits.Load())
	}
}

func TestPolicyURLOverridesAPIHostAndBuiltinKeyringIsEmpty(t *testing.T) {
	if len(builtinPolicyKeys) != 0 {
		t.Fatal("the built-in keyring stays empty until DT3 adds the production key")
	}
	c := newClient(t, Config{APIHost: "https://collect.example/", PolicyURL: "https://collect.example/other"}, nil)
	if c.policyURL() != "https://collect.example/other" {
		t.Fatal(c.policyURL())
	}
	c = newClient(t, Config{APIHost: "https://collect.example/"}, nil)
	if c.policyURL() != "https://collect.example/_hx/policy" {
		t.Fatal(c.policyURL())
	}
}

// skewTransport advances a shared clock by step after each response, as a slow
// network would between the start and the end of a request.
type skewTransport struct {
	clock *atomic.Int64 // unix seconds
	step  time.Duration
}

func (s skewTransport) RoundTrip(r *http.Request) (*http.Response, error) {
	resp, err := http.DefaultTransport.RoundTrip(r)
	s.clock.Add(int64(s.step / time.Second))
	return resp, err
}

func skewClient(t *testing.T, f *fakePolicy, s *signer, clock *atomic.Int64, step time.Duration) *Client {
	return newClient(t, Config{APIHost: f.srv.URL, PolicyKeys: map[string]string{s.kid: s.pub},
		HTTPClient: &http.Client{Timeout: time.Second, Transport: skewTransport{clock, step}},
		Now:        func() time.Time { return time.Unix(clock.Load(), 0) }}, nil)
}

func TestPolicyFreshResponseExpiringDuringFetchIsRejected(t *testing.T) {
	start := time.Date(2026, 10, 27, 12, 0, 0, 0, time.UTC)
	var clock atomic.Int64
	clock.Store(start.Unix())
	s := newSigner(t, "k1")
	f := newFakePolicy(t, s.policy(t, start.Add(time.Minute), "full", obj{}))
	c := skewClient(t, f, s, &clock, 2*time.Minute)
	if m, _ := c.modeFor(context.Background(), "US"); m != "consent_required" {
		t.Fatalf("a policy that expired while it was fetched was accepted: mode %s", m)
	}
	if c.Stats().PolicyErrors != 1 {
		t.Fatalf("stats %+v", c.Stats())
	}
}

func TestPolicyCachedFallbackExpiringDuringFailedFetchIsNotUsed(t *testing.T) {
	start := time.Date(2026, 10, 27, 12, 0, 0, 0, time.UTC)
	var clock atomic.Int64
	clock.Store(start.Unix())
	s := newSigner(t, "k1")
	f := newFakePolicy(t, s.policy(t, start.Add(3*time.Hour), "full", obj{}))
	c := skewClient(t, f, s, &clock, 0)
	if m, _ := c.modeFor(context.Background(), "US"); m != "full" {
		t.Fatalf("mode %s", m)
	}
	f.set("", 500)
	c.http.Transport = skewTransport{&clock, 4 * time.Hour} // the failing request outlasts the cached policy
	clock.Add(int64(2 * time.Hour / time.Second))           // cache is stale; policy still valid at the start
	if m, _ := c.modeFor(context.Background(), "US"); m != "consent_required" {
		t.Fatalf("an expired cached policy was used as fallback: mode %s", m)
	}
}
