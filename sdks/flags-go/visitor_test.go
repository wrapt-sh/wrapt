package flags

import (
	"net/http"
	"net/http/httptest"
	"net/url"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
	analytics "github.com/wrapt-sh/analytics-go"
)

const goodID = "018f2b6c-0000-7000-8000-000000000004"

// visitorSetup returns a client with a verified policy (full by default,
// DE consent_required, FR exempt_measurement), the experiment payload and an
// analytics receiver that must stay free of exposures.
func visitorSetup(t *testing.T, mod func(*Config)) (*Client, *receiver, *analytics.Client) {
	t.Helper()
	now := time.Now()
	s := newSigner(t, "k1")
	f := newFakePolicy(t, s.policy(t, now.Add(24*time.Hour), "full", obj{"DE": "consent_required", "FR": "exempt_measurement"}))
	r := newReceiver(t)
	a := newAnalytics(t, r)
	cfg := Config{APIHost: f.srv.URL, PolicyKeys: map[string]string{s.kid: s.pub}, Analytics: a,
		HTTPClient: &http.Client{Timeout: time.Second}, Environment: "staging",
		BrowserFlagsHost: "https://flags.example/flags/v1"}
	if mod != nil {
		mod(&cfg)
	}
	c := newClient(t, cfg, onePayload("visitor", "visitor_id", nil))
	return c, r, a
}

func request(target string, country string, cookies map[string]string, headers map[string]string) *http.Request {
	req := httptest.NewRequest("GET", target, nil)
	if country != "" {
		req.Header.Set("CloudFront-Viewer-Country", country)
	}
	for k, v := range cookies {
		req.AddCookie(&http.Cookie{Name: k, Value: v})
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	return req
}

func consent(analyticsValue string) map[string]string {
	return map[string]string{"_hx_consent": url.QueryEscape("a=" + analyticsValue + ";v=1")}
}

func setCookies(rec *httptest.ResponseRecorder) []string { return rec.Header().Values("Set-Cookie") }

func cookieNamed(rec *httptest.ResponseRecorder, name string) *http.Cookie {
	for _, ck := range (&http.Response{Header: rec.Header()}).Cookies() {
		if ck.Name == name {
			return ck
		}
	}
	return nil
}

func merge(ms ...map[string]string) map[string]string {
	out := map[string]string{}
	for _, m := range ms {
		for k, v := range m {
			out[k] = v
		}
	}
	return out
}

func TestVisitorIssueMatrix(t *testing.T) {
	cases := []struct {
		name        string
		country     string
		cookies     map[string]string
		wantEnroll  bool
		wantIssued  bool
		wantID      string // "" = any new v7 when issued
		overridePol bool
	}{
		{"full, no cookie: issued", "US", nil, true, true, "", false},
		{"consent_required without a decision: nothing", "DE", nil, false, false, "", false},
		{"consent_required with a=1: issued", "DE", consent("1"), true, true, "", false},
		{"consent_required with a=0: nothing", "DE", consent("0"), false, false, "", false},
		{"full with a=0: not enrolled", "US", consent("0"), false, false, "", false},
		{"exempt_measurement without a decision: nothing", "FR", nil, false, false, "", false},
		{"existing valid id is reused without Set-Cookie", "US", map[string]string{"_hx_id": goodID}, true, false, goodID, false},
		{"invalid id is replaced", "US", map[string]string{"_hx_id": "not-a-uuid"}, true, true, "", false},
		{"a v4 uuid is not a visitor id", "US", map[string]string{"_hx_id": "6ba7b810-9dad-41d1-80b4-00c04fd430c8"}, true, true, "", false},
		{"an upper-case id is replaced, as in Node", "US", map[string]string{"_hx_id": strings.ToUpper(goodID)}, true, true, "", false},
		{"id ignored when not allowed", "DE", map[string]string{"_hx_id": goodID}, false, false, "", false},
		{"id ignored after a denial", "US", merge(consent("0"), map[string]string{"_hx_id": goodID}), false, false, "", false},
		{"missing country header: the strictest mode, nothing", "", nil, false, false, "", false},
		{"missing country header with a=1: issued", "", consent("1"), true, true, "", false},
		{"unknown country: the strictest mode, nothing", "ZZ", nil, false, false, "", false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			c, r, a := visitorSetup(t, nil)
			rec := httptest.NewRecorder()
			v, err := c.Visitor(rec, request("/pricing", tc.country, tc.cookies, nil), nil)
			if err != nil {
				t.Fatal(err)
			}
			if v.Enrolled != tc.wantEnroll {
				t.Fatalf("enrolled %v", v.Enrolled)
			}
			ck := cookieNamed(rec, "_hx_id")
			if (ck != nil) != tc.wantIssued {
				t.Fatalf("Set-Cookie %v, issued want %v", setCookies(rec), tc.wantIssued)
			}
			if tc.wantIssued {
				if !isUUIDv7(ck.Value) || v.VisitorID != ck.Value {
					t.Fatalf("issued id %q, visitor id %q", ck.Value, v.VisitorID)
				}
				raw := setCookies(rec)[0]
				for _, want := range []string{"Path=/", "Max-Age=33696000", "SameSite=Lax", "Secure"} {
					if !strings.Contains(raw, want) {
						t.Errorf("%q misses %s", raw, want)
					}
				}
				if strings.Contains(raw, "Domain=") || strings.Contains(raw, "HttpOnly") {
					t.Errorf("unexpected attributes: %q", raw)
				}
			}
			if tc.wantID != "" && v.VisitorID != tc.wantID {
				t.Fatalf("visitor id %q, want %q", v.VisitorID, tc.wantID)
			}
			if !tc.wantEnroll && v.VisitorID != "" {
				t.Fatalf("visitor id %q although not allowed", v.VisitorID)
			}
			variant, ok := v.Evaluator.GetVariant("AB-1")
			if ok != tc.wantEnroll {
				t.Fatalf("variant %q ok=%v", variant, ok)
			}
			if !tc.wantEnroll && (v.Evaluator.IsOn("new-pricing") || len(v.Evaluator.Assigned()) != 0) {
				t.Fatal("a visitor without an id sees defaults")
			}
			if tc.wantEnroll && len(v.Evaluator.Assigned()) != 1 {
				t.Fatalf("assigned %v", v.Evaluator.Assigned())
			}
			if n := len(flush(t, a, r)); n != 0 || c.Stats().Exposures != 0 {
				t.Fatalf("%d exposures from a visitor evaluator", n)
			}
		})
	}
}

