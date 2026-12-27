package cli

import (
	"errors"
	"os"
	"time"
)

// ErrLockTimeout is returned when the interprocess queue lock could not be
// taken within the bounded wait; the event is dropped and counted.
var ErrLockTimeout = errors.New("cli: telemetry queue lock timeout")

type lockFile struct{ f *os.File }

// acquire takes an exclusive advisory lock on path (created if missing),
// polling until timeout. The lock dies with the process, so a crashed holder
// never blocks others.
func acquire(path string, timeout time.Duration) (*lockFile, error) {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	deadline := time.Now().Add(timeout)
	for {
		ok, err := tryLock(f)
		if err != nil {
			f.Close()
			return nil, err
		}
		if ok {
			return &lockFile{f: f}, nil
		}
		if !time.Now().Before(deadline) {
			f.Close()
			return nil, ErrLockTimeout
		}
		time.Sleep(time.Millisecond)
	}
}

func (l *lockFile) release() {
	unlock(l.f)
	l.f.Close()
}
