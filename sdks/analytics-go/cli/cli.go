// Package cli is the telemetry mode of the Go SDK for command-line tools
// (PRD-07 PA-FR-03, ADR-0063): events are appended to a small on-disk queue
// and sent later, by a detached process, so a command never waits on the
// network. Every queue mutation runs under an interprocess lock.
package cli

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	analytics "github.com/wrapt-sh/analytics-go"
)

const (
	defaultLockTimeout = 100 * time.Millisecond
	defaultMaxQueue    = 1 << 20 // 1 MB (PA-FR-03)
)

// Config configures the CLI telemetry client.
type Config struct {
	// Dir is the state directory (default ~/.config/wrapt/telemetry).
	Dir string

	WriteKey    string
	Host        string
	Release     string
	Environment string
	Namespace   string

	// Getenv reads environment variables (default os.Getenv).
	Getenv func(string) string

	// LockTimeout bounds the wait for the queue lock when appending (default
	// 100 ms); on timeout the event is dropped and counted.
	LockTimeout time.Duration
	// MaxQueueBytes is the queue size cap (default 1 MB).
	MaxQueueBytes int
	// Interval is the batch interval of the sending client (default 50 ms).
	Interval time.Duration
}

// SendResult describes one SendQueued run.
type SendResult struct {
	Sent      int  // accepted by the endpoint
	Requeued  int  // put back into the queue for the next run
	Discarded int  // unparseable lines, oversized or permanently rejected events
	Busy      bool // another process is sending; nothing was done
}

// Client is the CLI telemetry client. It is safe for concurrent use.
type Client struct {
	cfg     Config
	dir     string
	enabled bool

	mu        sync.Mutex
	installID string

	dropped atomic.Int64
	seq     atomic.Int64
}

// New creates a client. It does no I/O; when telemetry is disabled by
// WRAPT_TELEMETRY=0 or DO_NOT_TRACK=1 it never will.
func New(cfg Config) (*Client, error) {
	if cfg.Getenv == nil {
		cfg.Getenv = os.Getenv
	}
	if cfg.LockTimeout == 0 {
		cfg.LockTimeout = defaultLockTimeout
	}
	if cfg.MaxQueueBytes == 0 {
		cfg.MaxQueueBytes = defaultMaxQueue
	}
	if cfg.Interval == 0 {
		cfg.Interval = 50 * time.Millisecond
	}
	c := &Client{cfg: cfg}
	c.enabled = cfg.Getenv("WRAPT_TELEMETRY") != "0" && cfg.Getenv("DO_NOT_TRACK") != "1"
	if !c.enabled {
		return c, nil
	}
	c.dir = cfg.Dir
	if c.dir == "" {
		home, err := os.UserHomeDir()
		if err != nil {
			return nil, err
		}
		c.dir = filepath.Join(home, ".config", "wrapt", "telemetry")
	}
	return c, nil
}

// Enabled reports whether telemetry is on.
func (c *Client) Enabled() bool { return c.enabled }

// Dropped is the number of events lost in this process to lock timeouts or
// I/O errors.
func (c *Client) Dropped() int64 { return c.dropped.Load() }

func (c *Client) waitFor(sender bool) time.Duration {
	if sender {
		if c.cfg.LockTimeout > time.Second {
			return c.cfg.LockTimeout
		}
		return time.Second
	}
	return c.cfg.LockTimeout
}

func (c *Client) ensureDir() error { return os.MkdirAll(c.dir, 0o700) }

// writeOnce creates path with content unless it exists (atomically, so two
// processes agree on the first writer's value) and returns the stored content.
func (c *Client) writeOnce(path, content string) (string, error) {
	if b, err := os.ReadFile(path); err == nil && len(b) > 0 {
		return strings.TrimSpace(string(b)), nil
	}
	if err := c.ensureDir(); err != nil {
		return "", err
	}
	tmp, err := os.CreateTemp(c.dir, "once-*.tmp")
	if err != nil {
		return "", err
	}
	defer os.Remove(tmp.Name())
	if _, err := tmp.WriteString(content); err != nil {
		tmp.Close()
		return "", err
	}
	if err := tmp.Close(); err != nil {
		return "", err
	}
	if err := os.Link(tmp.Name(), path); err != nil && !os.IsExist(err) {
		return "", err
	}
	b, err := os.ReadFile(path)
	return strings.TrimSpace(string(b)), err
}

