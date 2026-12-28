package flags

import (
	"context"
	"crypto/ed25519"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"regexp"
	"strings"
	"time"

	analytics "github.com/wrapt-sh/analytics-go"
)

// builtinPolicyKeys is the keyring shipped with the SDK: policy signing key
// id to its base64url (no padding) raw 32-byte Ed25519 public key. It is
// EMPTY until DT3 creates the production key pair (owner action) and adds the
// public key here. With an empty keyring and no Config.PolicyKeys no policy
// verifies, and every country is consent_required (ADR-0068, fail closed).
var builtinPolicyKeys = map[string]string{}

const (
	policyMaxAge = time.Hour       // a policy is cached at most this long (plan D6)
	policyRetry  = 5 * time.Second // pause after a failed policy fetch
)

// policy is the verified ADR-0068 document.
type policy struct {
	Version       int64                     `json:"version"`
	IssuedAt      int64                     `json:"issued_at"`
	ExpiresAt     int64                     `json:"expires_at"`
	DefaultMode   analytics.Mode            `json:"default_mode"`
	Modes         map[string]analytics.Mode `json:"modes"`
	ConsentCookie string                    `json:"consent_cookie"`
}

type policyState struct {
	p         *policy
	fetchedAt time.Time
}

func validMode(m analytics.Mode) bool {
	return m == analytics.ConsentRequired || m == analytics.ExemptMeasurement || m == analytics.Full
}

func buildKeyring(extra map[string]string) (map[string][]byte, error) {
	keys := map[string][]byte{}
	for _, src := range []map[string]string{builtinPolicyKeys, extra} {
		for kid, enc := range src {
			raw, err := base64.RawURLEncoding.DecodeString(enc)
			if err != nil || len(raw) != ed25519.PublicKeySize {
				return nil, fmt.Errorf("flags: policy key %q is not a base64url raw 32-byte Ed25519 key", kid)
			}
			keys[kid] = raw
		}
	}
	return keys, nil
}

// policyError carries the reason of a rejected policy: "format", "alg", "kid",
// "signature" or "expired" (the check order of the shared policy vectors).
type policyError struct{ reason, detail string }

func (e *policyError) Error() string { return "policy: " + e.reason + ": " + e.detail }

func reject(reason, detail string) error { return &policyError{reason, detail} }

var countryRe = regexp.MustCompile(`^[A-Z]{2}$`)

// verifyPolicy checks a JWS compact serialisation (RFC 7515) signed with
// EdDSA by a key of the keyring and returns the policy if it has not expired
// at now (expires_at <= now is expired).
func verifyPolicy(token string, keys map[string][]byte, now time.Time) (*policy, error) {
	parts := strings.Split(strings.TrimSpace(token), ".")
	if len(parts) != 3 {
		return nil, reject("format", "not a JWS compact serialisation")
	}
	var seg [3][]byte
	for i, p := range parts {
		raw, err := base64.RawURLEncoding.DecodeString(p)
		if err != nil {
			return nil, reject("format", "segment is not base64url")
		}
		seg[i] = raw
	}
	var header struct {
		Alg string `json:"alg"`
		Kid string `json:"kid"`
	}
	if err := json.Unmarshal(seg[0], &header); err != nil {
		return nil, reject("format", "header is not JSON")
	}
	if header.Alg != "EdDSA" {
		return nil, reject("alg", header.Alg)
	}
	key, ok := keys[header.Kid]
	if header.Kid == "" || !ok {
		return nil, reject("kid", header.Kid)
	}
	if len(seg[2]) != ed25519.SignatureSize ||
		!ed25519.Verify(ed25519.PublicKey(key), []byte(parts[0]+"."+parts[1]), seg[2]) {
		return nil, reject("signature", "does not verify")
	}
	var p policy
	if err := json.Unmarshal(seg[1], &p); err != nil {
		return nil, reject("format", "payload shape")
	}
	if p.Version < 0 || p.ConsentCookie == "" || !validMode(p.DefaultMode) || p.Modes == nil {
		return nil, reject("format", "payload shape")
	}
	for cc, m := range p.Modes {
		if !countryRe.MatchString(cc) || !validMode(m) {
			return nil, reject("format", "modes")
		}
	}
	if p.ExpiresAt <= now.Unix() {
		return nil, reject("expired", "")
	}
	return &p, nil
}

