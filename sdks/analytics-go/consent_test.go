package analytics

import "testing"

func b(v bool) *bool { return &v }

func TestMaySend(t *testing.T) {
	cases := []struct {
		mode   Mode
		choice Choice
		want   bool
	}{
		{ConsentRequired, Choice{}, false},
		{ConsentRequired, Choice{Analytics: b(true)}, true},
		{ConsentRequired, Choice{Analytics: b(false)}, false},
		{ExemptMeasurement, Choice{}, true},
		{ExemptMeasurement, Choice{Analytics: b(true)}, true},
		{ExemptMeasurement, Choice{Analytics: b(false)}, false},
		{Full, Choice{}, true},
		{Full, Choice{Analytics: b(true)}, true},
		{Full, Choice{Analytics: b(false)}, false},
	}
	for _, c := range cases {
		if got := MaySend(c.mode, c.choice); got != c.want {
			t.Errorf("MaySend(%s, %+v) = %v, want %v", c.mode, c.choice, got, c.want)
		}
	}
}

func TestMayUseDeviceAndIssuerRule(t *testing.T) {
	cases := []struct {
		mode   Mode
		choice Choice
		want   bool
	}{
		{ConsentRequired, Choice{}, false},
		{ConsentRequired, Choice{Analytics: b(true)}, true},
		{ConsentRequired, Choice{Analytics: b(false)}, false},
		{ExemptMeasurement, Choice{}, false},
		{ExemptMeasurement, Choice{Analytics: b(true)}, true},
		{ExemptMeasurement, Choice{Analytics: b(false)}, false},
		{Full, Choice{}, true},
		{Full, Choice{Analytics: b(true)}, true},
		{Full, Choice{Analytics: b(false)}, false},
	}
	for _, c := range cases {
		if got := MayUseDevice(c.mode, c.choice); got != c.want {
			t.Errorf("MayUseDevice(%s, %+v) = %v, want %v", c.mode, c.choice, got, c.want)
		}
		if got := MayIssueVisitorID(c.mode, c.choice); got != c.want {
			t.Errorf("MayIssueVisitorID(%s, %+v) = %v, want %v", c.mode, c.choice, got, c.want)
		}
	}
}

func TestWireConsent(t *testing.T) {
	cases := []struct {
		name   string
		mode   Mode
		choice Choice
		gpc    bool
		want   Consent
	}{
		{"full undecided", Full, Choice{}, false, Consent{"not_required", "unknown", "unknown", "unknown", ""}},
		{"exempt undecided", ExemptMeasurement, Choice{}, false, Consent{"exempt", "unknown", "unknown", "unknown", ""}},
		{"required undecided", ConsentRequired, Choice{}, false, Consent{"unknown", "unknown", "unknown", "unknown", ""}},
		{"granted", ConsentRequired, Choice{Analytics: b(true), AdStorage: b(true), AdUserData: b(false)}, false,
			Consent{"granted", "granted", "denied", "unknown", ""}},
		{"denied", Full, Choice{Analytics: b(false)}, false, Consent{"denied", "unknown", "unknown", "unknown", ""}},
		{"gpc forces ad signals denied", ConsentRequired, Choice{Analytics: b(true), AdStorage: b(true), AdUserData: b(true), AdPersonalization: b(true)}, true,
			Consent{"granted", "denied", "denied", "denied", ""}},
		{"gpc undecided", Full, Choice{}, true, Consent{"not_required", "denied", "denied", "denied", ""}},
	}
	for _, c := range cases {
		if got := WireConsent(c.mode, c.choice, c.gpc); got != c.want {
			t.Errorf("%s: got %+v want %+v", c.name, got, c.want)
		}
	}
}

func TestConsentCookieRoundTrip(t *testing.T) {
	enc := EncodeConsentCookie(Choice{Analytics: b(true), AdStorage: b(false), AdUserData: b(false), AdPersonalization: b(false)}, 7)
	if enc != "a=1;as=0;aud=0;ap=0;v=7" {
		t.Fatalf("encoded %q", enc)
	}
	ch, v, ok := DecodeConsentCookie(enc)
	if !ok || v != 7 || ch.Analytics == nil || !*ch.Analytics || ch.AdStorage == nil || *ch.AdStorage {
		t.Fatalf("decoded %+v v=%d ok=%v", ch, v, ok)
	}
	// Partially decided choices keep only their decided keys.
	if got := EncodeConsentCookie(Choice{Analytics: b(false)}, 3); got != "a=0;v=3" {
		t.Fatalf("encoded %q", got)
	}
	ch, _, ok = DecodeConsentCookie("a=0;v=3")
	if !ok || *ch.Analytics || ch.AdStorage != nil {
		t.Fatalf("decoded %+v", ch)
	}
}

func TestConsentCookieAdOnlyRoundTrip(t *testing.T) {
	enc := EncodeConsentCookie(Choice{AdUserData: b(true)}, 4)
	if enc != "aud=1;v=4" {
		t.Fatalf("encoded %q", enc)
	}
	ch, v, ok := DecodeConsentCookie(enc)
	if !ok || v != 4 || ch.Analytics != nil || ch.AdUserData == nil || !*ch.AdUserData {
		t.Fatalf("decoded %+v v=%d ok=%v", ch, v, ok)
	}
	ch, v, ok = DecodeConsentCookie(EncodeConsentCookie(Choice{AdStorage: b(false), AdPersonalization: b(true)}, 9))
	if !ok || v != 9 || ch.Analytics != nil || ch.AdStorage == nil || *ch.AdStorage || ch.AdPersonalization == nil || !*ch.AdPersonalization {
		t.Fatalf("decoded %+v v=%d ok=%v", ch, v, ok)
	}
}

func TestConsentCookieMalformedIsNoDecision(t *testing.T) {
	for _, s := range []string{"", "garbage", "a=2;v=1", "a=1", "a=1;v=x", "a=1;v=-1", "as=1", "v=1", "a=1;as=9;v=1", "a;v=1", "=;;"} {
		if _, _, ok := DecodeConsentCookie(s); ok {
			t.Errorf("%q must decode as no decision", s)
		}
	}
}
