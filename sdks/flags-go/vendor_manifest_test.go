package flags

import (
	"bufio"
	"crypto/sha256"
	"encoding/hex"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

// The vendored GrowthBook core must match the manifest in
// internal/growthbook/VENDOR.md byte for byte (plan D1): edits are deliberate.
var manifestRow = regexp.MustCompile("^\\| `([^`]+)` \\| ([0-9a-f]{64}) \\| ([0-9a-f]{64}|=) \\|$")

func sha(t *testing.T, path string) string {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	s := sha256.Sum256(b)
	return hex.EncodeToString(s[:])
}

func TestVendoredGrowthBookMatchesManifest(t *testing.T) {
	dir := filepath.Join("internal", "growthbook")
	f, err := os.Open(filepath.Join(dir, "VENDOR.md"))
	if err != nil {
		t.Fatal(err)
	}
	defer f.Close()
	listed := map[string]bool{}
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		m := manifestRow.FindStringSubmatch(sc.Text())
		if m == nil {
			continue
		}
		listed[m[1]] = true
		if got := sha(t, filepath.Join(dir, filepath.FromSlash(m[1]))); got != m[2] {
			t.Errorf("%s: sha256 %s, manifest %s", m[1], got, m[2])
		}
	}
	if len(listed) < 40 {
		t.Fatalf("manifest lists only %d files", len(listed))
	}
	if !listed["growthbook.go"] || !listed["internal/condition/condition.go"] || !listed["internal/value/value.go"] {
		t.Fatal("manifest misses core files")
	}
	if listed["datasource_sse.go"] {
		t.Fatal("datasource_sse.go must not be vendored")
	}
	// No vendored file may be missing from the manifest: every non-test Go
	// file below the directory is listed, so nothing can be added silently.
	err = filepath.WalkDir(dir, func(p string, d os.DirEntry, err error) error {
		if err != nil || d.IsDir() {
			return err
		}
		rel, _ := filepath.Rel(dir, p)
		rel = filepath.ToSlash(rel)
		if strings.HasSuffix(rel, ".go") && !strings.HasSuffix(rel, "_test.go") && !listed[rel] {
			t.Errorf("%s is not in the manifest", rel)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(dir, "LICENSE")); err != nil {
		t.Fatal("LICENSE missing")
	}
}
