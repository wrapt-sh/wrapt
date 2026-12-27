package cli

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

// ---- helper processes (GO_WANT_HELPER_PROCESS pattern) ----

func TestMain(m *testing.M) {
	switch os.Getenv("GO_WANT_HELPER_PROCESS") {
	case "append":
		helperAppend()
		os.Exit(0)
	case "spawn":
		helperSpawn()
		os.Exit(0)
	case "marker":
		time.Sleep(400 * time.Millisecond)
		_ = os.WriteFile(os.Getenv("HX_MARKER"), []byte("alive"), 0o600)
		os.Exit(0)
	}
	os.Exit(m.Run())
}

// helperAppend appends HX_N events (property seq) to the queue in HX_DIR and
// records every seq whose Track returned nil in HX_OUT.
func helperAppend() {
	n, _ := strconv.Atoi(os.Getenv("HX_N"))
	c, err := New(Config{Dir: os.Getenv("HX_DIR"), WriteKey: "k", Host: "http://127.0.0.1:1", Getenv: func(string) string { return "" }})
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(2)
	}
	out, _ := os.OpenFile(os.Getenv("HX_OUT"), os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600)
	defer out.Close()
	for i := 0; i < n; i++ {
		if err := c.Track("cmd_run", map[string]any{"seq": i}); err == nil {
			fmt.Fprintln(out, i)
		}
		if i%2 == 0 {
			time.Sleep(time.Millisecond)
		}
	}
}

// helperSpawn starts the marker helper detached and exits at once.
func helperSpawn() {
	_ = os.Setenv("GO_WANT_HELPER_PROCESS", "marker")
	if err := StartDetachedSender(os.Args[0], nil); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(2)
	}
}

// ---- receiver ----

type receiver struct {
	srv  *httptest.Server
	mu   sync.Mutex
	reqs []request
	fail bool
}

type request struct {
	User  string
	Batch []map[string]any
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
		user, _, _ := req.BasicAuth()
		r.mu.Lock()
		fail := r.fail
		if !fail {
			r.reqs = append(r.reqs, request{User: user, Batch: body.Batch})
		}
		r.mu.Unlock()
		if fail {
			w.WriteHeader(503)
			return
		}
		w.WriteHeader(200)
	}))
	t.Cleanup(r.srv.Close)
	return r
}

func (r *receiver) messages() []map[string]any {
	r.mu.Lock()
	defer r.mu.Unlock()
	var out []map[string]any
	for _, q := range r.reqs {
		out = append(out, q.Batch...)
	}
	return out
}

func (r *receiver) setFail(v bool) { r.mu.Lock(); r.fail = v; r.mu.Unlock() }

func env(kv ...string) func(string) string {
	m := map[string]string{}
	for i := 0; i+1 < len(kv); i += 2 {
		m[kv[i]] = kv[i+1]
	}
	return func(k string) string { return m[k] }
}

func newClient(t *testing.T, dir, host string, mod func(*Config)) *Client {
	t.Helper()
	cfg := Config{Dir: dir, WriteKey: "wk_cli", Host: host, Release: "0.9.0", Environment: "prod", Namespace: "acme-cli", Getenv: env()}
	if mod != nil {
		mod(&cfg)
	}
	c, err := New(cfg)
	if err != nil {
		t.Fatal(err)
	}
	return c
}

func queueLines(t *testing.T, dir string) []map[string]any {
	t.Helper()
	raw, err := os.ReadFile(filepath.Join(dir, "queue.jsonl"))
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		t.Fatal(err)
	}
	var out []map[string]any
	for _, l := range bytes.Split(raw, []byte("\n")) {
		if len(l) == 0 {
			continue
		}
		var m map[string]any
		if err := json.Unmarshal(l, &m); err != nil {
			t.Fatalf("queue line is not whole JSON: %q: %v", l, err)
		}
		out = append(out, m)
	}
	return out
}

func sendingFiles(dir string) []string {
	f, _ := filepath.Glob(filepath.Join(dir, "sending-*.jsonl"))
	return f
}

func ctx5(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	t.Cleanup(cancel)
	return ctx
}

// ---- tests ----

