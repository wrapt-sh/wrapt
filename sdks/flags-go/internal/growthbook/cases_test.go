package growthbook

// GrowthBook's shared SDK test vectors (spec 0.9.0) run through the vendored
// core. Adapted from upstream's cases_test.go without testify; this file is
// ours, not vendored.

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"math"
	"os"
	"reflect"
	"strconv"
	"testing"

	"github.com/wrapt-sh/flags-go/internal/growthbook/internal/condition"
	"github.com/wrapt-sh/flags-go/internal/growthbook/internal/value"
)

const casesPath = "../../../conformance/vectors/flags/growthbook/cases.json"

// skipped lists cases that fail for a documented reason (name -> reason).
// Empty: every case of the sections below passes through the vendored core.
var skipped = map[string]string{}

type cases struct {
	SpecVersion            string                       `json:"specVersion"`
	EvalCondition          tuples[evalConditionCase]    `json:"evalCondition"`
	ChooseVariation        tuples[chooseVariationCase]  `json:"chooseVariation"`
	Hash                   tuples[hashCase]             `json:"hash"`
	Run                    tuples[runCase]              `json:"run"`
	Feature                tuples[featureCase]          `json:"feature"`
	GetBucketRange         tuples[getBucketRangeCase]   `json:"getBucketRange"`
	InNamespace            tuples[inNamespaceCase]      `json:"inNamespace"`
	GetEqualWeights        tuples[getEqualWeightsCase]  `json:"getEqualWeights"`
	StickyBucket           tuples[stickyBucketTestCase] `json:"stickyBucket"`
	SavedGroupReferencesV2 struct {
		EvalCondition tuples[evalConditionCase] `json:"evalCondition"`
		Feature       tuples[featureCase]       `json:"feature"`
		Run           tuples[runCase]           `json:"run"`
	} `json:"savedGroupReferencesV2"`
}

type evalConditionCase struct {
	Name   string
	Cond   condition.Base
	Attrs  map[string]any
	Res    bool
	Groups condition.SavedGroups
}

type chooseVariationCase struct {
	Name     string
	N        float64
	Ranges   []BucketRange
	Expected int
}

type hashCase struct {
	Seed     string
	Value    string
	Version  int
	Expected *float64
}

type runCase struct {
	Name         string
	Env          env
	Exp          *Experiment
	Value        FeatureValue
	InExperiment bool
	HashUsed     bool
}

type featureCase struct {
	Name        string
	Env         env
	FeatureName string
	Expected    *expectedFeatureResult
}

// expectedFeatureResult stringifies the nested experimentResult's own
// hashValue (the corpus stores the raw attribute type).
type expectedFeatureResult struct{ FeatureResult }

func (e *expectedFeatureResult) UnmarshalJSON(data []byte) error {
	var obj map[string]json.RawMessage
	if err := json.Unmarshal(data, &obj); err != nil {
		return err
	}
	if raw, ok := obj["experimentResult"]; ok {
		fixed, err := stringifyTopLevelHashValue(raw)
		if err != nil {
			return err
		}
		obj["experimentResult"] = fixed
		if data, err = json.Marshal(obj); err != nil {
			return err
		}
	}
	return json.Unmarshal(data, &e.FeatureResult)
}

type expectedExperimentResult struct{ ExperimentResult }

func (e *expectedExperimentResult) UnmarshalJSON(data []byte) error {
	data, err := stringifyTopLevelHashValue(data)
	if err != nil {
		return err
	}
	return json.Unmarshal(data, &e.ExperimentResult)
}

type getBucketRangeCase struct {
	Name   string
	Inputs tuple[struct {
		Num      int
		Coverage float64
		Weights  []float64
	}]
	Expected []BucketRange
}

type inNamespaceCase struct {
	Name      string
	Id        string
	Namespace *Namespace
	Expected  bool
}

type getEqualWeightsCase struct {
	NumVariations int
	Expected      []float64
}

type stickyBucketTestCase struct {
	Name                string
	Env                 env
	ExistingAssignments []StickyBucketAssignmentDoc
	FeatureName         string
	Expected            *expectedExperimentResult
	ExpectedAssignments map[string]*StickyBucketAssignmentDoc
}

type env struct {
	Attributes       Attributes            `json:"attributes"`
	Features         FeatureMap            `json:"features"`
	Enabled          *bool                 `json:"enabled"`
	Url              string                `json:"url"`
	ForcedVariations ForcedVariationsMap   `json:"forcedVariations"`
	QaMode           *bool                 `json:"qaMode"`
	SavedGroups      condition.SavedGroups `json:"savedGroups"`

	ContextualBandits ContextualBanditDefinitions `json:"contextualBandits"`
}

