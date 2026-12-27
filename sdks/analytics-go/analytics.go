// Package analytics is the Go server SDK of Wrapt product analytics
// (ADR-0063, PRD-07 PA-FR-02): the Segment Spec over github.com/segmentio/analytics-go/v3
// with Wrapt context defaults, a bounded non-blocking queue, group carry-over
// and consent passthrough.
package analytics

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"sync"
	"sync/atomic"
	"time"

	segment "github.com/segmentio/analytics-go/v3"
)

// Logger is the base library's logger interface.
type Logger = segment.Logger

// ErrClosed is returned by calls made after Close.
var ErrClosed = errors.New("analytics: client is closed")

// Config configures a Client. Host is required; every other zero value means
// the documented default.
type Config struct {
	// Host is the collection host, e.g. https://collect.example (required).
	Host string

	Release     string
	Environment string
	Namespace   string
	// Source is context.wrapt.source: "server" (default) or "cli".
	Source string
	// Groups are the default context.groups of every message.
	Groups map[string]string

	// Interval is the batch flush interval (default 2s); BatchSize the largest
	// batch (default 100); MaxQueue the ring buffer capacity (default 10,000).
	Interval  time.Duration
	BatchSize int
	MaxQueue  int
	// MaxRetries is the base client's retry count (default: its own, 10).
	MaxRetries int
	// ShutdownTimeout bounds how long Close waits to drain and retry
	// (default 30s).
	ShutdownTimeout time.Duration

	Transport http.RoundTripper
	Logger    Logger
	Debug     bool

	// OnResult, when set, is called once per message that was handed to the
	// transport, with a nil error on success. It must return quickly.
	OnResult func(messageID string, err error)

	pausePump bool // tests: keep messages in the ring
}

// Stats are the queue counters.
type Stats struct {
	Queued   int64 // waiting in the ring buffer
	InFlight int64 // handed to the transport, not yet resolved
	Dropped  int64 // ring overflow, oversize, or discarded at shutdown
	Sent     int64 // accepted by the endpoint
	Failed   int64 // permanently failed or retries exhausted
}

// Client sends analytics messages. It is safe for concurrent use.
type Client struct {
	key string
	cfg Config

	q      *ring
	groups *groupCache

	baseMu sync.RWMutex
	base   segment.Client

	inflight atomic.Int64
	sent     atomic.Int64
	failed   atomic.Int64
	dropped  atomic.Int64 // oversize only; ring overflow is counted by the ring

	stopping atomic.Bool
	closed   atomic.Bool
	aborted  atomic.Bool
	abort    chan struct{}
	pumpDone chan struct{}
	closers  sync.WaitGroup
	closeMu  sync.Mutex
}

// New creates a Client. It returns an error when the write key or Host is
// empty, or the configuration is invalid.
func New(writeKey string, cfg Config) (*Client, error) {
	if writeKey == "" {
		return nil, errors.New("analytics: write key is required")
	}
	if cfg.Host == "" {
		return nil, errors.New("analytics: Host is required (there is no default endpoint)")
	}
	cfg.Host = normalizeHost(cfg.Host)
	if cfg.Interval == 0 {
		cfg.Interval = 2 * time.Second
	}
	if cfg.BatchSize == 0 {
		cfg.BatchSize = 100
	}
	if cfg.MaxQueue == 0 {
		cfg.MaxQueue = 10000
	}
	if cfg.MaxQueue < 0 {
		return nil, errors.New("analytics: MaxQueue must not be negative")
	}
	if cfg.ShutdownTimeout == 0 {
		cfg.ShutdownTimeout = 30 * time.Second
	}
	if cfg.Source == "" {
		cfg.Source = "server"
	}
	c := &Client{
		key:      writeKey,
		cfg:      cfg,
		q:        newRing(cfg.MaxQueue),
		groups:   newGroupCache(defaultGroupCacheSize),
		abort:    make(chan struct{}),
		pumpDone: make(chan struct{}),
	}
	base, err := c.newBase()
	if err != nil {
		return nil, err
	}
	c.base = base
	if cfg.pausePump {
		close(c.pumpDone)
	} else {
		go c.pump()
	}
	return c, nil
}

func (c *Client) newBase() (segment.Client, error) {
	return segment.NewWithConfig(c.key, segment.Config{
		Endpoint:        c.cfg.Host,
		Interval:        c.cfg.Interval,
		BatchSize:       c.cfg.BatchSize,
		Callback:        callbacks{c},
		Logger:          c.cfg.Logger,
		Verbose:         c.cfg.Debug,
		Transport:       c.cfg.Transport,
		MaxRetries:      c.cfg.MaxRetries,
		ShutdownTimeout: c.cfg.ShutdownTimeout,
		DefaultContext:  &segment.Context{}, // a private copy: the base library writes to it
	})
}