func TestOptOutWritesAndSendsNothing(t *testing.T) {
	for _, optOut := range [][]string{{"WRAPT_TELEMETRY", "0"}, {"DO_NOT_TRACK", "1"}} {
		t.Run(optOut[0], func(t *testing.T) {
			r := newReceiver(t)
			dir := filepath.Join(t.TempDir(), "telemetry")
			c := newClient(t, dir, r.srv.URL, func(cfg *Config) { cfg.Getenv = env(optOut...) })
			if c.Enabled() {
				t.Fatal("must be disabled")
			}
			if c.FirstRun() {
				t.Fatal("no first-run notice when disabled")
			}
			_ = c.Identify("u-1", map[string]any{"email": "jane@acme.example"})
			_ = c.Track("cmd_run", nil)
			_ = c.MarkNoticeShown()
			if _, err := c.SendQueued(ctx5(t)); err != nil {
				t.Fatal(err)
			}
			if _, err := os.Stat(dir); !os.IsNotExist(err) {
				t.Fatalf("nothing may be written when disabled: %v", err)
			}
			if len(r.messages()) != 0 {
				t.Fatal("nothing may be sent when disabled")
			}
		})
	}
	// An existing queue is not sent either.
	r := newReceiver(t)
	dir := t.TempDir()
	_ = os.WriteFile(filepath.Join(dir, "queue.jsonl"), []byte(`{"type":"track","messageId":"m1","anonymousId":"a","event":"x","timestamp":"2026-01-01T00:00:00Z"}`+"\n"), 0o600)
	c := newClient(t, dir, r.srv.URL, func(cfg *Config) { cfg.Getenv = env("DO_NOT_TRACK", "1") })
	_, _ = c.SendQueued(ctx5(t))
	if len(r.messages()) != 0 {
		t.Fatal("a disabled client must not send an existing queue")
	}
}

func TestInstallIDPersistsAndIsAnonymousID(t *testing.T) {
	r := newReceiver(t)
	dir := t.TempDir()
	c1 := newClient(t, dir, r.srv.URL, nil)
	id1 := c1.InstallID()
	if len(id1) != 36 || id1[14] != '7' {
		t.Fatalf("install id %q is not a UUIDv7", id1)
	}
	c2 := newClient(t, dir, r.srv.URL, nil)
	if c2.InstallID() != id1 {
		t.Fatal("install id must persist")
	}
	_ = c2.Track("cmd_run", map[string]any{"command": "login"})
	if _, err := c2.SendQueued(ctx5(t)); err != nil {
		t.Fatal(err)
	}
	m := r.messages()
	if len(m) != 1 || m[0]["anonymousId"] != id1 || m[0]["event"] != "cmd_run" {
		t.Fatalf("messages: %v", m)
	}
	if _, has := m[0]["userId"]; has {
		t.Fatalf("no user before identify: %v", m[0])
	}
}

func TestIdentifyPersistsUserID(t *testing.T) {
	r := newReceiver(t)
	dir := t.TempDir()
	c := newClient(t, dir, r.srv.URL, nil)
	if err := c.Identify("user-42", map[string]any{"plan": "team"}); err != nil {
		t.Fatal(err)
	}
	c2 := newClient(t, dir, r.srv.URL, nil) // a later process
	_ = c2.Track("cmd_run", nil)
	if _, err := c2.SendQueued(ctx5(t)); err != nil {
		t.Fatal(err)
	}
	var identify, track map[string]any
	for _, m := range r.messages() {
		switch m["type"] {
		case "identify":
			identify = m
		case "track":
			track = m
		}
	}
	if identify == nil || identify["userId"] != "user-42" || identify["traits"].(map[string]any)["plan"] != "team" {
		t.Fatalf("identify: %v", identify)
	}
	if track == nil || track["userId"] != "user-42" || track["anonymousId"] != c.InstallID() {
		t.Fatalf("track: %v", track)
	}
}

func TestFirstRunNotice(t *testing.T) {
	dir := t.TempDir()
	c := newClient(t, dir, "http://127.0.0.1:1", nil)
	if !c.FirstRun() {
		t.Fatal("first run expected")
	}
	if err := c.MarkNoticeShown(); err != nil {
		t.Fatal(err)
	}
	if c.FirstRun() || newClient(t, dir, "http://127.0.0.1:1", nil).FirstRun() {
		t.Fatal("the notice must be shown once")
	}
}

