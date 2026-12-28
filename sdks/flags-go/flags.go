package flags

import (
	"context"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	analytics "github.com/wrapt-sh/analytics-go"
)

// SDKName is the value of the exposure property sdk.
const SDKName = "flags-go"

// Version is the SDK version, the exposure property sdk_version.
const Version = "0.0.0"

const (
	defaultPollInterval   = 30 * time.Second
	defaultRequestTimeout = 10 * time.Second
	maxBodyBytes          = 16 << 20
	dedupeMax             = 100000
	dedupeTTL             = 24 * time.Hour
)

// Config configures a Client. ClientKey and FlagsHost are required.
type Config struct {
	// ClientKey names the payload object, {FlagsHost}/{ClientKey}.json. A web
	// render uses the site's browser client key, a product evaluator a server
	// key (one Client per key).
	ClientKey string
	// FlagsHost is where payloads are published, ending in ".../flags/v1" (no
	// default).
	FlagsHost string
	// BrowserFlagsHost is the flags host the browser should use (the bootstrap's
	// flags_host); default FlagsHost.
	BrowserFlagsHost string

	// Analytics receives experiment_exposure events of tracking evaluators and
	// is the source of the account group memory. Optional: without it
	// exposures are dropped and counted (Stats.ExposureNoAnalytics). The
	// caller owns it and closes it.
	Analytics *analytics.Client

	// Environment is the deployment environment; the X-Hx-Force header is
	// honoured only when it is not "prod" or "production".
	Environment string

	// PollInterval is the payload refresh interval (default 30 s). A negative
	// value turns background polling off (the first fetch still runs).
	PollInterval time.Duration
	// RequestTimeout bounds each payload and policy request (default 10 s).
	RequestTimeout time.Duration
	// HTTPClient is used for payload and policy requests (default
	// http.DefaultClient with RequestTimeout).
	HTTPClient *http.Client

	// APIHost is the collection host that serves /_hx/policy; PolicyURL
	// overrides the whole URL. Neither set: no policy is ever valid and every
	// country is consent_required (fail closed).
	APIHost   string
	PolicyURL string
	// PolicyKeys adds trusted policy signing keys: kid to a base64url (no
	// padding) raw 32-byte Ed25519 public key. They are merged with the built-in
	// keyring (empty until DT3 creates the production key); an entry here
	// replaces a built-in key of the same kid.
	PolicyKeys map[string]string
	// CountryHeader names the request header with the visitor's country
	// (default CloudFront-Viewer-Country). Without a country in it the strictest
	// mode of the policy applies.
	CountryHeader string
	// CookieDomain sets Domain= on the _hx_id cookie when issuing it.
	CookieDomain string
	// InsecureCookies drops the Secure attribute of the cookies this SDK sets.
	// For tests on plain HTTP only.
	InsecureCookies bool

	// Now is the clock (policy expiry, de-duplication TTL); default time.Now.
	Now func() time.Time
	// Logger receives delivery and policy problems (default: discarded).
	Logger *slog.Logger
}

// Stats are the counters of a Client (plan D5, D7).
type Stats struct {
	Exposures            int64 // exposures produced (after de-duplication)
	Deduped              int64 // exposures suppressed by de-duplication
	ExposureNoIdentity   int64 // dropped: no user or anonymous id
	ExposureNoAnalytics  int64 // dropped: Config.Analytics not set
	ExposureErrors       int64 // analytics.Track returned an error
	MissingHashAttribute int64 // evaluations of an experiment flag without the unit id
	InvalidUnitID        int64 // unit ids that are not printable ASCII
	InvalidRules         int64 // experiment rules dropped by payload validation
	PayloadErrors        int64 // payloads rejected (bad JSON or unknown format)
	FetchOK              int64
	FetchNotModified     int64
	FetchErrors          int64 // HTTP errors, timeouts, unreadable bodies
	PolicyFetches        int64
	PolicyErrors         int64 // policy fetches or verifications that failed
}

type counters struct {
	exposures, deduped, noIdentity, noAnalytics, exposureErrors         atomic.Int64
	missingHash, invalidUnit, invalidRules, payloadErrors               atomic.Int64
	fetchOK, fetchNotModified, fetchErrors, policyFetches, policyErrors atomic.Int64
}

// Client delivers and evaluates flags for one client key. It is safe for
// concurrent use.
type Client struct {
	cfg   Config
	now   func() time.Time
	http  *http.Client
	log   *slog.Logger
	snap  atomic.Pointer[snapshot]
	ctr   counters
	dedup *dedupe
	keys  map[string][]byte // policy keyring (kid -> Ed25519 public key)

	etag string // poller only

	policyMu  sync.Mutex
	policy    *policyState
	policyTry time.Time // next allowed policy fetch after a failure

	ready     chan struct{}
	readyOnce sync.Once
	cancel    context.CancelFunc
	done      chan struct{}
	closed    atomic.Bool
}

