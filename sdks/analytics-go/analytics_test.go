package analytics

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"

	segment "github.com/segmentio/analytics-go/v3"
)

func TestNewRequiresHost(t *testing.T) {
	if _, err := New("k", Config{}); err == nil {
		t.Fatal("expected an error when Host is empty")
	}
	if _, err := New("", Config{Host: "https://collect.example"}); err == nil {
		t.Fatal("expected an error when the write key is empty")
	}
}

func TestDefaults(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, Config{Host: r.url(), Logger: silentLogger{}})
	if c.cfg.Interval != 2*time.Second || c.cfg.BatchSize != 100 || c.cfg.MaxQueue != 10000 {
		t.Fatalf("defaults: %+v", c.cfg)
	}
}

func TestBasicAuthPathAndBody(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, testConfig(r))
	if err := c.Track(Track{UserID: "u1", Event: "plan_upgraded"}); err != nil {
		t.Fatal(err)
	}
	if err := c.Flush(context.Background()); err != nil {
		t.Fatal(err)
	}
	reqs := r.requests()
	if len(reqs) != 1 {
		t.Fatalf("requests: %d", len(reqs))
	}
	q := reqs[0]
	if q.Method != "POST" || q.Path != "/v1/batch" {
		t.Fatalf("got %s %s", q.Method, q.Path)
	}
	if !q.HasAuth || q.User != "wk_test_key" || q.Pass != "" {
		t.Fatalf("basic auth: %+v", q)
	}
	if _, ok := q.Body["sentAt"]; !ok {
		t.Fatal("body has no sentAt")
	}
	if len(q.Batch) != 1 || q.Batch[0]["type"] != "track" || q.Batch[0]["event"] != "plan_upgraded" {
		t.Fatalf("batch: %+v", q.Batch)
	}
}

func TestHostTrailingSlash(t *testing.T) {
	r := newReceiver(t)
	cfg := testConfig(r)
	cfg.Host += "/"
	c := mustClient(t, cfg)
	_ = c.Track(Track{UserID: "u", Event: "e"})
	_ = c.Flush(context.Background())
	if got := r.requests()[0].Path; got != "/v1/batch" {
		t.Fatalf("path %q", got)
	}
}

func TestBatchByCountAndInterval(t *testing.T) {
	r := newReceiver(t)
	cfg := testConfig(r)
	cfg.Interval = time.Hour // only the count (or Close) may flush
	cfg.BatchSize = 100
	c, err := New("k", cfg)
	if err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 250; i++ {
		if err := c.Track(Track{UserID: "u", Event: "e"}); err != nil {
			t.Fatal(err)
		}
	}
	waitFor(t, 5*time.Second, "two full batches", func() bool { return len(r.requests()) >= 2 })
	for _, q := range r.requests() {
		if len(q.Batch) != 100 {
			t.Fatalf("batch size %d, want 100", len(q.Batch))
		}
	}
	if err := c.Close(); err != nil {
		t.Fatal(err)
	}
	if n := len(r.messages()); n != 250 {
		t.Fatalf("delivered %d, want 250", n)
	}
	if s := c.Stats(); s.Sent != 250 {
		t.Fatalf("stats: %+v", s)
	}

	// A single message goes out when the interval fires, without Close.
	r2 := newReceiver(t)
	cfg2 := testConfig(r2)
	cfg2.Interval = 30 * time.Millisecond
	c2 := mustClient(t, cfg2)
	_ = c2.Track(Track{UserID: "u", Event: "e"})
	waitFor(t, 5*time.Second, "interval flush", func() bool { return len(r2.messages()) == 1 })
}

func TestRetryDeliversEachMessageIDOnce(t *testing.T) {
	r := newReceiver(t, scripted{status: 503}, scripted{status: 200})
	c := mustClient(t, testConfig(r))
	for i := 0; i < 5; i++ {
		_ = c.Track(Track{UserID: "u", Event: fmt.Sprintf("e%d", i)})
	}
	if err := c.Flush(context.Background()); err != nil {
		t.Fatal(err)
	}
	reqs := r.requests()
	if len(reqs) != 2 {
		t.Fatalf("requests %d, want 2 (503 then 200)", len(reqs))
	}
	// The retry resends the same messages; the 200 response carries each id once.
	seen := map[string]int{}
	for _, m := range reqs[1].Batch {
		seen[m["messageId"].(string)]++
	}
	if len(seen) != 5 {
		t.Fatalf("ids in accepted request: %v", seen)
	}
	for id, n := range seen {
		if n != 1 {
			t.Fatalf("id %s delivered %d times in the accepted request", id, n)
		}
	}
	if s := c.Stats(); s.Sent != 5 || s.Failed != 0 {
		t.Fatalf("stats %+v", s)
	}
}

