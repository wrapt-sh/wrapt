package flags

import (
	"context"
	"io"
	"net/http"
	"time"
)

// poll fetches the payload at once and then every PollInterval until ctx ends.
func (c *Client) poll(ctx context.Context) {
	defer close(c.done)
	c.fetch(ctx)
	c.readyOnce.Do(func() { close(c.ready) })
	if c.cfg.PollInterval < 0 {
		return
	}
	t := time.NewTicker(c.cfg.PollInterval)
	defer t.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-t.C:
			c.fetch(ctx)
		}
	}
}

// fetch is one conditional GET of the latest payload (plan D5). 304 keeps the
// payload; every failure keeps the last good one.
func (c *Client) fetch(ctx context.Context) {
	rctx, cancel := context.WithTimeout(ctx, c.cfg.RequestTimeout)
	defer cancel()
	req, err := http.NewRequestWithContext(rctx, http.MethodGet, c.flagsURL(), nil)
	if err != nil {
		c.ctr.fetchErrors.Add(1)
		return
	}
	req.Header.Set("Accept", "application/json")
	if c.etag != "" && c.HasPayload() {
		req.Header.Set("If-None-Match", c.etag)
	}
	resp, err := c.http.Do(req)
	if err != nil {
		if ctx.Err() == nil {
			c.ctr.fetchErrors.Add(1)
			c.log.Warn("flags: payload fetch failed", "error", err)
		}
		return
	}
	defer resp.Body.Close()
	switch {
	case resp.StatusCode == http.StatusNotModified:
		c.ctr.fetchNotModified.Add(1)
	case resp.StatusCode == http.StatusOK:
		body, err := io.ReadAll(io.LimitReader(resp.Body, maxBodyBytes+1))
		if err != nil || len(body) > maxBodyBytes {
			c.ctr.fetchErrors.Add(1)
			return
		}
		if err := c.setPayload(body); err != nil {
			c.log.Warn("flags: payload rejected, keeping the last good one", "error", err)
			return
		}
		c.ctr.fetchOK.Add(1)
		c.etag = resp.Header.Get("ETag")
	default:
		c.ctr.fetchErrors.Add(1)
		c.log.Warn("flags: payload fetch failed", "status", resp.StatusCode)
	}
}