func TestSendQueuedDeliversOnceWithWraptContext(t *testing.T) {
	r := newReceiver(t)
	dir := t.TempDir()
	c := newClient(t, dir, r.srv.URL, nil)
	for i := 0; i < 25; i++ {
		_ = c.Track("cmd_run", map[string]any{"seq": i})
	}
	res, err := c.SendQueued(ctx5(t))
	if err != nil || res.Sent != 25 {
		t.Fatalf("res %+v err %v", res, err)
	}
	msgs := r.messages()
	if len(msgs) != 25 {
		t.Fatalf("received %d", len(msgs))
	}
	seen := map[string]bool{}
	for _, m := range msgs {
		id := m["messageId"].(string)
		if seen[id] {
			t.Fatalf("duplicate %s", id)
		}
		seen[id] = true
	}
	h := msgs[0]["context"].(map[string]any)["harness"].(map[string]any)
	if h["source"] != "cli" || h["release"] != "0.9.0" || h["environment"] != "prod" || h["namespace"] != "acme-cli" {
		t.Fatalf("wrapt: %v", h)
	}
	if r.reqs[0].User != "wk_cli" {
		t.Fatalf("auth user %q", r.reqs[0].User)
	}
	if len(queueLines(t, dir)) != 0 || len(sendingFiles(dir)) != 0 {
		t.Fatal("queue must be empty after a successful send")
	}
	// A second run has nothing left to send.
	res, _ = c.SendQueued(ctx5(t))
	if res.Sent != 0 || len(r.messages()) != 25 {
		t.Fatalf("resent: %+v", res)
	}
}

func TestSendQueuedKeepsLinesWhenReceiverIsDown(t *testing.T) {
	r := newReceiver(t)
	r.setFail(true)
	dir := t.TempDir()
	c := newClient(t, dir, r.srv.URL, nil)
	for i := 0; i < 5; i++ {
		_ = c.Track("cmd_run", map[string]any{"seq": i})
	}
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	res, _ := c.SendQueued(ctx)
	if res.Sent != 0 || res.Requeued != 5 {
		t.Fatalf("res %+v", res)
	}
	if got := len(queueLines(t, dir)); got != 5 {
		t.Fatalf("queue has %d lines, want 5", got)
	}
	if len(sendingFiles(dir)) != 0 {
		t.Fatal("sending files must be removed after requeue")
	}
	r.setFail(false)
	res, err := c.SendQueued(ctx5(t))
	if err != nil || res.Sent != 5 {
		t.Fatalf("res %+v err %v", res, err)
	}
	if len(r.messages()) != 5 || len(queueLines(t, dir)) != 0 {
		t.Fatalf("delivered %d, queue %d", len(r.messages()), len(queueLines(t, dir)))
	}
}

func TestQueueCapDropsOldestLines(t *testing.T) {
	dir := t.TempDir()
	c := newClient(t, dir, "http://127.0.0.1:1", func(cfg *Config) { cfg.MaxQueueBytes = 4096 })
	for i := 0; i < 100; i++ {
		if err := c.Track("cmd_run", map[string]any{"seq": i}); err != nil {
			t.Fatal(err)
		}
	}
	st, _ := os.Stat(filepath.Join(dir, "queue.jsonl"))
	if st.Size() > 4096 {
		t.Fatalf("queue is %d bytes, cap 4096", st.Size())
	}
	lines := queueLines(t, dir)
	if len(lines) == 0 || len(lines) >= 100 {
		t.Fatalf("%d lines kept", len(lines))
	}
	last := lines[len(lines)-1]["properties"].(map[string]any)["seq"].(float64)
	first := lines[0]["properties"].(map[string]any)["seq"].(float64)
	if last != 99 || int(last-first)+1 != len(lines) {
		t.Fatalf("kept lines are not the newest contiguous tail: first %v last %v n %d", first, last, len(lines))
	}
}

func TestDefaultCapIsOneMegabyte(t *testing.T) {
	c := newClient(t, t.TempDir(), "http://127.0.0.1:1", nil)
	if c.cfg.MaxQueueBytes != 1<<20 || c.cfg.LockTimeout != 100*time.Millisecond {
		t.Fatalf("defaults %+v", c.cfg)
	}
}

