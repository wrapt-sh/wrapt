package analytics

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"regexp"
	"sort"
	"strings"
	"testing"
	"time"
)

// The shared wire vectors of sdks/conformance (plan D10): every vector whose
// targets include "go" is played through the Client against a fake receiver and
// the decoded messages are compared, in order, with the expectation.

const vectorDir = "../conformance/vectors/server"

type vector struct {
	Name    string   `json:"name"`
	Targets []string `json:"targets"`
	Config  struct {
		WriteKey    string            `json:"writeKey"`
		Release     string            `json:"release"`
		Environment string            `json:"environment"`
		Namespace   string            `json:"namespace"`
		Groups      map[string]string `json:"groups"`
	} `json:"config"`
	Calls []struct {
		Method string          `json:"method"`
		Args   json.RawMessage `json:"args"`
	} `json:"calls"`
	Expect struct {
		Messages []any `json:"messages"`
		Dropped  int   `json:"dropped"`
	} `json:"expect"`
}

func TestConformanceVectors(t *testing.T) {
	files, _ := filepath.Glob(filepath.Join(vectorDir, "*.json"))
	if len(files) == 0 {
		t.Skipf("no vectors under %s (sdks/conformance is written by another builder); skipping", vectorDir)
	}
	sort.Strings(files)
	ran := 0
	for _, f := range files {
		raw, err := os.ReadFile(f)
		if err != nil {
			t.Fatal(err)
		}
		var v vector
		dec := json.NewDecoder(strings.NewReader(string(raw)))
		if err := dec.Decode(&v); err != nil {
			t.Fatalf("%s: %v", f, err)
		}
		if !contains(v.Targets, "go") {
			continue
		}
		ran++
		t.Run(v.Name, func(t *testing.T) { runVector(t, v) })
	}
	if ran == 0 {
		t.Fatal("no vector targets go")
	}
}

func contains(list []string, s string) bool {
	for _, x := range list {
		if x == s {
			return true
		}
	}
	return false
}

func runVector(t *testing.T, v vector) {
	r := newReceiver(t)
	c, err := New(v.Config.WriteKey, Config{
		Host: r.url(), Interval: 20 * time.Millisecond, Logger: silentLogger{},
		Release: v.Config.Release, Environment: v.Config.Environment, Namespace: v.Config.Namespace,
		Groups: v.Config.Groups,
	})
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	for i, call := range v.Calls {
		if err := play(c, call.Method, call.Args); err != nil {
			t.Fatalf("call %d (%s): %v", i, call.Method, err)
		}
	}
	if err := c.Flush(context.Background()); err != nil {
		t.Fatal(err)
	}
	if got := int(c.Stats().Dropped); got != v.Expect.Dropped {
		t.Fatalf("dropped %d, want %d", got, v.Expect.Dropped)
	}
	got := r.messages()
	if len(got) != len(v.Expect.Messages) {
		t.Fatalf("received %d messages, want %d: %v", len(got), len(v.Expect.Messages), got)
	}
	for i, want := range v.Expect.Messages {
		if msg := matchValue(got[i], want, fmt.Sprintf("$.messages[%d]", i)); msg != "" {
			t.Errorf("%s", msg)
		}
	}
}

type args struct {
	UserID      string         `json:"userId"`
	AnonymousID string         `json:"anonymousId"`
	Event       string         `json:"event"`
	Name        string         `json:"name"`
	Properties  map[string]any `json:"properties"`
	Traits      map[string]any `json:"traits"`
	GroupID     string         `json:"groupId"`
	Type        string         `json:"type"`
	PreviousID  string         `json:"previousId"`
	Context     map[string]any `json:"context"`
	Consent     *Consent       `json:"consent"`
	Timestamp   string         `json:"timestamp"`
	MessageID   string         `json:"messageId"`
}