func TestVisitorPolicyFailureFailsClosed(t *testing.T) {
	c, _, _ := visitorSetup(t, func(cfg *Config) { cfg.APIHost = ""; cfg.PolicyKeys = nil })
	rec := httptest.NewRecorder()
	v, _ := c.Visitor(rec, request("/", "US", nil, nil), nil)
	if v.Enrolled || cookieNamed(rec, "_hx_id") != nil || v.Mode != analytics.ConsentRequired {
		t.Fatalf("no valid policy must be consent_required: %+v %v", v, setCookies(rec))
	}
	rec = httptest.NewRecorder()
	v, _ = c.Visitor(rec, request("/", "US", consent("1"), nil), nil)
	if !v.Enrolled || cookieNamed(rec, "_hx_id") == nil {
		t.Fatal("a=1 still issues under fail closed")
	}
}

func TestVisitorCookieDomainAndInsecureForTests(t *testing.T) {
	c, _, _ := visitorSetup(t, func(cfg *Config) { cfg.CookieDomain = "shop.example"; cfg.InsecureCookies = true })
	rec := httptest.NewRecorder()
	_, _ = c.Visitor(rec, request("/", "US", nil, nil), nil)
	raw := setCookies(rec)[0]
	if !strings.Contains(raw, "Domain=shop.example") || strings.Contains(raw, "Secure") {
		t.Fatal(raw)
	}
	if _, err := New(t.Context(), Config{ClientKey: "k", FlagsHost: "https://flags.example", CookieDomain: "a;b"}); err == nil {
		t.Fatal("a bad cookie domain must be rejected")
	}
}

