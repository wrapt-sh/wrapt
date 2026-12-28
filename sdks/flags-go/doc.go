// Package flags is the Go flags and assignment SDK of Wrapt (ADR-0071,
// ADR-0070, plan DT9): deterministic, local, consent-aware flag evaluation
// that logs exactly one experiment_exposure per unit that saw a change,
// through the analytics SDK (github.com/wrapt-sh/analytics-go).
//
// A Client fetches the payload ({FlagsHost}/{ClientKey}.json, every 30 s with
// If-None-Match; errors keep the last good payload) and evaluates GrowthBook
// rules with a vendored GrowthBook core. Two kinds of callers use it:
//
//   - Product code: Client.Evaluator(Identity, Attributes) returns an
//     Evaluator with tracking on. IsOn, GetValue, GetVariant and Track log
//     the exposure of an experiment the unit is enrolled in, once per
//     (experiment, phase, unit, variation) per 24 hours.
//   - Web renders: Client.Visitor(w, r, attrs) (or the Middleware) applies
//     the signed consent policy and issues or reuses the _hx_id cookie only
//     where consent allows. Its Evaluator never logs exposures; the page gets
//     Visitor.BootstrapScript(), and the browser module logs the exposure.
//
// Without a payload every call returns the caller's default. Without a valid
// signed policy every country is consent_required (fail closed). When the
// visitor's country is unknown, the strictest mode of the policy applies.
package flags