func TestRetryAfterIsHonoured(t *testing.T) {
	r := newReceiver(t, scripted{status: 429, retryAfter: 1}, scripted{status: 200})
	c := mustClient(t, testConfig(r))
	_ = c.Track(Track{UserID: "u", Event: "e"})
	if err := c.Flush(context.Background()); err != nil {
		t.Fatal(err)
	}
	reqs := r.requests()
	if len(reqs) != 2 {
		t.Fatalf("requests %d", len(reqs))
	}
	if gap := reqs[1].At.Sub(reqs[0].At); gap < 950*time.Millisecond {
		t.Fatalf("retried after %v, want >= 1s", gap)
	}
}

func TestPermanentFailureIsCounted(t *testing.T) {
	r := newReceiver(t, scripted{status: 400})
	c := mustClient(t, testConfig(r))
	_ = c.Track(Track{UserID: "u", Event: "e"})
	if err := c.Flush(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(r.requests()) != 1 {
		t.Fatalf("a 400 must not be retried: %d requests", len(r.requests()))
	}
	if s := c.Stats(); s.Failed != 1 || s.Sent != 0 {
		t.Fatalf("stats %+v", s)
	}
}

func TestInvalidInput(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, testConfig(r))
	cases := map[string]error{
		"track without ids":    c.Track(Track{Event: "e"}),
		"track without event":  c.Track(Track{UserID: "u"}),
		"page without ids":     c.Page(Page{Name: "Home"}),
		"identify without ids": c.Identify(Identify{}),
		"group without id":     c.Group(Group{UserID: "u"}),
		"group without user":   c.Group(Group{GroupID: "g"}),
		"alias without prev":   c.Alias(Alias{UserID: "u"}),
		"alias without user":   c.Alias(Alias{PreviousID: "p"}),
	}
	for name, err := range cases {
		if err == nil {
			t.Errorf("%s: expected an error", name)
		}
	}
	if err := c.Flush(context.Background()); err != nil {
		t.Fatal(err)
	}
	if n := len(r.messages()); n != 0 {
		t.Fatalf("invalid messages were sent: %d", n)
	}
}

func TestMessageIDAndTimestamp(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, testConfig(r))
	ts := time.Date(2026, 3, 4, 5, 6, 7, 89_000_000, time.UTC)
	_ = c.Track(Track{UserID: "u", Event: "a"})
	_ = c.Track(Track{UserID: "u", Event: "b", MessageID: "0194c0de-0000-7000-8000-000000000001", Timestamp: ts})
	_ = c.Flush(context.Background())
	msgs := r.messages()
	if len(msgs) != 2 {
		t.Fatalf("messages %d", len(msgs))
	}
	id := msgs[0]["messageId"].(string)
	if !isUUIDv7(id) {
		t.Fatalf("generated id %q is not a UUIDv7", id)
	}
	if _, err := time.Parse(time.RFC3339Nano, msgs[0]["timestamp"].(string)); err != nil {
		t.Fatalf("timestamp: %v", err)
	}
	if msgs[1]["messageId"] != "0194c0de-0000-7000-8000-000000000001" {
		t.Fatalf("explicit messageId lost: %v", msgs[1]["messageId"])
	}
	if msgs[1]["timestamp"] != "2026-03-04T05:06:07.089Z" {
		t.Fatalf("explicit timestamp: %v", msgs[1]["timestamp"])
	}
}

func TestUUIDv7(t *testing.T) {
	prev := ""
	for i := 0; i < 2000; i++ {
		id := newMessageID()
		if !isUUIDv7(id) {
			t.Fatalf("%q is not a UUIDv7", id)
		}
		if id <= prev {
			t.Fatalf("ids are not monotonic: %q after %q", id, prev)
		}
		prev = id
	}
}

func TestContextDefaultsAndLibrary(t *testing.T) {
	r := newReceiver(t)
	cfg := testConfig(r)
	cfg.Groups = map[string]string{"account": "acme-default"}
	c := mustClient(t, cfg)
	_ = c.Track(Track{UserID: "u", Event: "e"})
	_ = c.Flush(context.Background())
	ctx := r.messages()[0]["context"].(map[string]any)
	h := ctx["harness"].(map[string]any)
	if h["namespace"] != "shop" || h["release"] != "1.2.3" || h["environment"] != "test" || h["source"] != "server" {
		t.Fatalf("wrapt: %v", h)
	}
	lib := ctx["library"].(map[string]any)
	if lib["name"] != LibraryName || lib["version"] != Version {
		t.Fatalf("library: %v", lib)
	}
	if g := ctx["groups"].(map[string]any); g["account"] != "acme-default" {
		t.Fatalf("groups: %v", g)
	}
}

func TestCallContextOverridesAndConsent(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, testConfig(r))
	_ = c.Track(Track{
		UserID: "u", Event: "e",
		Context: map[string]any{"ip": "203.0.113.7", "harness": map[string]any{"release": "9.9.9"}},
		Consent: &Consent{Analytics: "granted", AdStorage: "denied", AdUserData: "denied", AdPersonalization: "unknown"},
	})
	_ = c.Flush(context.Background())
	ctx := r.messages()[0]["context"].(map[string]any)
	if ctx["ip"] != "203.0.113.7" {
		t.Fatalf("ip: %v", ctx["ip"])
	}
	h := ctx["harness"].(map[string]any)
	if h["release"] != "9.9.9" || h["environment"] != "test" || h["source"] != "server" {
		t.Fatalf("wrapt merge: %v", h)
	}
	cs := ctx["consent"].(map[string]any)
	if cs["analytics"] != "granted" || cs["ad_storage"] != "denied" || cs["ad_user_data"] != "denied" || cs["ad_personalization"] != "unknown" {
		t.Fatalf("consent: %v", cs)
	}
	if _, has := cs["basis"]; has {
		t.Fatalf("empty basis must be omitted: %v", cs)
	}
}