func TestVisitorCustomCountryHeader(t *testing.T) {
	c, _, _ := visitorSetup(t, func(cfg *Config) { cfg.CountryHeader = "X-Country" })
	req := httptest.NewRequest("GET", "/", nil)
	req.Header.Set("X-Country", "DE")
	req.Header.Set("CloudFront-Viewer-Country", "US")
	v, _ := c.Visitor(httptest.NewRecorder(), req, nil)
	if v.Enrolled || v.Country != "DE" {
		t.Fatalf("%+v", v)
	}
}

func TestVisitorCountryIsTheOneTheModeCameFrom(t *testing.T) {
	c, _, _ := visitorSetup(t, nil)
	for _, tc := range []struct {
		values  []string
		country string
		mode    analytics.Mode
	}{
		{[]string{" fr "}, "FR", analytics.ExemptMeasurement},
		{[]string{"US"}, "US", analytics.Full},
		{nil, "", analytics.ConsentRequired},
		{[]string{"T1"}, "", analytics.ConsentRequired},
		{[]string{"XX"}, "", analytics.ConsentRequired},
		{[]string{"US", "US"}, "", analytics.ConsentRequired}, // repeated: names no country, as in Node
	} {
		req := httptest.NewRequest("GET", "/", nil)
		for _, value := range tc.values {
			req.Header.Add("CloudFront-Viewer-Country", value)
		}
		v, _ := c.Visitor(httptest.NewRecorder(), req, nil)
		if v.Country != tc.country || v.Mode != tc.mode {
			t.Errorf("%q: %q %s, want %q %s", tc.values, v.Country, v.Mode, tc.country, tc.mode)
		}
	}
}

func TestVisitorQAForcing(t *testing.T) {
	c, _, _ := visitorSetup(t, nil)
	run := func(c *Client, target string, cookies, headers map[string]string) (*Visitor, *httptest.ResponseRecorder) {
		rec := httptest.NewRecorder()
		v, err := c.Visitor(rec, request(target, "US", merge(cookies, map[string]string{"_hx_id": goodID}), headers), nil)
		if err != nil {
			t.Fatal(err)
		}
		return v, rec
	}

	// query parameter: forces, sets the cookie, lands in the bootstrap
	v, rec := run(c, "/?hx_force=AB-1:B", nil, nil)
	ck := cookieNamed(rec, "_hx_force")
	if ck == nil || ck.Value != "AB-1:B" || ck.MaxAge != 86400 || ck.Path != "/" || ck.SameSite != http.SameSiteLaxMode {
		t.Fatalf("force cookie %v", setCookies(rec))
	}
	if strings.Contains(setCookies(rec)[0], "\"") {
		t.Fatalf("the force cookie must not be quoted: %v", setCookies(rec))
	}
	if variant, _ := v.Evaluator.GetVariant("AB-1"); variant != "B" || !v.Evaluator.IsOn("new-pricing") {
		t.Fatalf("forced variant %q", variant)
	}
	if !reflect.DeepEqual(v.Bootstrap().Forced, map[string]string{"AB-1": "B"}) {
		t.Fatalf("bootstrap forced %v", v.Bootstrap().Forced)
	}

	// multiple, encoded in the query
	v, rec = run(c, "/?hx_force="+url.QueryEscape("AB-1:A,AB-2:B"), nil, nil)
	if ck := cookieNamed(rec, "_hx_force"); ck == nil || ck.Value != `"AB-1:A,AB-2:B"` && ck.Value != "AB-1:A,AB-2:B" {
		t.Fatalf("cookie %v", setCookies(rec))
	}
	if !strings.Contains(setCookies(rec)[0], "_hx_force=AB-1:A,AB-2:B;") {
		t.Fatalf("raw cookie %v", setCookies(rec))
	}
	if len(v.Forced) != 2 {
		t.Fatalf("forced %v", v.Forced)
	}

	// the cookie alone forces too (no Set-Cookie), encoded or not
	for _, val := range []string{"AB-1:B", url.QueryEscape("AB-1:B")} {
		v, rec = run(c, "/", map[string]string{"_hx_force": val}, nil)
		if cookieNamed(rec, "_hx_force") != nil || v.Forced["AB-1"] != "B" {
			t.Fatalf("cookie %q: forced %v, set %v", val, v.Forced, setCookies(rec))
		}
	}

	// an empty value clears the cookie and ignores the old one
	v, rec = run(c, "/?hx_force=", map[string]string{"_hx_force": "AB-1:B"}, nil)
	ck = cookieNamed(rec, "_hx_force")
	if ck == nil || ck.Value != "" || ck.MaxAge >= 0 || len(v.Forced) != 0 {
		t.Fatalf("clear: %v forced %v", setCookies(rec), v.Forced)
	}
	if b := v.Bootstrap(); b.Forced != nil {
		t.Fatal("forced is omitted when empty")
	}

	// garbage is ignored and sets no cookie
	v, rec = run(c, "/?hx_force="+url.QueryEscape("x;y,a b:c,:,AB-1"), nil, nil)
	if cookieNamed(rec, "_hx_force") != nil || len(v.Forced) != 0 {
		t.Fatalf("garbage: %v %v", setCookies(rec), v.Forced)
	}

	// the header works outside prod, lands in forced, and sets no cookie
	v, rec = run(c, "/", nil, map[string]string{"X-Hx-Force": "AB-1:B"})
	if v.Forced["AB-1"] != "B" || cookieNamed(rec, "_hx_force") != nil {
		t.Fatalf("header: %v %v", v.Forced, setCookies(rec))
	}
	if !reflect.DeepEqual(v.Bootstrap().Forced, map[string]string{"AB-1": "B"}) {
		t.Fatal("header overrides go into the bootstrap")
	}
}

