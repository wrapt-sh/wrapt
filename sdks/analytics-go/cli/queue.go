package cli

import (
	"bytes"
	"os"
	"path/filepath"
	"sort"
)

const (
	queueFile  = "queue.jsonl"
	queueLock  = "queue.lock"
	senderLock = "sender.lock"
)

func (c *Client) path(name string) string { return filepath.Join(c.dir, name) }

// appendLines appends whole lines to queue.jsonl under the queue lock and
// enforces the size cap while still holding it. The file is opened inside the
// lock, so no append can land in a file that was rotated away.
func (c *Client) appendLines(lines [][]byte, sender bool) error {
	l, err := acquire(c.path(queueLock), c.waitFor(sender))
	if err != nil {
		return err
	}
	defer l.release()
	f, err := os.OpenFile(c.path(queueFile), os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600)
	if err != nil {
		return err
	}
	var buf bytes.Buffer
	for _, ln := range lines {
		buf.Write(ln)
		buf.WriteByte('\n')
	}
	_, werr := f.Write(buf.Bytes()) // one write: O_APPEND keeps it whole
	st, serr := f.Stat()
	cerr := f.Close()
	if werr != nil {
		return werr
	}
	if cerr != nil {
		return cerr
	}
	if serr == nil && st.Size() > int64(c.cfg.MaxQueueBytes) {
		return c.capQueue()
	}
	return nil
}

// capQueue rewrites queue.jsonl without its oldest lines until it fits the
// cap (temp file + rename). The caller holds the queue lock.
func (c *Client) capQueue() error {
	raw, err := os.ReadFile(c.path(queueFile))
	if err != nil {
		return err
	}
	for len(raw) > c.cfg.MaxQueueBytes {
		i := bytes.IndexByte(raw, '\n')
		if i < 0 {
			raw = nil
			break
		}
		raw = raw[i+1:]
	}
	tmp, err := os.CreateTemp(c.dir, "queue-*.tmp")
	if err != nil {
		return err
	}
	if _, err := tmp.Write(raw); err != nil {
		tmp.Close()
		os.Remove(tmp.Name())
		return err
	}
	if err := tmp.Close(); err != nil {
		os.Remove(tmp.Name())
		return err
	}
	return os.Rename(tmp.Name(), c.path(queueFile))
}

// rotate moves queue.jsonl to sending-<pid>-<n>.jsonl under the queue lock
// and returns every sending file to process, stale ones first. The caller
// holds the sender lock, so any sending file it did not create belongs to a
// crashed sender.
func (c *Client) rotate() ([]string, error) {
	l, err := acquire(c.path(queueLock), c.waitFor(true))
	if err != nil {
		return nil, err
	}
	defer l.release()
	files, _ := filepath.Glob(c.path("sending-*.jsonl"))
	sort.Strings(files)
	if st, err := os.Stat(c.path(queueFile)); err == nil && st.Size() > 0 {
		dst := c.path(sendingName(os.Getpid(), c.seq.Add(1)))
		if err := os.Rename(c.path(queueFile), dst); err != nil {
			return files, err
		}
		files = append(files, dst)
	}
	return files, nil
}
