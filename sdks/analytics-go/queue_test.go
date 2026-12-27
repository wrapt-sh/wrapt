package analytics

import (
	"context"
	"fmt"
	"sync/atomic"
	"testing"
	"time"

	segment "github.com/segmentio/analytics-go/v3"
)

func TestRingDropsOldestAndCounts(t *testing.T) {
	r := newReceiver(t)
	cfg := testConfig(r)
	cfg.MaxQueue = 10000
	cfg.pausePump = true // keep every message in the ring so the arithmetic is exact
	c := mustClient(t, cfg)
	const n = 25000
	for i := 0; i < n; i++ {
		if err := c.Track(Track{UserID: "u", Event: fmt.Sprintf("e%d", i)}); err != nil {
			t.Fatal(err)
		}
	}
	s := c.Stats()
	if s.Queued != 10000 || s.Dropped != n-10000 {
		t.Fatalf("stats %+v", s)
	}
	// The survivors are the newest messages, in order.
	first, last := c.q.snapshotEvents()
	if first != fmt.Sprintf("e%d", n-10000) || last != fmt.Sprintf("e%d", n-1) {
		t.Fatalf("survivors %s..%s", first, last)
	}
}

func TestTrackNeverBlocksWithEndpointBlocked(t *testing.T) {
	r := newReceiver(t)
	gate := make(chan struct{})
	r.gate = gate
	cfg := testConfig(r)
	cfg.Interval = 5 * time.Millisecond
	c, err := New("k", cfg)
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan struct{})
	const n = 25000
	go func() {
		defer close(done)
		for i := 0; i < n; i++ {
			_ = c.Track(Track{UserID: "u", Event: "e"})
		}
	}()
	select {
	case <-done:
	case <-time.After(30 * time.Second):
		t.Fatal("Track blocked while the receiver was blocked")
	}
	s := c.Stats()
	if s.Queued > 10000 || s.InFlight > 1000 {
		t.Fatalf("bounds exceeded: %+v", s)
	}
	if s.Queued+s.InFlight+s.Dropped+s.Sent+s.Failed != n {
		t.Fatalf("messages unaccounted for: %+v", s)
	}
	if s.Dropped < n-10000-1000 {
		t.Fatalf("too few dropped: %+v", s)
	}
	close(gate)
	if err := c.Close(); err != nil {
		t.Fatal(err)
	}
	s = c.Stats()
	if s.Queued != 0 || s.InFlight != 0 || s.Sent+s.Failed+s.Dropped != n {
		t.Fatalf("after close %+v", s)
	}
}

func TestEndpointDownKeepsMemoryBounded(t *testing.T) {
	r := newReceiver(t)
	url := r.url()
	r.srv.Close() // connection refused from now on
	cfg := testConfig(r)
	cfg.Host = url
	cfg.Interval = 5 * time.Millisecond
	cfg.ShutdownTimeout = 200 * time.Millisecond
	c, err := New("k", cfg)
	if err != nil {
		t.Fatal(err)
	}
	const n = 12000
	for i := 0; i < n; i++ {
		_ = c.Track(Track{UserID: "u", Event: "e"})
	}
	s := c.Stats()
	if s.Queued > 10000 || s.InFlight > 1000 {
		t.Fatalf("bounds exceeded: %+v", s)
	}
	_ = c.Close()
}

func TestFlushHonoursContext(t *testing.T) {
	r := newReceiver(t)
	gate := make(chan struct{})
	r.gate = gate
	c := mustClient(t, testConfig(r))
	_ = c.Track(Track{UserID: "u", Event: "e"})
	ctx, cancel := context.WithTimeout(context.Background(), 150*time.Millisecond)
	defer cancel()
	if err := c.Flush(ctx); err == nil {
		t.Fatal("Flush must return the context error while delivery is blocked")
	}
	close(gate)
}

// Flush swaps the base client and closes the old one while the pump may be
// handing a message to it; that hand-off must never overlap the old base's
// Close (a send racing a channel close, which -race reports).
func TestFlushWhileTrackingIsRaceFree(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, testConfig(r))
	// Each round tracks a bounded batch while a Flush swaps the base, so the
	// work (and the receiver's memory) does not grow with a slow machine.
	const rounds, perRound = 100, 100
	for i := 0; i < rounds; i++ {
		done := make(chan struct{})
		go func() {
			defer close(done)
			for j := 0; j < perRound; j++ {
				_ = c.Track(Track{UserID: "u", Event: "e"})
			}
		}()
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		_ = c.Flush(ctx)
		cancel()
		<-done
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := c.Flush(ctx); err != nil {
		t.Fatalf("final Flush: %v", err)
	}
	if s := c.Stats(); s.Failed != 0 {
		t.Fatalf("messages failed during concurrent flushes: %+v", s)
	}
}

// A message leaves the ring and is counted in flight in one step, so a Flush
// checking idle() never sees it as neither queued nor in flight.
func TestPopCountsInFlightBeforeReleasingTheRing(t *testing.T) {
	r := newRing(4)
	r.push(segment.Track{Event: "e"})
	var inflight atomic.Int64
	if _, ok := r.pop(&inflight); !ok {
		t.Fatal("pop returned nothing")
	}
	if r.len() != 0 || inflight.Load() != 1 {
		t.Fatalf("queued=%d inflight=%d, want 0 and 1", r.len(), inflight.Load())
	}
}

// Concurrent Flush and Close must leave no transport running: after Close
// returns, a further Flush is a no-op and no goroutines are leaked.
func TestFlushRacingCloseLeaksNoTransport(t *testing.T) {
	r := newReceiver(t)
	for i := 0; i < 20; i++ {
		c := mustClient(t, testConfig(r))
		_ = c.Track(Track{UserID: "u", Event: "e"})
		done := make(chan struct{})
		go func() {
			defer close(done)
			ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
			defer cancel()
			_ = c.Flush(ctx)
		}()
		_ = c.Close()
		<-done
		c.baseMu.RLock()
		b := c.base
		c.baseMu.RUnlock()
		// The current base must already be closed.
		if err := b.Enqueue(segment.Track{UserId: "u", Event: "x"}); err != segment.ErrClosed {
			t.Fatalf("round %d: current base still open after Close (Enqueue: %v)", i, err)
		}
	}
}