func TestConcurrentAppendsProduceWholeLines(t *testing.T) {
	dir := t.TempDir()
	c := newClient(t, dir, "http://127.0.0.1:1", func(cfg *Config) { cfg.LockTimeout = 10 * time.Second })
	var wg sync.WaitGroup
	for g := 0; g < 8; g++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := 0; i < 150; i++ {
				if err := c.Track("cmd_run", map[string]any{"g": g, "i": i, "pad": strings.Repeat("x", 200)}); err != nil {
					t.Error(err)
				}
			}
		}()
	}
	wg.Wait()
	if got := len(queueLines(t, dir)); got != 1200 {
		t.Fatalf("%d lines, want 1200", got)
	}
}

func TestLockTimeoutDropsAndCounts(t *testing.T) {
	dir := t.TempDir()
	c := newClient(t, dir, "http://127.0.0.1:1", func(cfg *Config) { cfg.LockTimeout = 30 * time.Millisecond })
	_ = c.Track("first", nil)
	held, err := acquire(filepath.Join(dir, "queue.lock"), time.Second)
	if err != nil {
		t.Fatal(err)
	}
	start := time.Now()
	err = c.Track("blocked", nil)
	elapsed := time.Since(start)
	if err != ErrLockTimeout {
		t.Fatalf("err %v, want ErrLockTimeout", err)
	}
	if elapsed > 3*time.Second {
		t.Fatalf("Track waited %v: it must not block beyond the bounded wait", elapsed)
	}
	held.release()
	if c.Dropped() != 1 {
		t.Fatalf("dropped %d", c.Dropped())
	}
	if lines := queueLines(t, dir); len(lines) != 1 || lines[0]["event"] != "first" {
		t.Fatalf("queue: %v", lines)
	}
	if err := c.Track("after", nil); err != nil {
		t.Fatal(err)
	}
}

func TestStaleSendingFileIsResent(t *testing.T) {
	r := newReceiver(t)
	dir := t.TempDir()
	stale := `{"type":"track","messageId":"0194c0de-0000-7000-8000-000000000001","timestamp":"2026-01-01T00:00:00Z","anonymousId":"0194c0de-0000-7000-8000-0000000000aa","event":"from_crashed_sender"}` + "\n" +
		"not json at all\n"
	if err := os.WriteFile(filepath.Join(dir, "sending-99999-1.jsonl"), []byte(stale), 0o600); err != nil {
		t.Fatal(err)
	}
	c := newClient(t, dir, r.srv.URL, nil)
	_ = c.Track("fresh", nil)
	res, err := c.SendQueued(ctx5(t))
	if err != nil || res.Sent != 2 || res.Discarded != 1 {
		t.Fatalf("res %+v err %v", res, err)
	}
	events := map[string]bool{}
	for _, m := range r.messages() {
		events[m["event"].(string)] = true
	}
	if !events["from_crashed_sender"] || !events["fresh"] || len(events) != 2 {
		t.Fatalf("events %v", events)
	}
	if len(sendingFiles(dir)) != 0 {
		t.Fatal("stale file must be removed")
	}
}

func TestSecondSenderBacksOff(t *testing.T) {
	r := newReceiver(t)
	dir := t.TempDir()
	c := newClient(t, dir, r.srv.URL, nil)
	_ = c.Track("cmd_run", nil)
	held, err := acquire(filepath.Join(dir, "sender.lock"), time.Second)
	if err != nil {
		t.Fatal(err)
	}
	res, err := c.SendQueued(ctx5(t))
	held.release()
	if err != nil || !res.Busy || res.Sent != 0 {
		t.Fatalf("res %+v err %v", res, err)
	}
	if len(r.messages()) != 0 || len(queueLines(t, dir)) != 1 {
		t.Fatal("a busy sender must leave the queue alone")
	}
}