func play(c *Client, method string, raw json.RawMessage) error {
	var generic any
	if err := json.Unmarshal(raw, &generic); err != nil {
		return err
	}
	expanded, _ := json.Marshal(expandRepeat(generic))
	var a args
	if err := json.Unmarshal(expanded, &a); err != nil {
		return err
	}
	var ts time.Time
	if a.Timestamp != "" {
		var err error
		if ts, err = time.Parse(time.RFC3339Nano, a.Timestamp); err != nil {
			return err
		}
	}
	switch method {
	case "track":
		return c.Track(Track{UserID: a.UserID, AnonymousID: a.AnonymousID, Event: a.Event, Properties: a.Properties, Context: a.Context, Consent: a.Consent, Timestamp: ts, MessageID: a.MessageID})
	case "page":
		return c.Page(Page{UserID: a.UserID, AnonymousID: a.AnonymousID, Name: a.Name, Properties: a.Properties, Context: a.Context, Consent: a.Consent, Timestamp: ts, MessageID: a.MessageID})
	case "identify":
		return c.Identify(Identify{UserID: a.UserID, AnonymousID: a.AnonymousID, Traits: a.Traits, Context: a.Context, Consent: a.Consent, Timestamp: ts, MessageID: a.MessageID})
	case "group":
		return c.Group(Group{UserID: a.UserID, AnonymousID: a.AnonymousID, GroupID: a.GroupID, Type: a.Type, Traits: a.Traits, Context: a.Context, Consent: a.Consent, Timestamp: ts, MessageID: a.MessageID})
	case "alias":
		return c.Alias(Alias{UserID: a.UserID, PreviousID: a.PreviousID, Context: a.Context, Consent: a.Consent, Timestamp: ts, MessageID: a.MessageID})
	}
	return fmt.Errorf("unknown method %q", method)
}

// expandRepeat replaces {"$repeat": [text, n]} by the repeated string.
func expandRepeat(v any) any {
	switch x := v.(type) {
	case map[string]any:
		if r, ok := x["$repeat"].([]any); ok && len(x) == 1 && len(r) == 2 {
			return strings.Repeat(r[0].(string), int(r[1].(float64)))
		}
		out := make(map[string]any, len(x))
		for k, e := range x {
			out[k] = expandRepeat(e)
		}
		return out
	case []any:
		out := make([]any, len(x))
		for i, e := range x {
			out[i] = expandRepeat(e)
		}
		return out
	}
	return v
}

var (
	uuidv7Re = regexp.MustCompile(`^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$`)
	isoRe    = regexp.MustCompile(`^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$`)
)

// matchValue is deep equality after matcher substitution; extra keys fail. It
// returns "" on a match, else a message naming the first mismatch.
func matchValue(actual, expected any, path string) string {
	switch e := expected.(type) {
	case string:
		switch e {
		case "<any>":
			if actual == nil {
				return fmt.Sprintf("%s: expected any value, got missing", path)
			}
			return ""
		case "<uuidv7>":
			if s, ok := actual.(string); ok && uuidv7Re.MatchString(s) {
				return ""
			}
			return fmt.Sprintf("%s: expected a UUIDv7, got %v", path, actual)
		case "<iso8601>":
			if s, ok := actual.(string); ok && isoRe.MatchString(s) {
				return ""
			}
			return fmt.Sprintf("%s: expected an ISO-8601 UTC time, got %v", path, actual)
		}
	case map[string]any:
		if len(e) == 1 {
			if lit, ok := e["$literal"]; ok {
				if reflect.DeepEqual(actual, lit) {
					return ""
				}
				return fmt.Sprintf("%s: expected literal %v, got %v", path, lit, actual)
			}
		}
		a, ok := actual.(map[string]any)
		if !ok {
			return fmt.Sprintf("%s: expected an object, got %v", path, actual)
		}
		for k, ev := range e {
			av, present := a[k]
			if !present {
				return fmt.Sprintf("%s.%s: expected %v, got missing", path, k, ev)
			}
			if msg := matchValue(av, ev, path+"."+k); msg != "" {
				return msg
			}
		}
		for k := range a {
			if _, ok := e[k]; !ok {
				return fmt.Sprintf("%s.%s: unexpected key (value %v)", path, k, a[k])
			}
		}
		return ""
	case []any:
		a, ok := actual.([]any)
		if !ok || len(a) != len(e) {
			return fmt.Sprintf("%s: expected an array of %d, got %v", path, len(e), actual)
		}
		for i := range e {
			if msg := matchValue(a[i], e[i], fmt.Sprintf("%s[%d]", path, i)); msg != "" {
				return msg
			}
		}
		return ""
	}
	if reflect.DeepEqual(actual, expected) {
		return ""
	}
	return fmt.Sprintf("%s: expected %v, got %v", path, expected, actual)
}

func TestMatchValue(t *testing.T) {
	if matchValue(map[string]any{"a": 1.0, "b": 2.0}, map[string]any{"a": 1.0}, "$") == "" {
		t.Fatal("extra keys must fail")
	}
	if matchValue(map[string]any{"a": "x"}, map[string]any{"a": "<any>"}, "$") != "" {
		t.Fatal("<any> must match")
	}
	if matchValue("2026-01-01T00:00:00.5Z", "<iso8601>", "$") != "" || matchValue("yesterday", "<iso8601>", "$") == "" {
		t.Fatal("<iso8601>")
	}
	if matchValue("0194c0de-0000-6000-8000-000000000001", "<uuidv7>", "$") == "" {
		t.Fatal("a v6 id is not a UUIDv7")
	}
}
