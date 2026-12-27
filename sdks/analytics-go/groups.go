package analytics

import (
	"container/list"
	"sync"
)

const defaultGroupCacheSize = 10000

type groupState struct {
	groupID string
	groups  map[string]string
}

type groupEntry struct {
	key   string
	state groupState
}

// groupCache is a bounded LRU: user → the groups they were last put in.
type groupCache struct {
	mu    sync.Mutex
	max   int
	ll    *list.List
	items map[string]*list.Element
}

func newGroupCache(max int) *groupCache {
	return &groupCache{max: max, ll: list.New(), items: make(map[string]*list.Element)}
}

// set records that key belongs to groupID of the given type (default
// "account"); earlier groups of other types are kept.
func (g *groupCache) set(key, groupID, typ string) groupState {
	if typ == "" {
		typ = "account"
	}
	g.mu.Lock()
	defer g.mu.Unlock()
	var st groupState
	if el, ok := g.items[key]; ok {
		st = el.Value.(*groupEntry).state
		g.ll.MoveToFront(el)
	}
	groups := make(map[string]string, len(st.groups)+1)
	for k, v := range st.groups {
		groups[k] = v
	}
	groups[typ] = groupID
	gid := st.groupID
	if typ == "account" {
		gid = groupID
	}
	st = groupState{groupID: gid, groups: groups}
	if el, ok := g.items[key]; ok {
		el.Value.(*groupEntry).state = st
		return st
	}
	g.items[key] = g.ll.PushFront(&groupEntry{key: key, state: st})
	for g.ll.Len() > g.max {
		last := g.ll.Back()
		g.ll.Remove(last)
		delete(g.items, last.Value.(*groupEntry).key)
	}
	return st
}

func (g *groupCache) get(key string) (groupState, bool) {
	g.mu.Lock()
	defer g.mu.Unlock()
	el, ok := g.items[key]
	if !ok {
		return groupState{}, false
	}
	g.ll.MoveToFront(el)
	return el.Value.(*groupEntry).state, true
}

func (g *groupCache) len() int {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.ll.Len()
}

// Groups returns a copy of the group memory of an identity as {type: key},
// for example {"account": "acme"}; the user id wins over the anonymous id, as
// for messages. It is empty (never nil) when nothing is known. Read-only: the
// flags SDK uses it to find a user's account.
func (c *Client) Groups(userID, anonymousID string) map[string]string {
	out := map[string]string{}
	if userID == "" && anonymousID == "" {
		return out
	}
	if st, ok := c.groups.get(userKey(userID, anonymousID)); ok {
		for k, v := range st.groups {
			out[k] = v
		}
	}
	return out
}