func TestCrossProcessAppendVersusRotate(t *testing.T) {
	r := newReceiver(t)
	dir := t.TempDir()
	out := filepath.Join(t.TempDir(), "appended.txt")
	const n = 800

	cmd := exec.Command(os.Args[0])
	cmd.Env = append(os.Environ(), "GO_WANT_HELPER_PROCESS=append", "HX_DIR="+dir, "HX_N="+strconv.Itoa(n), "HX_OUT="+out)
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	exited := make(chan error, 1)
	go func() { exited <- cmd.Wait() }()

	sender := newClient(t, dir, r.srv.URL, func(cfg *Config) { cfg.Interval = 10 * time.Millisecond })
	rounds, dataRounds := 0, 0
	running := true
	for running {
		select {
		case err := <-exited:
			if err != nil {
				t.Fatalf("helper: %v", err)
			}
			running = false
		default:
		}
		res, err := sender.SendQueued(ctx5(t))
		if err != nil {
			t.Fatal(err)
		}
		rounds++
		if res.Sent > 0 {
			dataRounds++
		}
	}
	// Drain what the helper left behind.
	if _, err := sender.SendQueued(ctx5(t)); err != nil {
		t.Fatal(err)
	}
	if left := queueLines(t, dir); len(left) != 0 || len(sendingFiles(dir)) != 0 {
		t.Fatalf("queue not drained: %d lines, %v", len(left), sendingFiles(dir))
	}

	appended := map[int]bool{}
	f, _ := os.Open(out)
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		i, _ := strconv.Atoi(sc.Text())
		appended[i] = true
	}
	f.Close()
	received := map[int]int{}
	for _, m := range r.messages() {
		received[int(m["properties"].(map[string]any)["seq"].(float64))]++
	}
	for i := range appended {
		if received[i] != 1 {
			t.Fatalf("event %d appended but received %d times", i, received[i])
		}
	}
	for i, c := range received {
		if !appended[i] {
			t.Fatalf("event %d received (%d) but never reported appended", i, c)
		}
	}
	t.Logf("%d appended, %d dropped by lock timeout, %d send rounds, %d with events", len(appended), n-len(appended), rounds, dataRounds)
	if dataRounds < 2 {
		t.Fatalf("only %d send rounds carried events while the appender ran", dataRounds)
	}
}

func TestStartDetachedSenderOutlivesParent(t *testing.T) {
	marker := filepath.Join(t.TempDir(), "marker")
	cmd := exec.Command(os.Args[0])
	cmd.Env = append(os.Environ(), "GO_WANT_HELPER_PROCESS=spawn", "HX_MARKER="+marker)
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("spawner: %v: %s", err, out)
	}
	// The spawner has exited (and its pipes closed, so the child did not inherit
	// them); the detached child keeps running and writes the marker later.
	deadline := time.Now().Add(15 * time.Second)
	for time.Now().Before(deadline) {
		if b, err := os.ReadFile(marker); err == nil && string(b) == "alive" {
			return
		}
		time.Sleep(20 * time.Millisecond)
	}
	t.Fatal("the detached sender did not outlive its parent")
}

func TestSendQueuedKeepsLinesWhenSenderInitFails(t *testing.T) {
	r := newReceiver(t)
	dir := t.TempDir()
	c := newClient(t, dir, r.srv.URL, nil)
	for i := 0; i < 3; i++ {
		_ = c.Track("cmd_run", map[string]any{"seq": i})
	}
	// A sender without a host cannot create the root SDK client.
	bad := newClient(t, dir, "", nil)
	res, err := bad.SendQueued(ctx5(t))
	if err == nil {
		t.Fatal("want the initialisation error")
	}
	if res.Sent != 0 || res.Discarded != 0 || res.Requeued != 3 {
		t.Fatalf("res %+v", res)
	}
	if got := len(queueLines(t, dir)); got != 3 {
		t.Fatalf("queue has %d lines, want 3 (nothing may be lost)", got)
	}
	if len(sendingFiles(dir)) != 0 {
		t.Fatal("sending files must be removed after requeue")
	}
	res, err = c.SendQueued(ctx5(t))
	if err != nil || res.Sent != 3 {
		t.Fatalf("res %+v err %v", res, err)
	}
	if len(r.messages()) != 3 || len(queueLines(t, dir)) != 0 {
		t.Fatalf("delivered %d, queue %d", len(r.messages()), len(queueLines(t, dir)))
	}
}
