package flags

import (
	"context"
	"encoding/json"
	"strconv"
	"sync"

	analytics "github.com/wrapt-sh/analytics-go"
	gb "github.com/wrapt-sh/flags-go/internal/growthbook"
)

// Attributes are targeting attributes (GrowthBook attributes). The reserved
// names visitor_id, user_id and account_id are the unit ids (plan D4); the
// SDK fills them from the identity unless the caller sets them.
type Attributes map[string]any

// Identity names who is evaluated. Exposures are sent for UserID and/or
// AnonymousID (the analytics envelope needs one of them); AnonymousID is also
// the visitor unit (visitor_id).
type Identity struct {
	UserID      string
	AnonymousID string
	// AccountID is the account unit (account_id). When empty it is read from
	// the group memory of Config.Analytics (analytics.Group(...), type
	// "account") for this identity.
	AccountID string
	// Consent is passed through to the exposure event.
	Consent *analytics.Consent
}

// Evaluator evaluates flags for one identity. Create one per request or
// operation: the unit ids and attributes are fixed at creation, and the
// payload in force is read at every call, so a refresh applies to the next
// call. It is safe for concurrent use.
type Evaluator struct {
	c        *Client
	id       Identity
	attrs    map[string]any // merged, validated; absent = removed
	tracking bool
	source   string
	forced   map[string]string // experiment key -> variation key
	// pinned makes every call use pin (possibly nil: defaults) instead of the
	// client's current payload; a web render pins one snapshot (ADR-0071 7).
	pinned bool
	pin    *snapshot

	mu       sync.Mutex
	assigned map[string]string
}

// Evaluator returns a tracking evaluator (source "server"): each enrolment
// logs one experiment_exposure through Config.Analytics.
func (c *Client) Evaluator(id Identity, attrs Attributes) *Evaluator {
	return c.newEval(id, attrs, true, "server", nil)
}

func (c *Client) newEval(id Identity, attrs Attributes, tracking bool, source string, forced map[string]string) *Evaluator {
	if id.AccountID == "" && c.cfg.Analytics != nil && (id.UserID != "" || id.AnonymousID != "") {
		id.AccountID = c.cfg.Analytics.Groups(id.UserID, id.AnonymousID)["account"]
	}
	merged := map[string]any{}
	if id.AnonymousID != "" {
		merged[attrVisitor] = id.AnonymousID
	}
	if id.UserID != "" {
		merged[attrUser] = id.UserID
	}
	if id.AccountID != "" {
		merged[attrAccount] = id.AccountID
	}
	for k, v := range attrs {
		merged[k] = v
	}
	for _, name := range []string{attrVisitor, attrUser, attrAccount} {
		v, ok := merged[name]
		if !ok {
			continue
		}
		s, ok := unitString(v)
		switch {
		case !ok || s == "":
			delete(merged, name)
		case !printableASCII(s):
			delete(merged, name)
			c.ctr.invalidUnit.Add(1)
		default:
			merged[name] = s
		}
	}
	return &Evaluator{c: c, id: id, attrs: merged, tracking: tracking, source: source,
		forced: forced, assigned: map[string]string{}}
}

// unitString converts a unit id value as JavaScript's String() would for the
// types a caller may pass; anything else is not a unit id.
func unitString(v any) (string, bool) {
	switch x := v.(type) {
	case string:
		return x, true
	case int:
		return strconv.Itoa(x), true
	case int64:
		return strconv.FormatInt(x, 10), true
	case float64:
		return strconv.FormatFloat(x, 'f', -1, 64), true
	case json.Number:
		return x.String(), true
	}
	return "", false
}

func printableASCII(s string) bool {
	for i := 0; i < len(s); i++ {
		if s[i] < 0x20 || s[i] > 0x7e {
			return false
		}
	}
	return true
}

// IsOn reports whether the flag evaluates to a truthy value; false for an
// unknown flag or before any payload.
func (e *Evaluator) IsOn(flagKey string) bool {
	return e.evaluate(flagKey, "").on
}

// GetValue returns the flag's value (as decoded from JSON: bool, float64,
// string, map[string]any, []any), or fallback when there is no payload, the
// flag is unknown or its value is null.
func (e *Evaluator) GetValue(flagKey string, fallback any) any {
	v := e.evaluate(flagKey, "").value
	if v == nil {
		return fallback
	}
	return v
}

// GetVariant returns the variation key of experimentKey if this evaluation
// enrolled the unit in it. It evaluates the flag that holds the experiment's
// rule, so the exposure fires like for IsOn.
func (e *Evaluator) GetVariant(experimentKey string) (string, bool) {
	snap := e.snapshot()
	if snap == nil {
		return "", false
	}
	reg := snap.experiments[experimentKey]
	if reg == nil {
		return "", false
	}
	r := e.evaluate(reg.flagKey, experimentKey)
	return r.variant, r.hasVariant
}

