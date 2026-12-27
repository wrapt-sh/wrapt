package flags

import (
	"reflect"
	"testing"
	"time"
)

func TestSetPayloadRejectsUnknownFormatAndKeepsLastGood(t *testing.T) {
	c := newClient(t, Config{}, onePayload("visitor", "visitor_id", nil))
	if c.PayloadVersion() != "17" {
		t.Fatalf("version %q", c.PayloadVersion())
	}
	for _, bad := range []string{
		`{"format":2,"features":{}}`, `{"features":{}}`, `not json`, `[]`, `{"format":1}`,
		`{"format":1,"features":{},"experiments":[]}`,
	} {
		if err := c.setPayload([]byte(bad)); err == nil {
			t.Errorf("accepted %s", bad)
		}
	}
	if got := c.Stats().PayloadErrors; got != 6 {
		t.Fatalf("payload errors %d", got)
	}
	if c.PayloadVersion() != "17" {
		t.Fatal("last good payload was lost")
	}
}

func TestSetPayloadDropsInvalidExperimentRules(t *testing.T) {
	good := expRule("AB-1", "visitor_id", nil)
	noEntry := expRule("AB-2", "visitor_id", nil)
	noMeta := expRule("AB-3", "visitor_id", obj{"meta": nil})
	shortMeta := expRule("AB-4", "visitor_id", obj{"meta": []any{obj{"key": "A"}}})
	emptyKey := expRule("AB-5", "visitor_id", obj{"meta": []any{obj{"key": "A"}, obj{"key": ""}}})
	v1 := expRule("AB-6", "visitor_id", obj{"hashVersion": 1})
	wrongAttr := expRule("AB-7", "user_id", nil)
	badEntry := expRule("AB-8", "visitor_id", nil)
	force := obj{"force": true}
	raw := payload(
		obj{"flag": obj{"defaultValue": "d", "rules": []any{force, good, noEntry, noMeta, shortMeta, emptyKey, v1, wrongAttr, badEntry}}},
		obj{
			"AB-1": entry("visitor", 1), "AB-3": entry("visitor", 1), "AB-4": entry("visitor", 1),
			"AB-5": entry("visitor", 1), "AB-6": entry("visitor", 1), "AB-7": entry("visitor", 1),
			"AB-8": obj{"id": "x", "unit_type": "planet", "phase": 1},
		},
	)
	c := newClient(t, Config{}, raw)
	if got := c.Stats().InvalidRules; got != 7 {
		t.Fatalf("invalid rules %d, want 7", got)
	}
	// the force rule (first) still applies; dropped rules do not exist
	ev := c.newEval(Identity{AnonymousID: "anon-1"}, nil, false, "server", nil)
	if got := ev.GetValue("flag", "fb"); got != true {
		t.Fatalf("force rule: %v", got)
	}
	for _, k := range []string{"AB-2", "AB-3", "AB-4", "AB-5", "AB-6", "AB-7", "AB-8", "AB-9"} {
		if _, ok := ev.GetVariant(k); ok {
			t.Errorf("%s must not be an experiment", k)
		}
	}
}

func TestDefaultsWithoutPayloadUnknownFlagAndNullValue(t *testing.T) {
	c := newClient(t, Config{}, nil)
	ev := c.Evaluator(Identity{UserID: "u1"}, nil)
	if ev.IsOn("x") || ev.GetValue("x", "fallback") != "fallback" {
		t.Fatal("no payload must give defaults")
	}
	if _, ok := ev.GetVariant("AB-1"); ok {
		t.Fatal("no payload, no variant")
	}
	raw := payload(obj{"nullflag": obj{"defaultValue": nil, "rules": []any{}}}, obj{})
	if err := c.setPayload(raw); err != nil {
		t.Fatal(err)
	}
	ev = c.Evaluator(Identity{UserID: "u1"}, nil)
	if ev.GetValue("nullflag", 7) != 7 || ev.GetValue("unknown", "z") != "z" || ev.IsOn("unknown") {
		t.Fatal("null value and unknown flag give the fallback")
	}
}

