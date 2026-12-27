package flags

import (
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"sort"
	"testing"
)

// Shared scenario vectors (sdks/conformance/vectors/flags/scenarios): every
// scenario that targets "go" runs through Evaluator and a fake receiver; the
// results, the exact exposure properties and the counters are compared.

type scenario struct {
	Name     string          `json:"name"`
	Targets  []string        `json:"targets"`
	Payload  json.RawMessage `json:"payload"`
	Identity struct {
		UserID      string `json:"userId"`
		AnonymousID string `json:"anonymousId"`
		AccountID   string `json:"accountId"`
	} `json:"identity"`
	Attributes map[string]any    `json:"attributes"`
	Force      map[string]string `json:"force"`
	Tracking   *bool             `json:"tracking"`
	Calls      []struct {
		Method string            `json:"method"`
		Args   []json.RawMessage `json:"args"`
		Expect json.RawMessage   `json:"expect"`
	} `json:"calls"`
	Expect struct {
		Exposures []map[string]any `json:"exposures"`
		Stats     map[string]int64 `json:"stats"`
	} `json:"expect"`
}

func hasTarget(list []string, s string) bool {
	for _, x := range list {
		if x == s {
			return true
		}
	}
	return false
}

func TestScenarioVectors(t *testing.T) {
	files, _ := filepath.Glob("../conformance/vectors/flags/scenarios/*.json")
	if len(files) < 10 {
		t.Fatalf("only %d scenario files", len(files))
	}
	sort.Strings(files)
	ran := 0
	for _, f := range files {
		raw, err := os.ReadFile(f)
		if err != nil {
			t.Fatal(err)
		}
		var sc scenario
		if err := json.Unmarshal(raw, &sc); err != nil {
			t.Fatalf("%s: %v", f, err)
		}
		if !hasTarget(sc.Targets, "go") {
			continue
		}
		ran++
		t.Run(sc.Name, func(t *testing.T) { runScenario(t, sc) })
	}
	if ran < 10 {
		t.Fatalf("only %d scenarios target go", ran)
	}
}

func decode(t *testing.T, raw json.RawMessage) any {
	t.Helper()
	var v any
	if err := json.Unmarshal(raw, &v); err != nil {
		t.Fatal(err)
	}
	return v
}

func runScenario(t *testing.T, sc scenario) {
	r := newReceiver(t)
	a := newAnalytics(t, r)
	c := newClient(t, Config{Analytics: a}, sc.Payload)
	tracking := sc.Tracking == nil || *sc.Tracking
	id := Identity{UserID: sc.Identity.UserID, AnonymousID: sc.Identity.AnonymousID, AccountID: sc.Identity.AccountID}
	ev := c.newEval(id, Attributes(sc.Attributes), tracking, "server", sc.Force)
	for i, call := range sc.Calls {
		switch call.Method {
		case "isOn":
			var key string
			_ = json.Unmarshal(call.Args[0], &key)
			if got, want := ev.IsOn(key), decode(t, call.Expect); got != want {
				t.Errorf("call %d isOn(%s) = %v, want %v", i, key, got, want)
			}
		case "getValue":
			var key string
			_ = json.Unmarshal(call.Args[0], &key)
			got := ev.GetValue(key, decode(t, call.Args[1]))
			if want := decode(t, call.Expect); !reflect.DeepEqual(got, want) {
				t.Errorf("call %d getValue(%s) = %#v, want %#v", i, key, got, want)
			}
		case "getVariant":
			var key string
			_ = json.Unmarshal(call.Args[0], &key)
			got, ok := ev.GetVariant(key)
			want := decode(t, call.Expect)
			if want == nil {
				if ok {
					t.Errorf("call %d getVariant(%s) = %q, want not enrolled", i, key, got)
				}
			} else if !ok || got != want {
				t.Errorf("call %d getVariant(%s) = %q (%v), want %v", i, key, got, ok, want)
			}
		case "track":
			var key string
			_ = json.Unmarshal(call.Args[0], &key)
			ev.Track(key)
		default:
			t.Fatalf("unknown method %s", call.Method)
		}
	}

	var got []map[string]any
	for _, m := range flush(t, a, r) {
		got = append(got, m["properties"].(map[string]any))
	}
	if len(got) != len(sc.Expect.Exposures) {
		t.Fatalf("%d exposures, want %d: %v", len(got), len(sc.Expect.Exposures), got)
	}
	for i, want := range sc.Expect.Exposures {
		for k, v := range want {
			switch v {
			case "<any>":
				if s, _ := got[i][k].(string); s == "" {
					t.Errorf("exposure %d: %s missing", i, k)
				}
				continue
			case "<runtime>":
				v = "server"
			}
			if !reflect.DeepEqual(got[i][k], v) {
				t.Errorf("exposure %d: %s = %#v, want %#v", i, k, got[i][k], v)
			}
		}
		for k := range got[i] {
			if _, ok := want[k]; !ok {
				t.Errorf("exposure %d: unexpected property %s", i, k)
			}
		}
	}

	st := c.Stats()
	have := map[string]int64{
		"exposures": st.Exposures, "deduped": st.Deduped, "missingHashAttribute": st.MissingHashAttribute,
		"invalidUnitId": st.InvalidUnitID, "invalidRules": st.InvalidRules, "payloadErrors": st.PayloadErrors,
		"handoffMismatch": 0,
	}
	for k, v := range have {
		if want := sc.Expect.Stats[k]; v != want {
			t.Errorf("stats.%s = %d, want %d", k, v, want)
		}
	}
	for k := range sc.Expect.Stats {
		if _, ok := have[k]; !ok {
			t.Errorf("unknown stat %s", k)
		}
	}
}
