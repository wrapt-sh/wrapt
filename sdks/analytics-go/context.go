package analytics

import "strings"

// Version is this SDK's version, reported in context.library.
const Version = "0.1.0"

// LibraryName is the context.library.name of this SDK.
const LibraryName = "github.com/wrapt-sh/analytics-go"

// buildContext merges, in increasing priority: SDK defaults (library,
// wrapt), default and per-user groups, the caller's context, and consent.
func (c *Client) buildContext(user groupState, haveGroup bool, call map[string]any, consent *Consent) map[string]any {
	wrapt := map[string]any{"source": c.cfg.Source}
	if c.cfg.Namespace != "" {
		wrapt["namespace"] = c.cfg.Namespace
	}
	if c.cfg.Release != "" {
		wrapt["release"] = c.cfg.Release
	}
	if c.cfg.Environment != "" {
		wrapt["environment"] = c.cfg.Environment
	}
	ctx := map[string]any{
		"library": map[string]any{"name": LibraryName, "version": Version},
		"harness": wrapt,
	}

	groups := map[string]any{}
	for k, v := range c.cfg.Groups {
		groups[k] = v
	}
	if haveGroup {
		for k, v := range user.groups {
			groups[k] = v
		}
		if user.groupID != "" {
			ctx["groupId"] = user.groupID
		}
	} else if id, ok := c.cfg.Groups["account"]; ok {
		ctx["groupId"] = id
	}
	if len(groups) > 0 {
		ctx["groups"] = groups
	}

	for k, v := range call {
		existing, isMap := ctx[k].(map[string]any)
		given, givenMap := v.(map[string]any)
		if isMap && givenMap && (k == "harness" || k == "groups" || k == "library") {
			for gk, gv := range given {
				existing[gk] = gv
			}
			continue
		}
		ctx[k] = v
	}
	if consent != nil {
		ctx["consent"] = *consent
	}
	return ctx
}

func normalizeHost(h string) string { return strings.TrimRight(h, "/") }
