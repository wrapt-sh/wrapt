package analytics

import (
	"sync"
	"sync/atomic"

	segment "github.com/segmentio/analytics-go/v3"
)

// maxInFlight is how many messages the pump lets the base client hold at once;
// together with the ring (MaxQueue) it bounds memory when the endpoint is down.
const maxInFlight = 1000

// ring is the bounded queue of D9: a fixed-capacity ring buffer that drops the
// oldest message when full.
type ring struct {
	mu      sync.Mutex
	buf     []segment.Message
	head, n int
	dropped atomic.Int64
	wake    chan struct{} // capacity 1: "something changed, re-check"
}

func newRing(capacity int) *ring {
	return &ring{buf: make([]segment.Message, capacity), wake: make(chan struct{}, 1)}
}

func (r *ring) signal() {
	select {
	case r.wake <- struct{}{}:
	default:
	}
}

// push appends m and never blocks; when the ring is full the oldest message is
// dropped and counted.
func (r *ring) push(m segment.Message) {
	r.mu.Lock()
	if r.n == len(r.buf) {
		r.buf[r.head] = nil
		r.head = (r.head + 1) % len(r.buf)
		r.n--
		r.dropped.Add(1)
	}
	r.buf[(r.head+r.n)%len(r.buf)] = m
	r.n++
	r.mu.Unlock()
	r.signal()
}

// pop removes the oldest message and counts it in inflight before releasing
// the lock, so idle() never sees the message as neither queued nor in flight.
func (r *ring) pop(inflight *atomic.Int64) (segment.Message, bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.n == 0 {
		return nil, false
	}
	inflight.Add(1)
	m := r.buf[r.head]
	r.buf[r.head] = nil
	r.head = (r.head + 1) % len(r.buf)
	r.n--
	return m, true
}

func (r *ring) len() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.n
}

// clear drops everything left (counted) and returns how many.
func (r *ring) clear() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	n := r.n
	for i := range r.buf {
		r.buf[i] = nil
	}
	r.head, r.n = 0, 0
	r.dropped.Add(int64(n))
	return n
}

// pump hands messages from the ring to the base client while fewer than
// maxInFlight are in flight. It returns once stopped and the ring is empty.
func (c *Client) pump() {
	defer close(c.pumpDone)
	for {
		if c.inflight.Load() < maxInFlight {
			if m, ok := c.q.pop(&c.inflight); ok {
				c.handOff(m)
				continue
			}
		}
		if c.stopping.Load() && (c.q.len() == 0 || c.aborted.Load()) {
			return
		}
		select {
		case <-c.q.wake:
		case <-c.abort:
		}
	}
}

// handOff enqueues m on the current base client. The read lock is held across
// Enqueue so Flush's swap (write lock) waits for it: the old base is closed only
// after every hand-off to it has returned, because the base library's Enqueue
// sends on a channel that its Close closes. A base closed by Close is replaced
// only while the client is open, so the message is retried on the new one.
func (c *Client) handOff(m segment.Message) {
	for {
		c.baseMu.RLock()
		err := c.base.Enqueue(m)
		c.baseMu.RUnlock()
		if err == nil {
			return
		}
		if err == segment.ErrClosed && !c.closed.Load() {
			continue
		}
		c.inflight.Add(-1)
		c.failed.Add(1)
		c.report(m, err)
		c.q.signal()
		return
	}
}

// callbacks adapts the base client's per-message callbacks to the counters.
type callbacks struct{ c *Client }

func (cb callbacks) Success(m segment.Message) {
	cb.c.inflight.Add(-1)
	cb.c.sent.Add(1)
	cb.c.report(m, nil)
	cb.c.q.signal()
}

func (cb callbacks) Failure(m segment.Message, err error) {
	cb.c.inflight.Add(-1)
	cb.c.failed.Add(1)
	cb.c.report(m, err)
	cb.c.q.signal()
}

func (c *Client) report(m segment.Message, err error) {
	if c.cfg.OnResult != nil {
		c.cfg.OnResult(messageIDOf(m), err)
	}
}

func messageIDOf(m segment.Message) string {
	switch v := m.(type) {
	case segment.Track:
		return v.MessageId
	case segment.Page:
		return v.MessageId
	case segment.Identify:
		return v.MessageId
	case segment.Group:
		return v.MessageId
	case segment.Alias:
		return v.MessageId
	}
	return ""
}
