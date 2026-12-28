package flags

import (
	"context"
	"encoding/json"
	"errors"
	"html/template"
	"net/http"
	"net/url"
	"regexp"
	"strings"

	"github.com/google/uuid"
	analytics "github.com/wrapt-sh/analytics-go"
)

const (
	forceCookie     = "_hx_force"
	forceHeader     = "X-Hx-Force"
	forceParam      = "hx_force"
	idCookieMaxAge  = "33696000" // 390 days
	forceCookieAge  = "86400"
	bootstrapSource = "server"
)

var forceTokenRe = regexp.MustCompile(`^[A-Za-z0-9._-]+$`)

// Visitor is the web-render view of one request (ADR-0071 section 7.1): who
// the visitor is, as far as consent allows, and an evaluator that never logs
// exposures (the browser logs them after the hand-off).
type Visitor struct {
	// Enrolled is true when a visitor id exists, so the visitor can be put in
	// experiments. It is false where consent does not allow an identifier.
	Enrolled bool
	// VisitorID is the _hx_id of an enrolled visitor, "" otherwise.
	VisitorID string
	// Mode and Country are the collection mode and the country it came from
	// ("" when the country is unknown).
	Mode    analytics.Mode
	Country string
	// Forced are the QA overrides accepted for this request (experiment key to
	// variation key).
	Forced map[string]string
	// Evaluator has tracking off. Use it for the render and then add
	// BootstrapScript() to the page.
	Evaluator *Evaluator

	c     *Client
	attrs Attributes
	snap  *snapshot // the payload this render used (nil: none)
}

// Visitor decides, from the signed policy, the country header and the
// _hx_consent cookie, whether the request may carry a visitor id (ADR-0068
// issuer rule). If it may, it reuses a valid UUIDv7 _hx_id cookie or issues a
// new one with Set-Cookie on w. If it may not, no cookie is set, any _hx_id
// is ignored and the visitor is not enrolled. An unknown country gets the
// strictest mode of the policy; without a valid policy every country is
// consent_required. It also reads QA forcing (hx_force query
// parameter, _hx_force cookie, and X-Hx-Force header outside production).
func (c *Client) Visitor(w http.ResponseWriter, r *http.Request, attrs Attributes) (*Visitor, error) {
	if w == nil || r == nil {
		return nil, errors.New("flags: Visitor needs a ResponseWriter and a Request")
	}
	// A repeated header is one value with commas (as in Node): it names no country.
	country := countryOf(strings.Join(r.Header.Values(c.cfg.CountryHeader), ", "))
	mode, consentName := c.modeFor(r.Context(), country)
	var mirror analytics.Choice
	if ck, err := r.Cookie(consentName); err == nil {
		if choice, _, ok := analytics.DecodeConsentCookie(unescape(ck.Value)); ok {
			mirror = choice
		}
	}
	attrs = withoutReservedAttrs(attrs)
	v := &Visitor{Mode: mode, Country: country, c: c, attrs: attrs}
	if analytics.MayIssueVisitorID(mode, mirror) {
		v.Enrolled = true
		if ck, err := r.Cookie(analytics.IDCookie); err == nil && isUUIDv7(ck.Value) {
			v.VisitorID = ck.Value
		} else {
			id, err := uuid.NewV7()
			if err != nil {
				return nil, err
			}
			v.VisitorID = id.String()
			w.Header().Add("Set-Cookie", c.idCookie(v.VisitorID))
		}
	}
	v.Forced = c.readForce(w, r)
	v.snap = c.snap.Load()
	v.Evaluator = c.newEval(Identity{AnonymousID: v.VisitorID}, attrs, false, bootstrapSource, v.Forced)
	v.Evaluator.pinned, v.Evaluator.pin = true, v.snap
	return v, nil
}

// withoutReservedAttrs copies attrs without the unit ids (visitor_id, user_id,
// account_id): a web render takes them from the consent-gated identity only,
// so a caller cannot enrol a denied request or put an id into the page.
func withoutReservedAttrs(attrs Attributes) Attributes {
	out := make(Attributes, len(attrs))
	for k, v := range attrs {
		if k == attrVisitor || k == attrUser || k == attrAccount {
			continue
		}
		out[k] = v
	}
	return out
}

func (c *Client) idCookie(id string) string {
	s := analytics.IDCookie + "=" + id + "; Path=/"
	if c.cfg.CookieDomain != "" {
		s += "; Domain=" + c.cfg.CookieDomain
	}
	s += "; Max-Age=" + idCookieMaxAge + "; SameSite=Lax"
	if !c.cfg.InsecureCookies {
		s += "; Secure"
	}
	return s
}

func unescape(s string) string {
	if u, err := url.QueryUnescape(s); err == nil {
		return u
	}
	return s
}

// parseForce parses "AB-14:B,AB-15:A"; parts that are malformed or contain
// anything but letters, digits, '.', '_' and '-' are ignored.
func parseForce(s string) map[string]string {
	out := map[string]string{}
	for _, part := range strings.Split(s, ",") {
		k, val, ok := strings.Cut(part, ":")
		k, val = strings.TrimSpace(k), strings.TrimSpace(val)
		if ok && forceTokenRe.MatchString(k) && forceTokenRe.MatchString(val) {
			out[k] = val
		}
	}
	return out
}