func (c *Client) policyURL() string {
	if c.cfg.PolicyURL != "" {
		return c.cfg.PolicyURL
	}
	if c.cfg.APIHost != "" {
		return strings.TrimRight(c.cfg.APIHost, "/") + "/_hx/policy"
	}
	return ""
}

// currentPolicy returns the cached policy, refreshing it when it is older
// than an hour or has expired (single-flight: concurrent callers wait for one
// fetch). nil means no valid policy: callers fail closed.
func (c *Client) currentPolicy(ctx context.Context) *policy {
	c.policyMu.Lock()
	defer c.policyMu.Unlock()
	now := c.now()
	st := c.policy
	if st != nil && now.Before(st.fetchedAt.Add(policyMaxAge)) && now.Before(time.Unix(st.p.ExpiresAt, 0)) {
		return st.p
	}
	if url := c.policyURL(); url != "" && !now.Before(c.policyTry) {
		p, err := c.fetchPolicy(ctx, url)
		now = c.now() // the fetch took time: judge expiry and caching by the clock after it
		if err != nil {
			c.ctr.policyErrors.Add(1)
			c.policyTry = now.Add(policyRetry)
			c.log.Warn("flags: policy refresh failed", "error", err)
		} else {
			c.policy = &policyState{p: p, fetchedAt: now}
			return p
		}
	}
	if st != nil && now.Before(time.Unix(st.p.ExpiresAt, 0)) {
		return st.p // a failed refresh keeps a still-valid policy
	}
	return nil
}

func (c *Client) fetchPolicy(ctx context.Context, url string) (*policy, error) {
	c.ctr.policyFetches.Add(1)
	rctx, cancel := context.WithTimeout(ctx, c.cfg.RequestTimeout)
	defer cancel()
	req, err := http.NewRequestWithContext(rctx, http.MethodGet, url, nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Accept", "application/jose")
	resp, err := c.http.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("policy: HTTP %d", resp.StatusCode)
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, 1<<20))
	if err != nil {
		return nil, err
	}
	return verifyPolicy(string(body), c.keys, c.now())
}

var countryHeaderRe = regexp.MustCompile(`^[ \t]*([A-Za-z]{2})[ \t]*$`)

// countryOf returns the country a header value names, in upper case, or ""
// when it names none: no value, not two ASCII letters (Cloudflare sends T1 for
// Tor), or the codes XX and ZZ, which stand for "unknown".
func countryOf(value string) string {
	m := countryHeaderRe.FindStringSubmatch(value)
	if m == nil {
		return ""
	}
	if cc := strings.ToUpper(m[1]); cc != "XX" && cc != "ZZ" {
		return cc
	}
	return ""
}

// strictest returns the strictest mode anywhere in the policy, the default
// included.
func (p *policy) strictest() analytics.Mode {
	used := map[analytics.Mode]bool{p.DefaultMode: true}
	for _, m := range p.Modes {
		used[m] = true
	}
	for _, m := range []analytics.Mode{analytics.ConsentRequired, analytics.ExemptMeasurement} {
		if used[m] {
			return m
		}
	}
	return analytics.Full
}

// modeFor returns the collection mode of a country (a countryOf result) and
// the consent cookie name. A country without an entry gets the default mode.
// An unknown country ("") gets the strictest mode of the policy: the visitor
// may be in any of its countries. Without a valid policy the mode is
// consent_required for everybody.
func (c *Client) modeFor(ctx context.Context, country string) (analytics.Mode, string) {
	p := c.currentPolicy(ctx)
	if p == nil {
		return analytics.ConsentRequired, analytics.ConsentCookie
	}
	cookie := p.ConsentCookie
	if cookie == "" {
		cookie = analytics.ConsentCookie
	}
	if country == "" {
		return p.strictest(), cookie
	}
	if m, ok := p.Modes[country]; ok {
		return m, cookie
	}
	return p.DefaultMode, cookie
}