func (c *Client) currentBase() segment.Client {
	c.baseMu.RLock()
	defer c.baseMu.RUnlock()
	return c.base
}

// Track is a track message (an action a user performed).
type Track struct {
	UserID      string
	AnonymousID string
	Event       string
	Properties  map[string]any
	Context     map[string]any
	Consent     *Consent
	Timestamp   time.Time
	MessageID   string
}

// Page is a page view message.
type Page struct {
	UserID      string
	AnonymousID string
	Name        string
	Properties  map[string]any
	Context     map[string]any
	Consent     *Consent
	Timestamp   time.Time
	MessageID   string
}

// Identify sets traits of a user.
type Identify struct {
	UserID      string
	AnonymousID string
	Traits      map[string]any
	Context     map[string]any
	Consent     *Consent
	Timestamp   time.Time
	MessageID   string
}

// Group puts a user into a group (an account by default). Later messages for
// the user carry context.groupId and context.groups.
type Group struct {
	UserID      string
	AnonymousID string
	GroupID     string
	Type        string // default "account"
	Traits      map[string]any
	Context     map[string]any
	Consent     *Consent
	Timestamp   time.Time
	MessageID   string
}

// Alias links previousId to userId.
type Alias struct {
	UserID     string
	PreviousID string
	Context    map[string]any
	Consent    *Consent
	Timestamp  time.Time
	MessageID  string
}

func needID(kind, user, anon string) error {
	if user == "" && anon == "" {
		return fmt.Errorf("analytics: %s needs a UserID or an AnonymousID", kind)
	}
	return nil
}

func userKey(user, anon string) string {
	if user != "" {
		return "u:" + user
	}
	return "a:" + anon
}

func (c *Client) stamp(id string, ts time.Time) (string, time.Time) {
	if id == "" {
		id = newMessageID()
	}
	if ts.IsZero() {
		ts = time.Now()
	}
	return id, ts.UTC().Truncate(time.Millisecond)
}

func (c *Client) userContext(user, anon string, call map[string]any, consent *Consent) map[string]any {
	st, ok := c.groups.get(userKey(user, anon))
	return c.buildContext(st, ok, call, consent)
}

// Track sends a track message. It returns an error only for invalid input.
func (c *Client) Track(m Track) error {
	if m.Event == "" {
		return errors.New("analytics: Track needs an Event")
	}
	if err := needID("Track", m.UserID, m.AnonymousID); err != nil {
		return err
	}
	id, ts := c.stamp(m.MessageID, m.Timestamp)
	return c.submit(segment.Track{
		Type: "track", MessageId: id, Timestamp: ts, UserId: m.UserID, AnonymousId: m.AnonymousID,
		Event: m.Event, Properties: m.Properties,
		Context: &segment.Context{Extra: c.userContext(m.UserID, m.AnonymousID, m.Context, m.Consent)},
	})
}

// Page sends a page message.
func (c *Client) Page(m Page) error {
	if err := needID("Page", m.UserID, m.AnonymousID); err != nil {
		return err
	}
	id, ts := c.stamp(m.MessageID, m.Timestamp)
	return c.submit(segment.Page{
		Type: "page", MessageId: id, Timestamp: ts, UserId: m.UserID, AnonymousId: m.AnonymousID,
		Name: m.Name, Properties: m.Properties,
		Context: &segment.Context{Extra: c.userContext(m.UserID, m.AnonymousID, m.Context, m.Consent)},
	})
}

// Identify sends an identify message.
func (c *Client) Identify(m Identify) error {
	if err := needID("Identify", m.UserID, m.AnonymousID); err != nil {
		return err
	}
	id, ts := c.stamp(m.MessageID, m.Timestamp)
	return c.submit(segment.Identify{
		Type: "identify", MessageId: id, Timestamp: ts, UserId: m.UserID, AnonymousId: m.AnonymousID,
		Traits:  m.Traits,
		Context: &segment.Context{Extra: c.userContext(m.UserID, m.AnonymousID, m.Context, m.Consent)},
	})
}