func TestGetVariantEnrolsOnlyTheAskedExperiment(t *testing.T) {
	c := newClient(t, Config{}, onePayload("visitor", "visitor_id", nil))
	a := idFor(t, c, "A", true)
	b := idFor(t, c, "B", true)
	if a == b {
		t.Fatal("ids must differ")
	}
	evA := c.newEval(Identity{AnonymousID: a}, nil, false, "server", nil)
	evB := c.newEval(Identity{AnonymousID: b}, nil, false, "server", nil)
	if v, ok := evA.GetVariant("AB-1"); !ok || v != "A" {
		t.Fatalf("A: %q %v", v, ok)
	}
	if v, ok := evB.GetVariant("AB-1"); !ok || v != "B" {
		t.Fatalf("B: %q %v", v, ok)
	}
	if got := evB.Assigned(); !reflect.DeepEqual(got, map[string]string{"AB-1": "B"}) {
		t.Fatalf("assigned %v", got)
	}
	if !evB.IsOn("new-pricing") || evA.IsOn("new-pricing") {
		t.Fatal("B is on, A is off")
	}
	if _, ok := evA.GetVariant("AB-404"); ok {
		t.Fatal("unknown experiment")
	}
}

func TestUnitAttributesFromIdentityCallerWinsAndASCIIRule(t *testing.T) {
	c := newClient(t, Config{}, onePayload("user", "user_id", nil))
	id := idFor(t, c, "B", false)
	// the caller's user_id wins over the identity's
	ev := c.newEval(Identity{UserID: "someone-else"}, Attributes{"user_id": id}, false, "server", nil)
	if v, ok := ev.GetVariant("AB-1"); !ok || v != "B" {
		t.Fatalf("caller attribute must win: %q %v", v, ok)
	}
	before := c.Stats()
	for _, bad := range []string{"", "café", "tab\there", "line\nbreak", "del\x7f"} {
		ev := c.newEval(Identity{UserID: bad}, nil, true, "server", nil)
		if _, ok := ev.GetVariant("AB-1"); ok {
			t.Errorf("%q enrolled", bad)
		}
	}
	after := c.Stats()
	if after.InvalidUnitID-before.InvalidUnitID != 4 { // "" is just missing
		t.Fatalf("invalid unit ids: %d", after.InvalidUnitID-before.InvalidUnitID)
	}
	if after.Exposures != before.Exposures {
		t.Fatal("no exposure for invalid ids")
	}
}

func TestMissingHashAttributeIsCounted(t *testing.T) {
	c := newClient(t, Config{}, onePayload("account", "account_id", nil))
	ev := c.newEval(Identity{UserID: "u1"}, nil, true, "server", nil)
	if ev.IsOn("new-pricing") {
		t.Fatal("not enrolled")
	}
	if got := c.Stats().MissingHashAttribute; got != 1 {
		t.Fatalf("missing hash attribute %d", got)
	}
	ev.GetValue("new-pricing", false)
	if got := c.Stats().MissingHashAttribute; got != 2 {
		t.Fatalf("missing hash attribute %d", got)
	}
	// flags without experiment rules do not count
	if err := c.setPayload(payload(obj{"plain": obj{"defaultValue": true}}, obj{})); err != nil {
		t.Fatal(err)
	}
	c.Evaluator(Identity{UserID: "u1"}, nil).IsOn("plain")
	if got := c.Stats().MissingHashAttribute; got != 2 {
		t.Fatalf("missing hash attribute %d", got)
	}
}

func TestExposureMappingAndDedupe(t *testing.T) {
	r := newReceiver(t)
	a := newAnalytics(t, r)
	now := time.Date(2026, 10, 27, 12, 0, 0, 0, time.UTC)
	clock := &now
	c := newClient(t, Config{Analytics: a, Now: func() time.Time { return *clock }}, onePayload("visitor", "visitor_id", nil))
	id := idFor(t, c, "B", true)

	ev := c.Evaluator(Identity{UserID: "u-1", AnonymousID: id}, nil)
	if !ev.IsOn("new-pricing") {
		t.Fatal("B is on")
	}
	ev.IsOn("new-pricing")
	ev.GetValue("new-pricing", false)
	_, _ = ev.GetVariant("AB-1")
	ev.Track("AB-1")
	// another evaluator for the same unit: de-duplicated across evaluators
	c.Evaluator(Identity{AnonymousID: id}, nil).IsOn("new-pricing")

	got := flush(t, a, r)
	if len(got) != 1 {
		t.Fatalf("%d exposures, want 1", len(got))
	}
	m := got[0]
	if m["userId"] != "u-1" || m["anonymousId"] != id {
		t.Fatalf("identity: %v %v", m["userId"], m["anonymousId"])
	}
	props := m["properties"].(map[string]any)
	want := map[string]any{
		"experiment_key": "AB-1", "experiment_id": "0190aaaa-0000-7000-8000-000000000001",
		"phase": float64(2), "variation_key": "B", "variation_index": float64(1),
		"unit_type": "visitor", "unit_id": id, "flag_key": "new-pricing", "hash_version": float64(2),
		"sdk": "flags-go", "sdk_version": Version, "source": "server",
	}
	if !reflect.DeepEqual(props, want) {
		t.Fatalf("properties\n got %v\nwant %v", props, want)
	}
	st := c.Stats()
	if st.Exposures != 1 || st.Deduped != 5 {
		t.Fatalf("stats %+v", st)
	}

	// after 24 h the key expires and the exposure is logged again
	*clock = clock.Add(24*time.Hour + time.Second)
	c.Evaluator(Identity{AnonymousID: id}, nil).IsOn("new-pricing")
	if n := len(flush(t, a, r)); n != 2 {
		t.Fatalf("%d exposures after the TTL, want 2", n)
	}
}

