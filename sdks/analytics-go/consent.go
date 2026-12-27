package analytics

import (
	"strconv"
	"strings"
)

// Go mirror of the consent model in @wrapt/analytics-core (ADR-0068, plan D3).
// Parity with the TypeScript core is enforced by the shared conformance
// vectors, not by shared code.

// Mode is a collection mode of the visitor's region.
type Mode string

const (
	ConsentRequired   Mode = "consent_required"
	ExemptMeasurement Mode = "exempt_measurement"
	Full              Mode = "full"
)

// Choice is a visitor's decision; a nil field means "not decided".
type Choice struct {
	Analytics         *bool
	AdStorage         *bool
	AdUserData        *bool
	AdPersonalization *bool
}

// Consent is the wire form carried in context.consent (ADR-0061 enums). Values
// are "granted", "denied", "unknown", plus "not_required" and "exempt" for
// analytics. Basis is "form" when the grant covers one form submission only.
type Consent struct {
	Analytics         string `json:"analytics,omitempty"`
	AdStorage         string `json:"ad_storage,omitempty"`
	AdUserData        string `json:"ad_user_data,omitempty"`
	AdPersonalization string `json:"ad_personalization,omitempty"`
	Basis             string `json:"basis,omitempty"`
}

// MaySend reports whether analytics events may be sent.
func MaySend(mode Mode, c Choice) bool {
	switch mode {
	case ConsentRequired:
		return c.Analytics != nil && *c.Analytics
	default: // exempt_measurement (cookieless before a decision, nothing after denial) and full
		return c.Analytics == nil || *c.Analytics
	}
}

// MayUseDevice is the issuer rule: cookies other than the consent mirror,
// local storage and adopting a linked id are allowed only after an analytics
// grant, or in full mode without a denial.
func MayUseDevice(mode Mode, c Choice) bool {
	if c.Analytics != nil {
		return *c.Analytics
	}
	return mode == Full
}

// MayIssueVisitorID applies the issuer rule to the decoded _hx_consent mirror
// (ADR-0068 rule 3); a visitor id may be issued only when it allows device use.
func MayIssueVisitorID(mode Mode, mirror Choice) bool { return MayUseDevice(mode, mirror) }

func wire(v *bool, gpc bool) string {
	if gpc {
		return "denied"
	}
	if v == nil {
		return "unknown"
	}
	if *v {
		return "granted"
	}
	return "denied"
}

// WireConsent converts a choice to the context.consent wire values. Ad signals
// are "denied" whenever Global Privacy Control is on (WEB-FR-15).
func WireConsent(mode Mode, c Choice, gpc bool) Consent {
	out := Consent{
		AdStorage:         wire(c.AdStorage, gpc),
		AdUserData:        wire(c.AdUserData, gpc),
		AdPersonalization: wire(c.AdPersonalization, gpc),
	}
	switch {
	case c.Analytics != nil && *c.Analytics:
		out.Analytics = "granted"
	case c.Analytics != nil:
		out.Analytics = "denied"
	case mode == Full:
		out.Analytics = "not_required"
	case mode == ExemptMeasurement:
		out.Analytics = "exempt"
	default:
		out.Analytics = "unknown"
	}
	return out
}

// ConsentCookie is the name of the first-party consent mirror cookie.
const ConsentCookie = "_hx_consent"

// IDCookie is the visitor id cookie, issued by the edge only.
const IDCookie = "_hx_id"

func bit(v *bool) string {
	if *v {
		return "1"
	}
	return "0"
}

// EncodeConsentCookie writes the _hx_consent value `a=1;as=0;aud=0;ap=0;v=<n>`
// for the decided keys of c.
func EncodeConsentCookie(c Choice, version int) string {
	var parts []string
	for _, f := range []struct {
		key string
		v   *bool
	}{{"a", c.Analytics}, {"as", c.AdStorage}, {"aud", c.AdUserData}, {"ap", c.AdPersonalization}} {
		if f.v != nil {
			parts = append(parts, f.key+"="+bit(f.v))
		}
	}
	parts = append(parts, "v="+strconv.Itoa(version))
	return strings.Join(parts, ";")
}

// DecodeConsentCookie parses a _hx_consent value. Anything malformed, or
// without a decided key or a version, is "no decision" (ok == false). A cookie
// with only ad signals is valid; Analytics stays nil (undecided).
func DecodeConsentCookie(s string) (c Choice, version int, ok bool) {
	var haveV, decided bool
	for _, part := range strings.Split(s, ";") {
		k, v, found := strings.Cut(strings.TrimSpace(part), "=")
		if !found {
			return Choice{}, 0, false
		}
		switch k {
		case "v":
			n, err := strconv.Atoi(v)
			if err != nil || n < 0 {
				return Choice{}, 0, false
			}
			version, haveV = n, true
		case "a", "as", "aud", "ap":
			if v != "0" && v != "1" {
				return Choice{}, 0, false
			}
			decided = true
			val := v == "1"
			switch k {
			case "a":
				c.Analytics = &val
			case "as":
				c.AdStorage = &val
			case "aud":
				c.AdUserData = &val
			case "ap":
				c.AdPersonalization = &val
			}
		}
	}
	if !decided || !haveV {
		return Choice{}, 0, false
	}
	return c, version, true
}