// Group sends a group message and remembers the user's group.
func (c *Client) Group(m Group) error {
	if m.GroupID == "" {
		return errors.New("analytics: Group needs a GroupID")
	}
	if err := needID("Group", m.UserID, m.AnonymousID); err != nil {
		return err
	}
	id, ts := c.stamp(m.MessageID, m.Timestamp)
	st := c.groups.set(userKey(m.UserID, m.AnonymousID), m.GroupID, m.Type)
	return c.submit(segment.Group{
		Type: "group", MessageId: id, Timestamp: ts, UserId: m.UserID, AnonymousId: m.AnonymousID,
		GroupId: m.GroupID, Traits: m.Traits,
		Context: &segment.Context{Extra: c.buildContext(st, true, m.Context, m.Consent)},
	})
}

// Alias sends an alias message.
func (c *Client) Alias(m Alias) error {
	if m.UserID == "" || m.PreviousID == "" {
		return errors.New("analytics: Alias needs a UserID and a PreviousID")
	}
	id, ts := c.stamp(m.MessageID, m.Timestamp)
	return c.submit(segment.Alias{
		Type: "alias", MessageId: id, Timestamp: ts, UserId: m.UserID, PreviousId: m.PreviousID,
		Context: &segment.Context{Extra: c.userContext(m.UserID, "", m.Context, m.Consent)},
	})
}

// submit applies the size limit and appends to the ring; it never blocks.
func (c *Client) submit(m segment.Message) error {
	if c.stopping.Load() {
		return ErrClosed
	}
	if tooBig(m) {
		c.dropped.Add(1)
		c.report(m, segment.ErrMessageTooBig)
		return nil
	}
	c.q.push(m)
	return nil
}

// Stats returns the queue counters.
func (c *Client) Stats() Stats {
	return Stats{
		Queued:   int64(c.q.len()),
		InFlight: c.inflight.Load(),
		Dropped:  c.q.dropped.Load() + c.dropped.Load(),
		Sent:     c.sent.Load(),
		Failed:   c.failed.Load(),
	}
}

func (c *Client) idle() bool { return c.q.len() == 0 && c.inflight.Load() == 0 }

// Flush hands every queued message to the transport and waits until all of
// them are resolved or ctx ends.
func (c *Client) Flush(ctx context.Context) error {
	if c.closed.Load() {
		return nil
	}
	// 1. Wait for the ring to drain into the base client.
	if err := c.waitFor(ctx, func() bool { return c.q.len() == 0 }); err != nil {
		return err
	}
	// 2. Replace the base client and close the old one: closing flushes its
	// pending batch at once instead of waiting for the interval.
	fresh, err := c.newBase()
	if err != nil {
		return err
	}
	c.baseMu.Lock()
	if c.closed.Load() {
		// Close already ran (or is closing the current base): a fresh
		// transport installed now would never be closed.
		c.baseMu.Unlock()
		_ = fresh.Close()
		return nil
	}
	old := c.base
	c.base = fresh
	c.closers.Add(1)
	c.baseMu.Unlock()
	go func() {
		defer c.closers.Done()
		_ = old.Close()
	}()
	// 3. Wait for everything handed over to resolve.
	return c.waitFor(ctx, c.idle)
}

func (c *Client) waitFor(ctx context.Context, cond func() bool) error {
	t := time.NewTicker(2 * time.Millisecond)
	defer t.Stop()
	for !cond() {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-t.C:
		}
	}
	return nil
}

// Close drains the queue (bounded by ShutdownTimeout), flushes and closes the
// transport. Later calls fail with ErrClosed; Close itself is idempotent.
func (c *Client) Close() error {
	c.closeMu.Lock()
	defer c.closeMu.Unlock()
	if c.closed.Load() {
		return nil
	}
	c.stopping.Store(true)
	c.q.signal()
	timer := time.NewTimer(c.cfg.ShutdownTimeout)
	defer timer.Stop()
	select {
	case <-c.pumpDone:
	case <-timer.C:
		c.aborted.Store(true)
		close(c.abort)
		<-c.pumpDone
	}
	c.q.clear()
	c.closed.Store(true)
	err := c.currentBase().Close()
	c.closers.Wait()
	if errors.Is(err, segment.ErrClosed) {
		err = nil
	}
	return err
}

// IsPermanentFailure reports whether a failure reported through OnResult can
// never succeed on retry: an oversized message, or a 4xx answer other than
// 408 and 429 (400/401/413 are dropped, plan D2).
func IsPermanentFailure(err error) bool {
	if err == nil {
		return false
	}
	if errors.Is(err, segment.ErrMessageTooBig) {
		return true
	}
	s := err.Error()
	if len(s) < 4 || s[3] != ' ' {
		return false
	}
	var code int
	for _, ch := range s[:3] {
		if ch < '0' || ch > '9' {
			return false
		}
		code = code*10 + int(ch-'0')
	}
	return code >= 400 && code < 500 && code != 408 && code != 429
}