func TestVisitorForceHeaderIgnoredInProduction(t *testing.T) {
	for _, env := range []string{"prod", "production", "PROD", "Production"} {
		c, _, _ := visitorSetup(t, func(cfg *Config) { cfg.Environment = env })
		rec := httptest.NewRecorder()
		v, _ := c.Visitor(rec, request("/", "US", nil, map[string]string{"X-Hx-Force": "AB-1:B"}), nil)
		if len(v.Forced) != 0 || v.Bootstrap().Forced != nil {
			t.Fatalf("%s: header honoured: %v", env, v.Forced)
		}
		// the query and the cookie stay available to QA in production
		v, _ = c.Visitor(httptest.NewRecorder(), request("/?hx_force=AB-1:B", "US", nil, nil), nil)
		if v.Forced["AB-1"] != "B" {
			t.Fatalf("%s: query forcing lost", env)
		}
	}
}

func TestBootstrapFieldsAndNullVersion(t *testing.T) {
	c, _, _ := visitorSetup(t, nil)
	v, _ := c.Visitor(httptest.NewRecorder(), request("/", "US", nil, nil), Attributes{"country": "FR", "plan": "pro"})
	v.Evaluator.Track("AB-1")
	b := v.Bootstrap()
	if b.ClientKey != "sdk-example" || b.FlagsHost != "https://flags.example/flags/v1" || b.Source != "server" {
		t.Fatalf("%+v", b)
	}
	if b.PayloadVersion == nil || *b.PayloadVersion != "17" {
		t.Fatalf("version %v", b.PayloadVersion)
	}
	if !reflect.DeepEqual(b.Attributes, map[string]any{"country": "FR", "plan": "pro"}) {
		t.Fatalf("attributes %v", b.Attributes)
	}
	if len(b.Assigned) != 1 || (b.Assigned["AB-1"] != "A" && b.Assigned["AB-1"] != "B") {
		t.Fatalf("assigned %v", b.Assigned)
	}

	// flags_host defaults to FlagsHost
	c2, _, _ := visitorSetup(t, func(cfg *Config) { cfg.BrowserFlagsHost = "" })
	v2, _ := c2.Visitor(httptest.NewRecorder(), request("/", "US", nil, nil), nil)
	if v2.Bootstrap().FlagsHost != "https://flags.example/flags/v1" {
		t.Fatalf("flags host %q", v2.Bootstrap().FlagsHost)
	}

	// no payload: payload_version is JSON null, assigned is empty, defaults are served
	c3, _, _ := visitorSetup(t, nil)
	c3.snap.Store(nil)
	v3, _ := c3.Visitor(httptest.NewRecorder(), request("/", "US", nil, nil), nil)
	if v3.Evaluator.IsOn("new-pricing") {
		t.Fatal("defaults without a payload")
	}
	script := string(v3.BootstrapScript())
	if !strings.Contains(script, `"payload_version":null`) || !strings.Contains(script, `"assigned":{}`) {
		t.Fatal(script)
	}
}

