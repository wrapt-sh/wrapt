package flags

import (
	"container/list"
	"sync"
	"time"
)

// dedupe is a bounded LRU set with a TTL (plan D7): the key of an exposure is
// remembered for 24 hours or until 100,000 newer keys push it out.
type dedupe struct {
	mu    sync.Mutex
	max   int
	ttl   time.Duration
	now   func() time.Time
	ll    *list.List // front = most recently seen
	items map[string]*list.Element
}

type dedupeEntry struct {
	key     string
	expires time.Time
}

func newDedupe(max int, ttl time.Duration, now func() time.Time) *dedupe {
	return &dedupe{max: max, ttl: ttl, now: now, ll: list.New(), items: make(map[string]*list.Element)}
}

// seen reports whether key was seen and is not expired; otherwise it
// remembers key. A repeat refreshes the recency but keeps the expiry.
func (d *dedupe) seen(key string) bool {
	d.mu.Lock()
	defer d.mu.Unlock()
	t := d.now()
	if el, ok := d.items[key]; ok {
		e := el.Value.(*dedupeEntry)
		if e.expires.After(t) {
			d.ll.MoveToFront(el)
			return true
		}
		e.expires = t.Add(d.ttl)
		d.ll.MoveToFront(el)
		return false
	}
	d.items[key] = d.ll.PushFront(&dedupeEntry{key: key, expires: t.Add(d.ttl)})
	for d.ll.Len() > d.max {
		last := d.ll.Back()
		d.ll.Remove(last)
		delete(d.items, last.Value.(*dedupeEntry).key)
	}
	return false
}

func (d *dedupe) size() int {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.ll.Len()
}