func formatForce(m map[string]string) string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sortStrings(keys)
	parts := make([]string, len(keys))
	for i, k := range keys {
		parts[i] = k + ":" + m[k]
	}
	return strings.Join(parts, ",")
}

// readForce applies QA forcing (plan D10) and writes the _hx_force cookie
// when the query parameter is present.
func (c *Client) readForce(w http.ResponseWriter, r *http.Request) map[string]string {
	forced := map[string]string{}
	if vals, present := r.URL.Query()[forceParam]; present {
		raw := ""
		if len(vals) > 0 {
			raw = vals[0]
		}
		if strings.TrimSpace(raw) == "" {
			w.Header().Add("Set-Cookie", forceCookie+"=; Max-Age=0; Path=/; SameSite=Lax")
		} else if q := parseForce(raw); len(q) > 0 {
			for k, v := range q {
				forced[k] = v
			}
			w.Header().Add("Set-Cookie", forceCookie+"="+formatForce(q)+"; Max-Age="+forceCookieAge+"; Path=/; SameSite=Lax")
		}
	} else if ck, err := r.Cookie(forceCookie); err == nil {
		for k, v := range parseForce(unescape(ck.Value)) {
			forced[k] = v
		}
	}
	if env := strings.ToLower(c.cfg.Environment); env != "prod" && env != "production" {
		for k, v := range parseForce(r.Header.Get(forceHeader)) {
			forced[k] = v
		}
	}
	return forced
}

// Bootstrap is the page-to-browser hand-off (plan D8, D9): the browser module
// configuration plus the hint for the experiments evaluated during the render.
type Bootstrap struct {
	ClientKey string `json:"client_key"`
	FlagsHost string `json:"flags_host"`
	// PayloadVersion is the immutable payload the render used; nil (JSON null)
	// when the client had no payload, which tells the browser the page was
	// rendered with defaults and must log no exposure.
	PayloadVersion *string           `json:"payload_version"`
	Attributes     map[string]any    `json:"attributes"`
	Assigned       map[string]string `json:"assigned"`
	// Enrolled is Visitor.Enrolled: false tells the browser the server render
	// was not enrolled (no consent), so it must not log a template track().
	Enrolled bool              `json:"enrolled"`
	Forced   map[string]string `json:"forced,omitempty"`
	Source   string            `json:"source"`
}

// Bootstrap returns the hand-off for the experiments this visitor's evaluator
// has enrolled the unit in so far; call it after rendering.
func (v *Visitor) Bootstrap() Bootstrap {
	b := Bootstrap{
		ClientKey: v.c.cfg.ClientKey, FlagsHost: v.c.cfg.BrowserFlagsHost,
		Attributes: map[string]any{}, Assigned: v.Evaluator.Assigned(), Enrolled: v.Enrolled, Source: bootstrapSource,
	}
	for k, val := range v.attrs {
		b.Attributes[k] = val
	}
	if len(v.Forced) > 0 {
		b.Forced = map[string]string{}
		for k, val := range v.Forced {
			b.Forced[k] = val
		}
	}
	if snap := v.snap; snap != nil && snap.hasVersion {
		ver := snap.version
		b.PayloadVersion = &ver
	}
	return b
}

// BootstrapScript returns the <script> element for the page: it merges
// Bootstrap() into self.__hxf, so a configuration the page already has is
// kept. The JSON is escaped for HTML (<, >, & and U+2028/2029).
func (v *Visitor) BootstrapScript() template.HTML {
	raw, err := json.Marshal(v.Bootstrap())
	if err != nil {
		raw = []byte(`{}`) // unmarshalable attributes: hand off nothing rather than break the page
	}
	return template.HTML(`<script>self.__hxf=Object.assign(self.__hxf||{},` + string(raw) + `);</script>`)
}

type visitorKey struct{}

// Middleware computes the Visitor before the handler (setting its cookies on
// the response) and stores it in the request context; see VisitorFrom. The
// visitor has no extra attributes; call Client.Visitor directly for those.
func Middleware(c *Client) func(http.Handler) http.Handler {
	return func(next http.Handler) http.Handler {
		return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if v, err := c.Visitor(w, r, nil); err == nil {
				r = r.WithContext(context.WithValue(r.Context(), visitorKey{}, v))
			}
			next.ServeHTTP(w, r)
		})
	}
}

// VisitorFrom returns the Visitor the middleware stored in ctx.
func VisitorFrom(ctx context.Context) (*Visitor, bool) {
	v, ok := ctx.Value(visitorKey{}).(*Visitor)
	return v, ok
}

// isUUIDv7 reports whether s is a canonical lower-case UUID of version 7,
// variant 10xx (the form the edge and the SDKs issue; the Node SDK checks the same).
func isUUIDv7(s string) bool {
	u, err := uuid.Parse(s)
	return err == nil && len(s) == 36 && s == strings.ToLower(s) && u.Version() == 7 && u.Variant() == uuid.RFC4122
}