// Track evaluates the experiment so that its exposure is logged, without
// returning a result.
func (e *Evaluator) Track(experimentKey string) { _, _ = e.GetVariant(experimentKey) }

// Assigned returns experiment key to variation key for every experiment this
// evaluator enrolled the unit in, whether tracking is on or off.
func (e *Evaluator) Assigned() map[string]string {
	e.mu.Lock()
	defer e.mu.Unlock()
	out := make(map[string]string, len(e.assigned))
	for k, v := range e.assigned {
		out[k] = v
	}
	return out
}

type evalResult struct {
	on         bool
	value      any
	variant    string
	hasVariant bool
}

type trackedCall struct {
	key    string
	result *gb.ExperimentResult
}

func (e *Evaluator) snapshot() *snapshot {
	if e.pinned {
		return e.pin
	}
	return e.c.snap.Load()
}

func (e *Evaluator) evaluate(flagKey, only string) evalResult {
	snap := e.snapshot()
	if snap == nil {
		return evalResult{}
	}
	regs := snap.byFlag[flagKey]
	if len(regs) == 0 && snap.client.Features()[flagKey] == nil {
		return evalResult{}
	}
	for _, r := range regs {
		if _, ok := e.attrs[r.hashAttr]; !ok {
			e.c.ctr.missingHash.Add(1)
			break
		}
	}

	forced := gb.ForcedVariationsMap{}
	for expKey, variationKey := range e.forced {
		reg := snap.experiments[expKey]
		if reg == nil {
			continue
		}
		for i, k := range reg.keys {
			if k == variationKey {
				forced[expKey] = i
				break
			}
		}
	}

	var calls []trackedCall
	cb := func(_ context.Context, exp *gb.Experiment, res *gb.ExperimentResult, _ *gb.TrackingUserContext, _ any) {
		calls = append(calls, trackedCall{key: exp.Key, result: res})
	}
	client, err := snap.client.WithAttributes(gb.Attributes(e.attrs))
	if err == nil {
		client, err = client.WithForcedVariations(forced)
	}
	if err == nil {
		client, err = client.WithExperimentCallback(cb)
	}
	if err != nil {
		return evalResult{}
	}
	res := client.EvalFeature(context.Background(), flagKey)

	for _, call := range calls {
		if only != "" && call.key != only {
			continue
		}
		e.onTracked(snap, flagKey, call)
	}

	out := evalResult{on: res.On, value: res.Value}
	if res.Experiment != nil && res.ExperimentResult != nil && res.ExperimentResult.InExperiment {
		if reg := snap.experiments[res.Experiment.Key]; reg != nil && (only == "" || only == res.Experiment.Key) {
			if i := res.ExperimentResult.VariationId; i >= 0 && i < len(reg.keys) {
				out.variant, out.hasVariant = reg.keys[i], true
			}
		}
	}
	return out
}

func (e *Evaluator) onTracked(snap *snapshot, flagKey string, call trackedCall) {
	reg := snap.experiments[call.key]
	if reg == nil {
		return
	}
	i := call.result.VariationId
	unitID := call.result.HashValue
	if i < 0 || i >= len(reg.keys) || unitID == "" {
		return
	}
	variationKey := reg.keys[i]
	e.mu.Lock()
	e.assigned[call.key] = variationKey
	e.mu.Unlock()
	if !e.tracking {
		return
	}
	phase := int(reg.entry.Phase)
	if e.c.dedup.seen(call.key + "\x00" + strconv.Itoa(phase) + "\x00" + unitID + "\x00" + variationKey) {
		e.c.ctr.deduped.Add(1)
		return
	}
	e.c.ctr.exposures.Add(1)
	if e.id.UserID == "" && e.id.AnonymousID == "" {
		e.c.ctr.noIdentity.Add(1)
		return
	}
	if e.c.cfg.Analytics == nil {
		e.c.ctr.noAnalytics.Add(1)
		return
	}
	err := e.c.cfg.Analytics.Track(analytics.Track{
		UserID: e.id.UserID, AnonymousID: e.id.AnonymousID, Event: "experiment_exposure",
		Consent: e.id.Consent,
		Properties: map[string]any{
			"experiment_key": call.key, "experiment_id": reg.entry.ID, "phase": phase,
			"variation_key": variationKey, "variation_index": i,
			"unit_type": reg.entry.UnitType, "unit_id": unitID, "flag_key": flagKey,
			"hash_version": 2, "sdk": SDKName, "sdk_version": Version, "source": e.source,
		},
	})
	if err != nil {
		e.c.ctr.exposureErrors.Add(1)
	}
}
