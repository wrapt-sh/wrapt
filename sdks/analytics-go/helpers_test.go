package analytics

import segment "github.com/segmentio/analytics-go/v3"

// snapshotEvents returns the event names of the oldest and newest tracks in the ring.
func (r *ring) snapshotEvents() (first, last string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	for i := 0; i < r.n; i++ {
		ev := r.buf[(r.head+i)%len(r.buf)].(segment.Track).Event
		if i == 0 {
			first = ev
		}
		last = ev
	}
	return
}
