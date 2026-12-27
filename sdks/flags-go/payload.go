package flags

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"

	gb "github.com/wrapt-sh/flags-go/internal/growthbook"
)

// Unit types and the attributes that carry them (plan D4).
const (
	unitVisitor = "visitor"
	unitUser    = "user"
	unitAccount = "account"

	attrVisitor = "visitor_id"
	attrUser    = "user_id"
	attrAccount = "account_id"
)

var unitAttributes = map[string]string{
	unitVisitor: attrVisitor,
	unitUser:    attrUser,
	unitAccount: attrAccount,
}

// experimentEntry is what an exposure needs and GrowthBook rules do not.
type experimentEntry struct {
	ID       string  `json:"id"`
	UnitType string  `json:"unit_type"`
	Phase    float64 `json:"phase"`
}

// registered is one valid experiment rule of a payload.
type registered struct {
	flagKey  string
	hashAttr string
	entry    experimentEntry
	keys     []string // variation keys (meta), by variation index
}

// snapshot is an immutable, validated payload plus its GrowthBook client.
type snapshot struct {
	client      *gb.Client
	version     string
	hasVersion  bool
	experiments map[string]*registered
	byFlag      map[string][]*registered
	invalid     int
}

func isJSONObject(raw json.RawMessage) bool {
	return len(raw) > 0 && raw[0] == '{'
}

func (e experimentEntry) valid() bool {
	_, known := unitAttributes[e.UnitType]
	return e.ID != "" && known && e.Phase >= 0 && e.Phase == math.Trunc(e.Phase) && e.Phase < 65536
}

// parsePayload validates payload format v1 (plan D3) and builds a snapshot.
// Experiment rules that violate the format are dropped and counted in
// snapshot.invalid; the flag keeps its other rules.
func parsePayload(data []byte) (*snapshot, error) {
	var top map[string]json.RawMessage
	if err := json.Unmarshal(data, &top); err != nil || top == nil {
		return nil, errors.New("payload is not a JSON object")
	}
	var format float64
	if raw, ok := top["format"]; !ok || json.Unmarshal(raw, &format) != nil || format != 1 {
		return nil, fmt.Errorf("unsupported payload format %s", string(top["format"]))
	}
	if !isJSONObject(top["features"]) {
		return nil, errors.New("payload.features must be an object")
	}
	var entries map[string]json.RawMessage
	if raw, ok := top["experiments"]; ok {
		if !isJSONObject(raw) {
			return nil, errors.New("payload.experiments must be an object")
		}
		_ = json.Unmarshal(raw, &entries)
	}
	var features map[string]json.RawMessage
	if err := json.Unmarshal(top["features"], &features); err != nil {
		return nil, fmt.Errorf("payload.features: %w", err)
	}

	snap := &snapshot{experiments: map[string]*registered{}, byFlag: map[string][]*registered{}}
	cleaned := make(map[string]json.RawMessage, len(features))
	for flagKey, rawDef := range features {
		if !isJSONObject(rawDef) {
			snap.invalid++
			continue
		}
		var def map[string]json.RawMessage
		if err := json.Unmarshal(rawDef, &def); err != nil {
			snap.invalid++
			continue
		}
		var rules []json.RawMessage
		if raw, ok := def["rules"]; ok && len(raw) > 0 && raw[0] == '[' {
			if err := json.Unmarshal(raw, &rules); err != nil {
				return nil, fmt.Errorf("payload.features.%s.rules: %w", flagKey, err)
			}
		}
		kept := make([]json.RawMessage, 0, len(rules))
		for _, rawRule := range rules {
			if !isJSONObject(rawRule) {
				snap.invalid++
				continue
			}
			var rule map[string]json.RawMessage
			if err := json.Unmarshal(rawRule, &rule); err != nil {
				snap.invalid++
				continue
			}
			vars, isExperiment := rule["variations"]
			if !isExperiment || len(vars) == 0 || vars[0] != '[' {
				kept = append(kept, rawRule) // force or rollout rule
				continue
			}
			reg := validateExperimentRule(flagKey, rule, entries)
			if reg == nil {
				snap.invalid++
				continue
			}
			kept = append(kept, rawRule)
			snap.byFlag[flagKey] = append(snap.byFlag[flagKey], reg)
			var key string
			_ = json.Unmarshal(rule["key"], &key)
			if _, dup := snap.experiments[key]; !dup {
				snap.experiments[key] = reg
			}
		}
		def["rules"], _ = json.Marshal(kept)
		cleaned[flagKey], _ = json.Marshal(def)
	}

	featuresJSON, _ := json.Marshal(cleaned)
	client, err := gb.NewClient(context.Background(), gb.WithJsonFeatures(string(featuresJSON)), gb.WithLogger(quietSlog()))
	if err != nil {
		return nil, fmt.Errorf("payload.features: %w", err)
	}
	snap.client = client
	if raw, ok := top["payload_version"]; ok {
		if json.Unmarshal(raw, &snap.version) == nil {
			snap.hasVersion = true
		}
	}
	return snap, nil
}

func validateExperimentRule(flagKey string, rule map[string]json.RawMessage, entries map[string]json.RawMessage) *registered {
	var key string
	if json.Unmarshal(rule["key"], &key) != nil || key == "" {
		return nil
	}
	rawEntry, ok := entries[key]
	if !ok || !isJSONObject(rawEntry) {
		return nil
	}
	var entry experimentEntry
	if json.Unmarshal(rawEntry, &entry) != nil || !entry.valid() {
		return nil
	}
	var variations []json.RawMessage
	if json.Unmarshal(rule["variations"], &variations) != nil {
		return nil
	}
	var meta []struct {
		Key *string `json:"key"`
	}
	if json.Unmarshal(rule["meta"], &meta) != nil || len(meta) != len(variations) {
		return nil
	}
	keys := make([]string, len(meta))
	for i, m := range meta {
		if m.Key == nil || *m.Key == "" {
			return nil
		}
		keys[i] = *m.Key
	}
	var hashVersion float64
	if json.Unmarshal(rule["hashVersion"], &hashVersion) != nil || hashVersion != 2 {
		return nil
	}
	var hashAttr string
	if json.Unmarshal(rule["hashAttribute"], &hashAttr) != nil || hashAttr != unitAttributes[entry.UnitType] {
		return nil
	}
	return &registered{flagKey: flagKey, hashAttr: hashAttr, entry: entry, keys: keys}
}
