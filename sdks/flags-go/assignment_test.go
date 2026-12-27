package flags

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"strings"
	"testing"
)

// The Rust-generated assignment vectors (plan D2): every id of every case is
// evaluated through the public Evaluator.GetVariant with tracking off and the
// result string must match byte for byte (counts, sha256, first 1,000 chars).

const assignmentPath = "../conformance/vectors/flags/assignment.json"

type assignmentCase struct {
	Name          string `json:"name"`
	HashAttribute string `json:"hash_attribute"`
	IDPrefix      string `json:"id_prefix"`
	Experiment    struct {
		Key         string          `json:"key"`
		Seed        string          `json:"seed"`
		HashVersion int             `json:"hashVersion"`
		Weights     []float64       `json:"weights"`
		Coverage    float64         `json:"coverage"`
		Namespace   json.RawMessage `json:"namespace"`
	} `json:"experiment"`
	Counts []int  `json:"counts"`
	SHA256 string `json:"sha256"`
	Sample string `json:"sample"`
}

func TestAssignmentVectors(t *testing.T) {
	raw, err := os.ReadFile(assignmentPath)
	if err != nil {
		t.Fatal(err)
	}
	var file struct {
		Count int              `json:"count"`
		Cases []assignmentCase `json:"cases"`
	}
	if err := json.Unmarshal(raw, &file); err != nil {
		t.Fatal(err)
	}
	if file.Count != 100000 || len(file.Cases) < 7 {
		t.Fatalf("unexpected file: count %d, %d cases", file.Count, len(file.Cases))
	}
	for _, tc := range file.Cases {
		t.Run(tc.Name, func(t *testing.T) {
			t.Parallel()
			unit := map[string]string{"visitor_id": "visitor", "user_id": "user", "account_id": "account"}[tc.HashAttribute]
			if unit == "" {
				t.Fatalf("hash attribute %q", tc.HashAttribute)
			}
			arms := len(tc.Experiment.Weights)
			variations := make([]any, arms)
			meta := make([]any, arms)
			keys := make([]string, arms)
			for i := range variations {
				variations[i] = i
				keys[i] = string(rune('A' + i))
				meta[i] = obj{"key": keys[i]}
			}
			rule := obj{
				"key": tc.Experiment.Key, "seed": tc.Experiment.Seed, "hashVersion": tc.Experiment.HashVersion,
				"hashAttribute": tc.HashAttribute, "variations": variations, "meta": meta,
				"weights": tc.Experiment.Weights, "coverage": tc.Experiment.Coverage,
			}
			if len(tc.Experiment.Namespace) > 0 && string(tc.Experiment.Namespace) != "null" {
				rule["namespace"] = json.RawMessage(tc.Experiment.Namespace)
			}
			c := newClient(t, Config{}, payload(
				obj{"flag": obj{"defaultValue": -1, "rules": []any{rule}}},
				obj{tc.Experiment.Key: entry(unit, 1)},
			))
			counts := make([]int, arms+1)
			var sb strings.Builder
			for i := 0; i < file.Count; i++ {
				id := tc.IDPrefix + fmt.Sprintf("%012d", i)
				ev := c.newEval(Identity{}, Attributes{tc.HashAttribute: id}, false, "server", nil)
				v, ok := ev.GetVariant(tc.Experiment.Key)
				if !ok {
					counts[arms]++
					sb.WriteByte('-')
					continue
				}
				idx := strings.Index("ABCDEFGH", v)
				counts[idx]++
				sb.WriteByte(byte('0' + idx))
			}
			if !reflect.DeepEqual(counts, tc.Counts) {
				t.Fatalf("counts %v, want %v", counts, tc.Counts)
			}
			sum := sha256.Sum256([]byte(sb.String()))
			if got := hex.EncodeToString(sum[:]); got != tc.SHA256 {
				t.Fatalf("sha256 %s, want %s", got, tc.SHA256)
			}
			if got := sb.String()[:1000]; got != tc.Sample {
				t.Fatalf("sample differs")
			}
		})
	}
}