func TestBootstrapScriptEscapesAndMerges(t *testing.T) {
	c, _, _ := visitorSetup(t, nil)
	evil := "</script><script>alert(1)</script> &     <!--"
	v, _ := c.Visitor(httptest.NewRecorder(), request("/", "US", nil, nil), Attributes{"q": evil})
	s := string(v.BootstrapScript())
	if !strings.HasPrefix(s, "<script>self.__hxf=Object.assign(self.__hxf||{},{") || !strings.HasSuffix(s, "});</script>") {
		t.Fatal(s)
	}
	inner := strings.TrimSuffix(strings.TrimPrefix(s, "<script>"), "</script>")
	for _, bad := range []string{"<", ">", "&", " ", " "} {
		if strings.Contains(inner, bad) {
			t.Errorf("unescaped %q in %s", bad, inner)
		}
	}
	for _, want := range []string{"\\u003c", "\\u003e", "\\u0026", "\\u2028", "\\u2029"} {
		if !strings.Contains(inner, want) {
			t.Errorf("missing %q in %q", want, inner)
		}
	}
	if strings.Count(s, "</script>") != 1 {
		t.Fatal("only the closing tag may appear")
	}
}

func TestMiddlewareStoresVisitorAndSetsCookies(t *testing.T) {
	c, _, _ := visitorSetup(t, nil)
	var got *Visitor
	h := Middleware(c)(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		v, ok := VisitorFrom(r.Context())
		if !ok {
			t.Fatal("no visitor in the context")
		}
		got = v
		if _, ok := v.Evaluator.GetVariant("AB-1"); !ok {
			t.Fatal("not enrolled")
		}
		_, _ = w.Write([]byte(v.BootstrapScript()))
	}))
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, request("/", "US", nil, nil))
	ck := cookieNamed(rec, "_hx_id")
	if ck == nil || got == nil || got.VisitorID != ck.Value {
		t.Fatalf("cookies %v", setCookies(rec))
	}
	if _, err := uuid.Parse(got.VisitorID); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(rec.Body.String(), `"assigned":{"AB-1"`) {
		t.Fatal(rec.Body.String())
	}
	if _, ok := VisitorFrom(httptest.NewRequest("GET", "/", nil).Context()); ok {
		t.Fatal("no visitor without the middleware")
	}
}

func reservedAttrs() Attributes {
	return Attributes{"visitor_id": "caller-visitor", "user_id": "caller-user", "account_id": "caller-account", "plan": "pro"}
}

func TestVisitorReservedAttributesDeniedRequest(t *testing.T) {
	c, r, a := visitorSetup(t, nil)
	rec := httptest.NewRecorder()
	v, err := c.Visitor(rec, request("/", "DE", nil, nil), reservedAttrs())
	if err != nil {
		t.Fatal(err)
	}
	if v.Enrolled {
		t.Fatal("DE without consent must not enroll")
	}
	if got, ok := v.Evaluator.GetVariant("AB-1"); ok {
		t.Fatalf("caller visitor_id enrolled a denied request: variant %q", got)
	}
	if v.Evaluator.IsOn("new-pricing") {
		t.Fatal("denied request must get the default")
	}
	b := v.Bootstrap()
	if len(b.Assigned) != 0 {
		t.Fatalf("assigned %v", b.Assigned)
	}
	if !reflect.DeepEqual(b.Attributes, map[string]any{"plan": "pro"}) {
		t.Fatalf("bootstrap attributes %v", b.Attributes)
	}
	if s := string(v.BootstrapScript()); strings.Contains(s, "caller-") {
		t.Fatal(s)
	}
	if n := len(flush(t, a, r)); n != 0 {
		t.Fatalf("%d exposures", n)
	}
}

