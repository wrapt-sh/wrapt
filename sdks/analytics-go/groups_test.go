package analytics

import (
	"context"
	"fmt"
	"testing"
)

func TestGroupCacheIsBoundedLRU(t *testing.T) {
	g := newGroupCache(3)
	g.set("u1", "a", "account")
	g.set("u2", "b", "account")
	g.set("u3", "c", "account")
	if _, ok := g.get("u1"); !ok { // touch u1: u2 is now the oldest
		t.Fatal("u1 missing")
	}
	g.set("u4", "d", "account")
	if _, ok := g.get("u2"); ok {
		t.Fatal("u2 should have been evicted")
	}
	for _, id := range []string{"u1", "u3", "u4"} {
		if _, ok := g.get(id); !ok {
			t.Fatalf("%s missing", id)
		}
	}
	if g.len() != 3 {
		t.Fatalf("len %d", g.len())
	}
	big := newGroupCache(defaultGroupCacheSize)
	for i := 0; i < defaultGroupCacheSize+500; i++ {
		big.set(fmt.Sprintf("u%d", i), "g", "account")
	}
	if big.len() != 10000 {
		t.Fatalf("len %d, want 10000", big.len())
	}
}

func TestGroupCarriesOntoLaterCalls(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, testConfig(r))
	_ = c.Track(Track{UserID: "u1", Event: "before"})
	_ = c.Group(Group{UserID: "u1", GroupID: "acme"})
	_ = c.Group(Group{UserID: "u1", GroupID: "emea-sales", Type: "team"})
	_ = c.Track(Track{UserID: "u1", Event: "after"})
	_ = c.Track(Track{UserID: "u2", Event: "other-user"})
	_ = c.Track(Track{UserID: "u1", Event: "explicit", Context: map[string]any{"groupId": "override"}})
	_ = c.Flush(context.Background())
	byEvent := map[string]map[string]any{}
	for _, m := range r.messages() {
		if e, ok := m["event"].(string); ok {
			byEvent[e] = m["context"].(map[string]any)
		}
	}
	if _, has := byEvent["before"]["groupId"]; has {
		t.Fatalf("before: %v", byEvent["before"])
	}
	if byEvent["after"]["groupId"] != "acme" {
		t.Fatalf("after: %v", byEvent["after"])
	}
	groups := byEvent["after"]["groups"].(map[string]any)
	if groups["account"] != "acme" || groups["team"] != "emea-sales" {
		t.Fatalf("groups: %v", groups)
	}
	if _, has := byEvent["other-user"]["groupId"]; has {
		t.Fatalf("other user must not inherit: %v", byEvent["other-user"])
	}
	if byEvent["explicit"]["groupId"] != "override" {
		t.Fatalf("explicit context.groupId must win: %v", byEvent["explicit"])
	}
}

func TestGroupsSnapshotIsACopy(t *testing.T) {
	r := newReceiver(t)
	c := mustClient(t, testConfig(r))
	if g := c.Groups("u1", ""); g == nil || len(g) != 0 {
		t.Fatalf("unknown identity must give an empty, non-nil map: %#v", g)
	}
	_ = c.Group(Group{UserID: "u1", GroupID: "acme"})
	_ = c.Group(Group{UserID: "u1", GroupID: "emea", Type: "team"})
	_ = c.Group(Group{AnonymousID: "anon-1", GroupID: "globex"})
	g := c.Groups("u1", "anon-1") // the user id wins, as for messages
	if len(g) != 2 || g["account"] != "acme" || g["team"] != "emea" {
		t.Fatalf("groups: %v", g)
	}
	g["account"] = "mutated"
	delete(g, "team")
	if again := c.Groups("u1", ""); again["account"] != "acme" || again["team"] != "emea" {
		t.Fatalf("memory changed through the snapshot: %v", again)
	}
	if a := c.Groups("", "anon-1"); len(a) != 1 || a["account"] != "globex" {
		t.Fatalf("anonymous: %v", a)
	}
	if o := c.Groups("u2", ""); len(o) != 0 {
		t.Fatalf("other user: %v", o)
	}
}