func TestDedupeIsBoundedLRU(t *testing.T) {
	now := time.Unix(1000, 0)
	d := newDedupe(3, time.Hour, func() time.Time { return now })
	for _, k := range []string{"a", "b", "c"} {
		if d.seen(k) {
			t.Fatalf("%s seen", k)
		}
	}
	if !d.seen("a") { // a is refreshed: b is now the oldest
		t.Fatal("a must be seen")
	}
	if d.seen("d") { // evicts b
		t.Fatal("d seen")
	}
	if d.seen("b") { // b was evicted: not seen (and evicts c)
		t.Fatal("b must have been evicted")
	}
	if !d.seen("a") || !d.seen("d") || !d.seen("b") {
		t.Fatal("a, d, b must be present")
	}
	if d.size() != 3 {
		t.Fatalf("size %d", d.size())
	}
	now = now.Add(2 * time.Hour)
	if d.seen("a") {
		t.Fatal("expired")
	}
	big := newDedupe(100000, 24*time.Hour, func() time.Time { return now })
	for i := 0; i < 100500; i++ {
		big.seen(itoa(i))
	}
	if big.size() != 100000 {
		t.Fatalf("size %d", big.size())
	}
}

func TestExposureWithoutIdentityOrAnalyticsIsDroppedAndCounted(t *testing.T) {
	r := newReceiver(t)
	a := newAnalytics(t, r)
	// account experiment, enrolled by a caller attribute, but no user or anonymous id
	c := newClient(t, Config{Analytics: a}, onePayload("account", "account_id", nil))
	ev := c.Evaluator(Identity{}, Attributes{"account_id": "acme"})
	ev.IsOn("new-pricing")
	_ = ev.Assigned()
	if n := len(flush(t, a, r)); n != 0 {
		t.Fatalf("%d exposures", n)
	}
	if st := c.Stats(); st.ExposureNoIdentity != 1 {
		t.Fatalf("stats %+v", st)
	}
	if got := ev.Assigned(); got["AB-1"] == "" {
		t.Fatalf("assigned still records the enrolment: %v", got)
	}
	// without an analytics client exposures are dropped and counted
	c2 := newClient(t, Config{}, onePayload("account", "account_id", nil))
	c2.Evaluator(Identity{UserID: "u1"}, Attributes{"account_id": "acme"}).IsOn("new-pricing")
	if st := c2.Stats(); st.ExposureNoAnalytics != 1 {
		t.Fatalf("stats %+v", st)
	}
}

func TestConsentPassesThroughToTheExposure(t *testing.T) {
	r := newReceiver(t)
	a := newAnalytics(t, r)
	c := newClient(t, Config{Analytics: a}, onePayload("user", "user_id", nil))
	id := idFor(t, c, "B", false)
	consent := analyticsConsent("granted")
	c.Evaluator(Identity{UserID: id, Consent: consent}, nil).IsOn("new-pricing")
	got := flush(t, a, r)
	if len(got) != 1 {
		t.Fatalf("%d exposures", len(got))
	}
	ctx := got[0]["context"].(map[string]any)
	if cs, _ := ctx["consent"].(map[string]any); cs["analytics"] != "granted" {
		t.Fatalf("consent: %v", ctx["consent"])
	}
}

func TestTrackingOffAssignsButNeverExposes(t *testing.T) {
	r := newReceiver(t)
	a := newAnalytics(t, r)
	c := newClient(t, Config{Analytics: a}, onePayload("visitor", "visitor_id", nil))
	id := idFor(t, c, "B", true)
	ev := c.newEval(Identity{AnonymousID: id}, nil, false, "server", nil)
	ev.IsOn("new-pricing")
	ev.Track("AB-1")
	if ev.Assigned()["AB-1"] != "B" {
		t.Fatalf("assigned %v", ev.Assigned())
	}
	if n := len(flush(t, a, r)); n != 0 {
		t.Fatalf("%d exposures with tracking off", n)
	}
	if st := c.Stats(); st.Exposures != 0 {
		t.Fatalf("stats %+v", st)
	}
}