// New creates a Client and starts delivery: the payload is fetched at once
// and then every PollInterval. ctx bounds the lifetime of the background
// polling; Close stops it too. Until a payload arrives every flag returns the
// caller's default.
func New(ctx context.Context, cfg Config) (*Client, error) {
	if cfg.ClientKey == "" {
		return nil, errors.New("flags: ClientKey is required")
	}
	if cfg.FlagsHost == "" {
		return nil, errors.New("flags: FlagsHost is required (there is no default)")
	}
	if cfg.PollInterval == 0 {
		cfg.PollInterval = defaultPollInterval
	}
	if cfg.RequestTimeout <= 0 {
		cfg.RequestTimeout = defaultRequestTimeout
	}
	if cfg.CountryHeader == "" {
		cfg.CountryHeader = "CloudFront-Viewer-Country"
	}
	if cfg.BrowserFlagsHost == "" {
		cfg.BrowserFlagsHost = cfg.FlagsHost
	}
	if strings.ContainsAny(cfg.CookieDomain, "; \r\n") {
		return nil, errors.New("flags: CookieDomain contains invalid characters")
	}
	keys, err := buildKeyring(cfg.PolicyKeys)
	if err != nil {
		return nil, err
	}
	c := &Client{cfg: cfg, now: cfg.Now, http: cfg.HTTPClient, log: cfg.Logger, keys: keys,
		ready: make(chan struct{}), done: make(chan struct{})}
	if c.now == nil {
		c.now = time.Now
	}
	if c.http == nil {
		c.http = &http.Client{Timeout: cfg.RequestTimeout}
	}
	if c.log == nil {
		c.log = slog.New(slog.NewTextHandler(io.Discard, nil))
	}
	c.dedup = newDedupe(dedupeMax, dedupeTTL, c.now)
	ctx, c.cancel = context.WithCancel(ctx)
	go c.poll(ctx)
	return c, nil
}

// Ready blocks until the first payload fetch attempt has finished, whether it
// succeeded or not, or ctx ends. It returns ctx's error in that case.
func (c *Client) Ready(ctx context.Context) error {
	select {
	case <-c.ready:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// Close stops polling and waits for the poller to exit. It does not close
// Config.Analytics. Close is idempotent.
func (c *Client) Close() error {
	c.closed.Store(true)
	c.cancel()
	<-c.done
	return nil
}

// Stats returns a snapshot of the counters.
func (c *Client) Stats() Stats {
	return Stats{
		Exposures: c.ctr.exposures.Load(), Deduped: c.ctr.deduped.Load(),
		ExposureNoIdentity: c.ctr.noIdentity.Load(), ExposureNoAnalytics: c.ctr.noAnalytics.Load(),
		ExposureErrors: c.ctr.exposureErrors.Load(), MissingHashAttribute: c.ctr.missingHash.Load(),
		InvalidUnitID: c.ctr.invalidUnit.Load(), InvalidRules: c.ctr.invalidRules.Load(),
		PayloadErrors: c.ctr.payloadErrors.Load(), FetchOK: c.ctr.fetchOK.Load(),
		FetchNotModified: c.ctr.fetchNotModified.Load(), FetchErrors: c.ctr.fetchErrors.Load(),
		PolicyFetches: c.ctr.policyFetches.Load(), PolicyErrors: c.ctr.policyErrors.Load(),
	}
}

// HasPayload reports whether a valid payload has been loaded.
func (c *Client) HasPayload() bool { return c.snap.Load() != nil }

// PayloadVersion is the payload_version of the loaded payload, "" without one.
func (c *Client) PayloadVersion() string {
	if s := c.snap.Load(); s != nil {
		return s.version
	}
	return ""
}

// setPayload validates and installs a payload; on error the previous payload
// stays and PayloadErrors is counted.
func (c *Client) setPayload(data []byte) error {
	snap, err := parsePayload(data)
	if err != nil {
		c.ctr.payloadErrors.Add(1)
		return err
	}
	c.ctr.invalidRules.Add(int64(snap.invalid))
	c.snap.Store(snap)
	return nil
}

func (c *Client) flagsURL() string {
	return strings.TrimRight(c.cfg.FlagsHost, "/") + "/" + c.cfg.ClientKey + ".json"
}

func quietSlog() *slog.Logger { return slog.New(slog.NewTextHandler(io.Discard, nil)) }

func sortStrings(s []string) { sort.Strings(s) }
