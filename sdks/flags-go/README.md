# flags-go

Go flags and assignment SDK of Wrapt (ADR-0071). Module `github.com/wrapt-sh/flags-go`, package `flags`.
It evaluates a published flags payload locally with a vendored GrowthBook core and logs
`experiment_exposure` events through `github.com/wrapt-sh/analytics-go`.

## Product code

```go
a, _ := analytics.New("wk_example", analytics.Config{Host: "https://collect.example"})
f, _ := flags.New(ctx, flags.Config{
    ClientKey: "sdk-server-example",
    FlagsHost: "https://flags.example/flags/v1",
    Analytics: a,
})
defer f.Close()
_ = f.Ready(ctx) // after the first fetch attempt, success or not

ev := f.Evaluator(flags.Identity{UserID: "u-1"}, flags.Attributes{"plan": "pro"})
if ev.IsOn("new-pricing") { /* ... */ }
variant, enrolled := ev.GetVariant("AB-14")
```

- Before any payload, and for unknown flags, every call returns the default you pass.
- Units: `visitor_id` (from `AnonymousID`), `user_id`, `account_id`. When `AccountID` is empty it is read
  from the group memory of the analytics client (`a.Group(...)`). Unit ids must be printable ASCII.
- `ev.Assigned()` lists the experiments this evaluator enrolled the unit in.
- `f.Stats()` has the counters (exposures, de-duplicated, invalid rules, fetch errors, and so on).

## Web renders

```go
f, _ := flags.New(ctx, flags.Config{
    ClientKey: "sdk-web-example", FlagsHost: "https://flags.example/flags/v1",
    APIHost: "https://collect.example", // serves /_hx/policy
})
http.Handle("/", flags.Middleware(f)(page))

func page(w http.ResponseWriter, r *http.Request) {
    v, _ := flags.VisitorFrom(r.Context())
    if variant, ok := v.Evaluator.GetVariant("AB-14"); ok && variant == "B" { /* render B */ }
    // in the template: {{ .Bootstrap }} with v.BootstrapScript()
}
```

- The country comes from `CloudFront-Viewer-Country` (`Config.CountryHeader`); the policy is a signed JWS
  verified with Ed25519 against the keyring. The built-in keyring is empty until the production key exists,
  so add your keys with `Config.PolicyKeys` (`kid` to base64url raw public key). Without a valid policy
  every country is `consent_required`.
- A country without an entry in the policy gets its `default_mode`. An **unknown** country gets the strictest
  mode anywhere in the policy, `default_mode` included: no header, a value that is not two ASCII letters
  (Cloudflare sends `T1` for Tor), `XX` or `ZZ`. So if your proxy does not pass the country on, one country
  that requires consent makes everybody wait for consent. Upper and lower case, and spaces around the value,
  make no difference. `Visitor.Country` is `""` when the country is unknown.
- Where consent does not allow an identifier no `_hx_id` is set, any existing one is ignored, and the
  visitor sees the defaults and is never enrolled.
- QA forcing: `?hx_force=AB-14:B` (sets the `_hx_force` cookie for a day), the cookie, and the `X-Hx-Force`
  header outside production. Forced results are never logged.

## Vendored GrowthBook core

`internal/growthbook/` is GrowthBook's Go SDK v0.6.0 (MIT), byte-checked by `internal/growthbook/VENDOR.md`
and a test. Re-vendor with `scripts/vendor-growthbook.sh`.

## Checks

```sh
gofmt -l . && go vet ./... && GOOS=windows go vet ./... && go test -race -count=1 ./...
```
