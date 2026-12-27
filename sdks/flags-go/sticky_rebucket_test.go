package flags

import (
	"context"
	"encoding/json"
	"os"
	"testing"

	gb "github.com/wrapt-sh/flags-go/internal/growthbook"
)

// DT10 plan M2: a sticky assignment saved in phase 1 (keyed by experiment key and bucketVersion 1)
// must not follow the unit into phase 2, whose compiled rule has bucketVersion 2. The scenario
// format has no sticky field, so this test seeds the core's sticky store itself from the
// compiler-written vector dt10-phase-rebucket.json.

func stickyVariation(t *testing.T, features json.RawMessage, unit string, docs map[string]string) int {
	t.Helper()
	svc := gb.NewInMemoryStickyBucketService()
	if err := svc.SaveAssignments(&gb.StickyBucketAssignmentDoc{
		AttributeName: "visitor_id", AttributeValue: unit, Assignments: docs,
	}); err != nil {
		t.Fatal(err)
	}
	client, err := gb.NewClient(context.Background(), gb.WithJsonFeatures(string(features)),
		gb.WithStickyBucketService(svc), gb.WithLogger(quietSlog()))
	if err != nil {
		t.Fatal(err)
	}
	client, err = client.WithAttributes(gb.Attributes{"visitor_id": unit})
	if err != nil {
		t.Fatal(err)
	}
	res := client.EvalFeature(context.Background(), "new-checkout")
	if res.ExperimentResult == nil || !res.ExperimentResult.InExperiment {
		t.Fatalf("not in the experiment: %+v", res)
	}
	return res.ExperimentResult.VariationId
}

func TestPhaseTwoRebucketsASavedPhaseOneAssignment(t *testing.T) {
	raw, err := os.ReadFile("../conformance/vectors/flags/scenarios/dt10-phase-rebucket.json")
	if err != nil {
		t.Fatal(err)
	}
	var sc struct {
		Payload struct {
			Features map[string]struct {
				DefaultValue json.RawMessage  `json:"defaultValue"`
				Rules        []map[string]any `json:"rules"`
			} `json:"features"`
		} `json:"payload"`
		Identity struct {
			AnonymousID string `json:"anonymousId"`
		} `json:"identity"`
	}
	if err := json.Unmarshal(raw, &sc); err != nil {
		t.Fatal(err)
	}
	unit := sc.Identity.AnonymousID
	rule := sc.Payload.Features["new-checkout"].Rules[0]
	if rule["bucketVersion"] != float64(2) {
		t.Fatalf("the phase 2 rule must have bucketVersion 2, got %v", rule["bucketVersion"])
	}
	if rule["disableStickyBucketing"] != false {
		t.Fatalf("the vector opts in to sticky bucketing")
	}
	features := func(version float64) json.RawMessage {
		r := map[string]any{}
		for k, v := range rule {
			r[k] = v
		}
		r["bucketVersion"] = version
		f := sc.Payload.Features["new-checkout"]
		b, _ := json.Marshal(map[string]any{"new-checkout": map[string]any{
			"defaultValue": f.DefaultValue, "rules": []any{r},
		}})
		return b
	}
	// Phase 1 put the unit in arm B and saved it under AB-14__1.
	saved := map[string]string{"AB-14__1": "B"}
	if got := stickyVariation(t, features(2), unit, saved); got != 0 {
		t.Fatalf("phase 2 (bucketVersion 2) must re-bucket into arm A, got variation %d", got)
	}
	// Control: with the old bucket version the saved assignment wins.
	if got := stickyVariation(t, features(1), unit, saved); got != 1 {
		t.Fatalf("bucketVersion 1 must keep the saved arm B, got variation %d", got)
	}
}