func TestVisitorReservedAttributesAllowedRequest(t *testing.T) {
	c, _, _ := visitorSetup(t, nil)
	want, _ := c.newEval(Identity{AnonymousID: goodID}, nil, false, "server", nil).GetVariant("AB-1")
	// a caller visitor_id that would land in the other arm
	callerID := ""
	for i := 0; i < 1000 && callerID == ""; i++ {
		id := "caller-visitor-" + itoa(i)
		if got, _ := c.newEval(Identity{AnonymousID: id}, nil, false, "server", nil).GetVariant("AB-1"); got != want {
			callerID = id
		}
	}
	if callerID == "" {
		t.Fatal("no differing caller id")
	}
	attrs := reservedAttrs()
	attrs["visitor_id"] = callerID
	v, err := c.Visitor(httptest.NewRecorder(), request("/", "US", map[string]string{"_hx_id": goodID}, nil), attrs)
	if err != nil {
		t.Fatal(err)
	}
	if got, _ := v.Evaluator.GetVariant("AB-1"); got != want {
		t.Fatalf("evaluator used the caller's visitor_id: got %q want %q", got, want)
	}
	if !reflect.DeepEqual(v.Bootstrap().Attributes, map[string]any{"plan": "pro"}) {
		t.Fatalf("bootstrap attributes %v", v.Bootstrap().Attributes)
	}
	if v.attrs["user_id"] != nil || v.attrs["account_id"] != nil || v.attrs["visitor_id"] != nil {
		t.Fatalf("reserved ids kept: %v", v.attrs)
	}
}

func payloadV2(t *testing.T) []byte {
	t.Helper()
	raw := payload(obj{}, obj{})
	return []byte(strings.Replace(string(raw), `"payload_version":"17"`, `"payload_version":"18"`, 1))
}

func TestVisitorPinsOnePayloadSnapshot(t *testing.T) {
	c, _, _ := visitorSetup(t, nil)
	v, _ := c.Visitor(httptest.NewRecorder(), request("/", "US", nil, nil), nil)
	before, ok := v.Evaluator.GetVariant("AB-1")
	if !ok {
		t.Fatal("v1 must enroll")
	}
	if err := c.setPayload(payloadV2(t)); err != nil {
		t.Fatal(err)
	}
	if got, ok := v.Evaluator.GetVariant("AB-1"); !ok || got != before {
		t.Fatalf("evaluator followed the refresh: %q %v", got, ok)
	}
	b := v.Bootstrap()
	if b.PayloadVersion == nil || *b.PayloadVersion != "17" {
		t.Fatalf("payload_version %v", b.PayloadVersion)
	}
	if b.Assigned["AB-1"] != before {
		t.Fatalf("assigned %v", b.Assigned)
	}
}

func TestVisitorCreatedBeforePayloadKeepsDefaults(t *testing.T) {
	c, _, _ := visitorSetup(t, nil)
	c.snap.Store(nil)
	v, _ := c.Visitor(httptest.NewRecorder(), request("/", "US", nil, nil), nil)
	if err := c.setPayload(onePayload("visitor", "visitor_id", nil)); err != nil {
		t.Fatal(err)
	}
	if _, ok := v.Evaluator.GetVariant("AB-1"); ok || v.Evaluator.IsOn("new-pricing") {
		t.Fatal("a payload that arrived mid-render must not be served")
	}
	b := v.Bootstrap()
	if b.PayloadVersion != nil || len(b.Assigned) != 0 {
		t.Fatalf("version %v assigned %v", b.PayloadVersion, b.Assigned)
	}
	if !strings.Contains(string(v.BootstrapScript()), `"payload_version":null`) {
		t.Fatal("handoff must be null")
	}
}

func TestBootstrapEnrolledFlag(t *testing.T) {
	c, _, _ := visitorSetup(t, nil)
	yes, _ := c.Visitor(httptest.NewRecorder(), request("/", "US", nil, nil), nil)
	no, _ := c.Visitor(httptest.NewRecorder(), request("/", "DE", nil, nil), nil)
	if !yes.Bootstrap().Enrolled || no.Bootstrap().Enrolled {
		t.Fatalf("enrolled %v %v", yes.Bootstrap().Enrolled, no.Bootstrap().Enrolled)
	}
	if s := string(yes.BootstrapScript()); !strings.Contains(s, `"assigned":{},"enrolled":true,"source":"server"`) {
		t.Fatal(s)
	}
	if s := string(no.BootstrapScript()); !strings.Contains(s, `"assigned":{},"enrolled":false,"source":"server"`) {
		t.Fatal(s)
	}
}