// tuple decodes a JSON array into the fields of T in order.
type tuple[T any] struct{ val T }

func (t *tuple[T]) UnmarshalJSON(data []byte) error {
	var fields []json.RawMessage
	if err := json.Unmarshal(data, &fields); err != nil {
		return err
	}
	val := reflect.ValueOf(&t.val).Elem()
	for i, elemText := range fields {
		if err := json.Unmarshal(elemText, val.Field(i).Addr().Interface()); err != nil {
			return fmt.Errorf("field %s of case %s: %w", val.Type().Field(i).Name, fields[0], err)
		}
	}
	return nil
}

type tuples[T interface{ test(t *testing.T) }] []tuple[T]

func (ts tuples[T]) run(name string, t *testing.T) {
	t.Run(name, func(t *testing.T) {
		if len(ts) == 0 {
			t.Fatalf("section %s is empty", name)
		}
		for _, tu := range ts {
			tu.val.test(t)
		}
	})
}

func skip(t *testing.T) {
	t.Helper()
	if why, ok := skipped[t.Name()]; ok {
		t.Skip(why)
	}
}

func equal(t *testing.T, want, got any) {
	t.Helper()
	if !reflect.DeepEqual(want, got) {
		t.Fatalf("want %#v\n got %#v", want, got)
	}
}

func TestCasesJson(t *testing.T) {
	data, err := os.ReadFile(casesPath)
	if err != nil {
		t.Fatal(err)
	}
	var c cases
	if err := json.Unmarshal(data, &c); err != nil {
		t.Fatal(err)
	}
	if c.SpecVersion != "0.9.0" {
		t.Fatalf("spec version %q", c.SpecVersion)
	}
	c.EvalCondition.run("evalCondition", t)
	c.ChooseVariation.run("chooseVariation", t)
	c.Hash.run("hash", t)
	c.Run.run("run", t)
	c.Feature.run("feature", t)
	c.GetBucketRange.run("getBucketRange", t)
	c.InNamespace.run("inNamespace", t)
	c.GetEqualWeights.run("getEqualWeights", t)
	c.StickyBucket.run("stickyBucket", t)
	t.Run("savedGroupReferencesV2", func(t *testing.T) {
		c.SavedGroupReferencesV2.EvalCondition.run("evalCondition", t)
		c.SavedGroupReferencesV2.Feature.run("feature", t)
		c.SavedGroupReferencesV2.Run.run("run", t)
	})
}

func stringifyTopLevelHashValue(data []byte) ([]byte, error) {
	var obj map[string]json.RawMessage
	if err := json.Unmarshal(data, &obj); err != nil || obj == nil {
		return data, err
	}
	var num float64
	if err := json.Unmarshal(obj["hashValue"], &num); err != nil {
		return data, nil
	}
	quoted, err := json.Marshal(strconv.FormatFloat(num, 'f', -1, 64))
	if err != nil {
		return nil, err
	}
	obj["hashValue"] = quoted
	return json.Marshal(obj)
}

func (c evalConditionCase) test(t *testing.T) {
	t.Run(c.Name, func(t *testing.T) {
		skip(t)
		equal(t, c.Res, c.Cond.Eval(value.Obj(c.Attrs), c.Groups))
	})
}

func (c chooseVariationCase) test(t *testing.T) {
	t.Run(c.Name, func(t *testing.T) {
		skip(t)
		equal(t, c.Expected, chooseVariation(c.N, c.Ranges))
	})
}

func (c hashCase) test(t *testing.T) {
	t.Run(fmt.Sprintf("hash(%q,%q,%d)", c.Seed, c.Value, c.Version), func(t *testing.T) {
		skip(t)
		equal(t, c.Expected, hash(c.Seed, c.Value, c.Version))
	})
}

func (c runCase) test(t *testing.T) {
	t.Run(c.Name, func(t *testing.T) {
		skip(t)
		client, err := c.Env.client()
		if err != nil {
			t.Fatal(err)
		}
		res := client.RunExperiment(context.TODO(), c.Exp)
		equal(t, c.Value, res.Value)
		equal(t, c.InExperiment, res.InExperiment)
		equal(t, c.HashUsed, res.HashUsed)
	})
}