func TestAllMessageTypes(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, testConfig(r))
	_ = c.Track(Track{UserID: "u", Event: "e", Properties: map[string]any{"plan": "pro"}})
	_ = c.Page(Page{AnonymousID: "0194c0de-0000-7000-8000-0000000000aa", Name: "Pricing", Properties: map[string]any{"path": "/pricing"}})
	_ = c.Identify(Identify{UserID: "u", Traits: map[string]any{"email": "jane@acme.example"}})
	_ = c.Group(Group{UserID: "u", GroupID: "acme", Traits: map[string]any{"name": "Acme"}})
	_ = c.Alias(Alias{UserID: "u", PreviousID: "anon-1"})
	_ = c.Flush(context.Background())
	msgs := r.messages()
	types := []string{}
	for _, m := range msgs {
		types = append(types, m["type"].(string))
	}
	if strings.Join(types, ",") != "track,page,identify,group,alias" {
		t.Fatalf("types: %v", types)
	}
	if msgs[1]["name"] != "Pricing" || msgs[1]["anonymousId"] == nil {
		t.Fatalf("page: %v", msgs[1])
	}
	if msgs[2]["traits"].(map[string]any)["email"] != "jane@acme.example" {
		t.Fatalf("identify: %v", msgs[2])
	}
	if msgs[3]["groupId"] != "acme" {
		t.Fatalf("group: %v", msgs[3])
	}
	if msgs[4]["previousId"] != "anon-1" || msgs[4]["userId"] != "u" {
		t.Fatalf("alias: %v", msgs[4])
	}
}

func TestOversizedMessageIsDroppedAndCounted(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, testConfig(r))
	big := strings.Repeat("é", MaxMessageBytes) // two bytes per rune once serialised
	if err := c.Track(Track{UserID: "u", Event: "big", Properties: map[string]any{"blob": big}}); err != nil {
		t.Fatalf("oversize is not an input error: %v", err)
	}
	_ = c.Track(Track{UserID: "u", Event: "small"})
	_ = c.Flush(context.Background())
	msgs := r.messages()
	if len(msgs) != 1 || msgs[0]["event"] != "small" {
		t.Fatalf("messages: %v", msgs)
	}
	if s := c.Stats(); s.Dropped != 1 {
		t.Fatalf("stats %+v", s)
	}
}

func TestCloseDeliversEverythingAndRejectsLaterCalls(t *testing.T) {
	r := newReceiver(t)
	cfg := testConfig(r)
	cfg.Interval = time.Hour
	c, _ := New("k", cfg)
	for i := 0; i < 7; i++ {
		_ = c.Track(Track{UserID: "u", Event: "e"})
	}
	if err := c.Close(); err != nil {
		t.Fatal(err)
	}
	if n := len(r.messages()); n != 7 {
		t.Fatalf("delivered %d, want 7", n)
	}
	if err := c.Track(Track{UserID: "u", Event: "e"}); err == nil {
		t.Fatal("Track after Close must fail")
	}
	if err := c.Close(); err != nil {
		t.Fatalf("second Close must be a no-op: %v", err)
	}
}

func TestOnResultReportsEachMessage(t *testing.T) {
	r := newReceiver(t, scripted{status: 400})
	cfg := testConfig(r)
	results := make(chan string, 10)
	cfg.OnResult = func(id string, err error) {
		results <- fmt.Sprintf("%s:%v", id, err != nil)
	}
	c := mustClient(t, cfg)
	_ = c.Track(Track{UserID: "u", Event: "a", MessageID: "id-a"})
	_ = c.Flush(context.Background())
	_ = c.Track(Track{UserID: "u", Event: "b", MessageID: "id-b"})
	_ = c.Flush(context.Background())
	got := <-results + "," + <-results
	if got != "id-a:true,id-b:false" {
		t.Fatalf("results %q", got)
	}
}

func TestIsPermanentFailure(t *testing.T) {
	for err, want := range map[string]bool{
		"400 bad":              true,
		"401 ":                 true,
		"413 too large":        true,
		"429 slow down":        false,
		"408 timeout":          false,
		"503 unavailable":      false,
		"Post \"x\": dial tcp": false,
	} {
		if got := IsPermanentFailure(errors.New(err)); got != want {
			t.Errorf("%q: got %v want %v", err, got, want)
		}
	}
	if !IsPermanentFailure(segment.ErrMessageTooBig) || IsPermanentFailure(nil) {
		t.Error("ErrMessageTooBig is permanent, nil is not")
	}
}