// InstallID returns the persistent install id (a UUIDv7), creating it on
// first use. It is empty when telemetry is disabled.
func (c *Client) InstallID() string {
	if !c.enabled {
		return ""
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.installID == "" {
		id, err := c.writeOnce(c.path("install_id"), analytics.NewMessageID()+"\n")
		if err != nil {
			return ""
		}
		c.installID = id
	}
	return c.installID
}

func (c *Client) userID() string {
	b, err := os.ReadFile(c.path("user_id"))
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(b))
}

// FirstRun reports whether the first-run notice has not been shown yet.
func (c *Client) FirstRun() bool {
	if !c.enabled {
		return false
	}
	_, err := os.Stat(c.path("notice_shown"))
	return os.IsNotExist(err)
}

// MarkNoticeShown records that the first-run notice was shown.
func (c *Client) MarkNoticeShown() error {
	if !c.enabled {
		return nil
	}
	if err := c.ensureDir(); err != nil {
		return err
	}
	return os.WriteFile(c.path("notice_shown"), []byte("1\n"), 0o600)
}

// line is one queued event as stored in queue.jsonl.
type line struct {
	Type        string         `json:"type"`
	MessageID   string         `json:"messageId"`
	Timestamp   time.Time      `json:"timestamp"`
	AnonymousID string         `json:"anonymousId,omitempty"`
	UserID      string         `json:"userId,omitempty"`
	Event       string         `json:"event,omitempty"`
	Properties  map[string]any `json:"properties,omitempty"`
	Traits      map[string]any `json:"traits,omitempty"`
}

func (c *Client) enqueue(l line) error {
	if !c.enabled {
		return nil
	}
	l.MessageID = analytics.NewMessageID()
	l.Timestamp = time.Now().UTC().Truncate(time.Millisecond)
	if l.AnonymousID = c.InstallID(); l.AnonymousID == "" {
		c.dropped.Add(1)
		return errors.New("cli: telemetry state directory is not writable")
	}
	raw, err := json.Marshal(l)
	if err != nil {
		return err
	}
	if err := c.appendLines([][]byte{raw}, false); err != nil {
		c.dropped.Add(1)
		return err
	}
	return nil
}

// Track queues an event. It waits at most LockTimeout; on timeout the event is
// dropped, counted and ErrLockTimeout is returned (callers ignore it).
func (c *Client) Track(event string, props map[string]any) error {
	if !c.enabled {
		return nil
	}
	return c.enqueue(line{Type: "track", Event: event, Properties: props, UserID: c.userID()})
}

// Identify persists userID for later events and queues an identify message.
func (c *Client) Identify(userID string, traits map[string]any) error {
	if !c.enabled {
		return nil
	}
	if userID == "" {
		return errors.New("cli: Identify needs a user id")
	}
	if err := c.ensureDir(); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(c.dir, "user-*.tmp")
	if err != nil {
		return err
	}
	_, werr := tmp.WriteString(userID + "\n")
	cerr := tmp.Close()
	if werr != nil || cerr != nil {
		os.Remove(tmp.Name())
		return errors.Join(werr, cerr)
	}
	if err := os.Rename(tmp.Name(), c.path("user_id")); err != nil {
		return err
	}
	return c.enqueue(line{Type: "identify", UserID: userID, Traits: traits})
}

func sendingName(pid int, n int64) string { return fmt.Sprintf("sending-%d-%d.jsonl", pid, n) }