func (c featureCase) test(t *testing.T) {
	t.Run(c.Name, func(t *testing.T) {
		skip(t)
		client, err := c.Env.client()
		if err != nil {
			t.Fatal(err)
		}
		res := client.EvalFeature(context.TODO(), c.FeatureName)
		var want *FeatureResult
		if c.Expected != nil {
			want = &c.Expected.FeatureResult
		}
		equal(t, want, res)
	})
}

func roundRanges(ranges []BucketRange) []BucketRange {
	out := make([]BucketRange, len(ranges))
	for i, r := range ranges {
		out[i] = BucketRange{math.Round(r.Min*1e6) / 1e6, math.Round(r.Max*1e6) / 1e6}
	}
	return out
}

func roundArr(vals []float64) []float64 {
	out := make([]float64, len(vals))
	for i, v := range vals {
		out[i] = math.Round(v*1e6) / 1e6
	}
	return out
}

func (c getBucketRangeCase) test(t *testing.T) {
	t.Run(c.Name, func(t *testing.T) {
		skip(t)
		client, err := NewClient(context.TODO(), silentLogger())
		if err != nil {
			t.Fatal(err)
		}
		i := c.Inputs.val
		equal(t, c.Expected, roundRanges(client.getBucketRanges(i.Num, i.Coverage, i.Weights)))
	})
}

func (c inNamespaceCase) test(t *testing.T) {
	t.Run(c.Name, func(t *testing.T) {
		skip(t)
		equal(t, c.Expected, c.Namespace.inNamespace(c.Id))
	})
}

func (c getEqualWeightsCase) test(t *testing.T) {
	t.Run(fmt.Sprintf("n=%d", c.NumVariations), func(t *testing.T) {
		skip(t)
		equal(t, roundArr(c.Expected), roundArr(getEqualWeights(c.NumVariations)))
	})
}

func (c stickyBucketTestCase) test(t *testing.T) {
	t.Run(c.Name, func(t *testing.T) {
		skip(t)
		service := NewInMemoryStickyBucketService()
		for i := range c.ExistingAssignments {
			if err := service.SaveAssignments(&c.ExistingAssignments[i]); err != nil {
				t.Fatal(err)
			}
		}
		client, err := c.Env.client()
		if err != nil {
			t.Fatal(err)
		}
		client.stickyBucketService = service
		client.stickyBucketAssignments = newStickyBucketCache(defaultStickyBucketCacheSize)

		result := client.EvalFeature(context.TODO(), c.FeatureName)
		if c.Expected == nil {
			if result.ExperimentResult != nil {
				t.Fatalf("want no experiment result, got %#v", result.ExperimentResult)
			}
			return
		}
		if result.ExperimentResult == nil {
			t.Fatal("missing experiment result")
		}
		got, want := result.ExperimentResult, &c.Expected.ExperimentResult
		equal(t, want.Value, got.Value)
		equal(t, want.VariationId, got.VariationId)
		equal(t, want.InExperiment, got.InExperiment)
		equal(t, want.Key, got.Key)
		equal(t, want.HashAttribute, got.HashAttribute)
		equal(t, want.StickyBucketUsed, got.StickyBucketUsed)
		for key, doc := range c.ExpectedAssignments {
			name, val := parseKey(key)
			actual, err := service.GetAssignments(name, val)
			if err != nil || actual == nil {
				t.Fatalf("missing document for %s: %v", key, err)
			}
			equal(t, doc.Assignments, actual.Assignments)
		}
	})
}

func parseKey(key string) (string, string) {
	for i := 0; i+1 < len(key); i++ {
		if key[i] == '|' && key[i+1] == '|' {
			return key[:i], key[i+2:]
		}
	}
	return "", ""
}

func (e *env) client() (*Client, error) {
	client, err := NewClient(context.TODO(),
		WithAttributes(e.Attributes),
		WithForcedVariations(e.ForcedVariations),
		WithFeatures(e.Features),
		WithSavedGroups(e.SavedGroups),
		WithContextualBandits(e.ContextualBandits),
		silentLogger(),
	)
	if err != nil {
		return nil, err
	}
	if e.Enabled != nil {
		if client, err = client.WithEnabled(*e.Enabled); err != nil {
			return nil, err
		}
	}
	if e.QaMode != nil {
		if client, err = client.WithQaMode(*e.QaMode); err != nil {
			return nil, err
		}
	}
	if e.Url != "" {
		if client, err = client.WithUrl(e.Url); err != nil {
			return nil, err
		}
	}
	return client, nil
}

func silentLogger() ClientOption {
	return WithLogger(slog.New(slog.NewTextHandler(io.Discard, nil)))
}