func TestForcedVariationsNeverExposeAndMapKeysToIndexes(t *testing.T) {
	r := newReceiver(t)
	a := newAnalytics(t, r)
	c := newClient(t, Config{Analytics: a}, onePayload("visitor", "visitor_id", nil))
	idA := idFor(t, c, "A", true)
	ev := c.newEval(Identity{AnonymousID: idA}, nil, true, "server", map[string]string{"AB-1": "B", "AB-404": "B", "AB-1x": "A"})
	if !ev.IsOn("new-pricing") {
		t.Fatal("forced to B")
	}
	if n := len(flush(t, a, r)); n != 0 {
		t.Fatalf("%d exposures for a forced result", n)
	}
	if len(ev.Assigned()) != 0 {
		t.Fatalf("forced results are not assignments: %v", ev.Assigned())
	}
	// an unknown variation key is ignored: the natural result applies
	ev = c.newEval(Identity{AnonymousID: idA}, nil, false, "server", map[string]string{"AB-1": "Z"})
	if ev.IsOn("new-pricing") {
		t.Fatal("unknown variation key must be ignored")
	}
}

func TestKillSwitchForceRuleFirst(t *testing.T) {
	raw := payload(
		obj{"new-pricing": obj{"defaultValue": false, "rules": []any{obj{"force": false}, expRule("AB-1", "visitor_id", nil)}}},
		obj{"AB-1": entry("visitor", 1)},
	)
	r := newReceiver(t)
	a := newAnalytics(t, r)
	c := newClient(t, Config{Analytics: a}, raw)
	for i := 0; i < 50; i++ {
		c.Evaluator(Identity{AnonymousID: "anon-" + itoa(i)}, nil).IsOn("new-pricing")
	}
	if n := len(flush(t, a, r)); n != 0 {
		t.Fatalf("%d exposures behind a kill switch", n)
	}
}

func TestEvaluatorUsesAccountFromGroupMemory(t *testing.T) {
	r := newReceiver(t)
	a := newAnalytics(t, r)
	c := newClient(t, Config{Analytics: a}, onePayload("account", "account_id", nil))
	// find an account key that lands in B
	var acct string
	for i := 0; i < 500 && acct == ""; i++ {
		k := "acme-" + itoa(i)
		if v, _ := c.newEval(Identity{AccountID: k}, nil, false, "server", nil).GetVariant("AB-1"); v == "B" {
			acct = k
		}
	}
	if err := a.Group(analyticsGroup("u-7", acct)); err != nil {
		t.Fatal(err)
	}
	ev := c.Evaluator(Identity{UserID: "u-7"}, nil)
	if !ev.IsOn("new-pricing") {
		t.Fatal("the account from group memory must enrol the user's account")
	}
	var exp map[string]any
	for _, m := range flush(t, a, r) {
		exp = m
	}
	if exp == nil {
		t.Fatal("no exposure")
	}
	props := exp["properties"].(map[string]any)
	if props["unit_type"] != "account" || props["unit_id"] != acct || exp["userId"] != "u-7" {
		t.Fatalf("exposure: %v", exp)
	}
	wantProps := map[string]any{
		"experiment_key": "AB-1", "experiment_id": "0190aaaa-0000-7000-8000-000000000001", "phase": float64(2),
		"variation_key": "B", "variation_index": float64(1), "unit_type": "account", "unit_id": acct,
		"flag_key": "new-pricing", "hash_version": float64(2), "sdk": "flags-go", "sdk_version": Version, "source": "server",
	}
	if !reflect.DeepEqual(props, wantProps) {
		t.Fatalf("properties %v", props)
	}
	ctx, _ := exp["context"].(map[string]any)
	groups, _ := ctx["groups"].(map[string]any)
	if exp["type"] != "track" || exp["event"] != "experiment_exposure" || ctx["groupId"] != acct || groups["account"] != acct {
		t.Fatalf("wire message: %v", exp)
	}
	if _, has := exp["anonymousId"]; has && exp["anonymousId"] != "" {
		t.Fatalf("no anonymous id was given: %v", exp)
	}
	// an explicit AccountID wins over the memory
	other := c.Evaluator(Identity{UserID: "u-7", AccountID: "zzz-none"}, nil)
	other.IsOn("new-pricing")
	if other.Assigned()["AB-1"] == "" {
		t.Fatal("explicit account id must be used")
	}
	// a user without memory is not enrolled
	if c.Evaluator(Identity{UserID: "u-8"}, nil).IsOn("new-pricing") {
		t.Fatal("no account, no enrolment")
	}
}