// SendQueued sends the queued events synchronously, bounded by ctx. The queue
// is rotated to a private file under the lock; the network send runs outside
// the lock; events that could not be sent are appended back (and the file
// removed only then). Sending files left by crashed senders are picked up too.
// Only one process sends at a time: when another one is, Busy is set.
func (c *Client) SendQueued(ctx context.Context) (SendResult, error) {
	var res SendResult
	if !c.enabled {
		return res, nil
	}
	if _, err := os.Stat(c.dir); err != nil {
		return res, nil
	}
	sl, err := acquire(c.path(senderLock), 0)
	if errors.Is(err, ErrLockTimeout) {
		res.Busy = true
		return res, nil
	}
	if err != nil {
		return res, err
	}
	defer sl.release()

	files, err := c.rotate()
	if err != nil {
		return res, err
	}
	if len(files) == 0 {
		return res, nil
	}

	var lines [][]byte
	for _, f := range files {
		raw, err := os.ReadFile(f)
		if err != nil {
			return res, err
		}
		sc := bufio.NewScanner(bytes.NewReader(raw))
		sc.Buffer(make([]byte, 0, 64*1024), 1<<20)
		for sc.Scan() {
			if b := bytes.TrimSpace(sc.Bytes()); len(b) > 0 {
				lines = append(lines, append([]byte(nil), b...))
			}
		}
	}

	unsent, discarded, sent, sendErr := c.send(ctx, lines)
	res.Sent, res.Discarded = sent, discarded
	if len(unsent) > 0 {
		if err := c.appendLines(unsent, true); err != nil {
			return res, err // sending files stay; the next run resends them
		}
		res.Requeued = len(unsent)
	}
	for _, f := range files {
		_ = os.Remove(f)
	}
	return res, sendErr
}

// send delivers lines through the root SDK and returns the raw lines that
// still need a later attempt.
func (c *Client) send(ctx context.Context, lines [][]byte) (unsent [][]byte, discarded, sent int, err error) {
	type item struct {
		raw []byte
		l   line
	}
	var items []item
	for _, raw := range lines {
		var l line
		if json.Unmarshal(raw, &l) != nil || l.MessageID == "" || (l.Type != "track" && l.Type != "identify") {
			discarded++
			continue
		}
		items = append(items, item{raw, l})
	}
	if len(items) == 0 {
		return nil, discarded, 0, nil
	}

	shutdown := 30 * time.Second
	if dl, ok := ctx.Deadline(); ok {
		if shutdown = time.Until(dl); shutdown <= 0 {
			for _, it := range items {
				unsent = append(unsent, it.raw)
			}
			return unsent, discarded, 0, ctx.Err()
		}
	}
	var mu sync.Mutex
	results := map[string]error{}
	client, cerr := analytics.New(c.cfg.WriteKey, analytics.Config{
		Host:            c.cfg.Host,
		Release:         c.cfg.Release,
		Environment:     c.cfg.Environment,
		Namespace:       c.cfg.Namespace,
		Source:          "cli",
		Interval:        c.cfg.Interval,
		MaxRetries:      1,
		ShutdownTimeout: shutdown,
		Logger:          quietLogger{},
		OnResult: func(id string, e error) {
			mu.Lock()
			results[id] = e
			mu.Unlock()
		},
	})
	if cerr != nil {
		// No delivery was attempted: keep every valid line for a later run.
		for _, it := range items {
			unsent = append(unsent, it.raw)
		}
		return unsent, discarded, 0, cerr
	}
	for _, it := range items {
		var e error
		if it.l.Type == "track" {
			e = client.Track(analytics.Track{UserID: it.l.UserID, AnonymousID: it.l.AnonymousID, Event: it.l.Event,
				Properties: it.l.Properties, Timestamp: it.l.Timestamp, MessageID: it.l.MessageID})
		} else {
			e = client.Identify(analytics.Identify{UserID: it.l.UserID, AnonymousID: it.l.AnonymousID,
				Traits: it.l.Traits, Timestamp: it.l.Timestamp, MessageID: it.l.MessageID})
		}
		if e != nil { // invalid line: it can never be sent
			mu.Lock()
			results[it.l.MessageID] = errors.New("400 invalid")
			mu.Unlock()
		}
	}
	closed := make(chan struct{})
	go func() { _ = client.Close(); close(closed) }()
	select {
	case <-closed:
	case <-ctx.Done():
		err = ctx.Err()
	}

	mu.Lock()
	defer mu.Unlock()
	for _, it := range items {
		e, done := results[it.l.MessageID]
		switch {
		case done && e == nil:
			sent++
		case done && analytics.IsPermanentFailure(e):
			discarded++
		default:
			unsent = append(unsent, it.raw)
		}
	}
	return unsent, discarded, sent, err
}

type quietLogger struct{}

func (quietLogger) Logf(string, ...interface{})   {}
func (quietLogger) Errorf(string, ...interface{}) {}
