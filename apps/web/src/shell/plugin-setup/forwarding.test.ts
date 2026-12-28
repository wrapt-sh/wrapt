import { describe, expect, it } from 'vitest';
import {
  SITE_HOSTS,
  connectTask,
  forwardingNotes,
  forwardingRule,
  trackerTag,
  type SiteHost,
} from './forwarding';

const FORWARD = { site: 'acme.example', to: 'https://wrapt.example' };

/** Every rule but Vercel's names the site and the visitor itself (ADR-0133). */
const OVERWRITES: readonly SiteHost[] = ['cloudflare', 'caddy', 'nginx', 'other'];

describe('the forwarding rules', () => {
  it('writes a Worker that overwrites both headers', () => {
    expect(forwardingRule('cloudflare', FORWARD)).toBe(
      `// A Worker on the route acme.example/_hx/*
export default {
  async fetch(request) {
    const { pathname, search } = new URL(request.url);
    const forward = new Request("https://wrapt.example" + pathname + search, request);
    forward.headers.set("X-Wrapt-Site-Host", "acme.example");
    forward.headers.set("X-Wrapt-Visitor-Address", request.headers.get("CF-Connecting-IP"));
    return fetch(forward);
  },
};`,
    );
  });

  it('writes a rewrite for Vercel, which names the site and the visitor by itself', () => {
    const rule = forwardingRule('vercel', FORWARD);
    expect(JSON.parse(rule)).toEqual({
      rewrites: [{ source: '/_hx/:path*', destination: 'https://wrapt.example/_hx/:path*' }],
    });
    expect(rule).not.toContain('X-Wrapt');
  });

  it('writes a location for nginx that passes the forwarded addresses on and is never cached', () => {
    expect(forwardingRule('nginx', FORWARD)).toBe(
      `location ^~ /_hx/ {
    proxy_pass https://wrapt.example;
    proxy_ssl_server_name on;
    proxy_set_header Host wrapt.example;
    proxy_set_header X-Wrapt-Site-Host acme.example;
    proxy_set_header X-Wrapt-Visitor-Address $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_cache off;
}`,
    );
  });

  it('writes a block for Caddy', () => {
    expect(forwardingRule('caddy', FORWARD)).toBe(
      `handle /_hx/* {
	reverse_proxy https://wrapt.example {
		header_up Host wrapt.example
		header_up X-Wrapt-Site-Host acme.example
		header_up X-Wrapt-Visitor-Address {client_ip}
		trusted_proxies 0.0.0.0/0 ::/0
	}
}`,
    );
  });

  it('says in words what any other host has to do', () => {
    expect(forwardingRule('other', FORWARD)).toBe(
      `From: https://acme.example/_hx/…
To:   https://wrapt.example/_hx/…

Set these headers, also when the visitor sent them:
X-Wrapt-Site-Host: acme.example
X-Wrapt-Visitor-Address: the visitor's IP address`,
    );
  });

  it.each(OVERWRITES)('names the site and the visitor for %s', (host) => {
    const rule = forwardingRule(host, FORWARD);
    expect(rule).toContain('X-Wrapt-Site-Host');
    expect(rule).toContain('X-Wrapt-Visitor-Address');
  });

  it('forwards to a server on this computer without TLS', () => {
    const local = { site: 'localhost', to: 'http://127.0.0.1:18080/' };
    expect(forwardingRule('nginx', local)).toContain('proxy_pass http://127.0.0.1:18080;');
    expect(forwardingRule('nginx', local)).toContain('proxy_set_header Host 127.0.0.1:18080;');
    expect(forwardingRule('nginx', local)).not.toContain('proxy_ssl');
    expect(forwardingRule('caddy', local)).toContain('reverse_proxy http://127.0.0.1:18080 {');
  });

  it('keeps only the address of the server, never a path or an ending slash', () => {
    for (const { value } of SITE_HOSTS)
      expect(forwardingRule(value, { ...FORWARD, to: 'https://wrapt.example/' })).toBe(
        forwardingRule(value, FORWARD),
      );
  });
});

describe('what stands under a rule', () => {
  it('says which rules nobody here has tried', () => {
    const untested = SITE_HOSTS.filter(({ value }) =>
      forwardingNotes(value, FORWARD).some((note) => note.includes('not tested')),
    ).map((h) => h.value);
    expect(untested).toEqual(['cloudflare', 'vercel']);
  });

  it('says where the rule goes, and that it must stay out of a cache', () => {
    for (const { value } of SITE_HOSTS) {
      const notes = forwardingNotes(value, FORWARD);
      expect(notes.length).toBeGreaterThan(1);
      expect(notes.at(-1)).toBe('If a rule on your site caches everything, leave /_hx/ out of it.');
    }
    expect(forwardingRule('cloudflare', FORWARD)).toMatch(
      /^\/\/ A Worker on the route acme\.example\/_hx\/\*\n/,
    );
    expect(forwardingNotes('caddy', FORWARD)[0]).toContain('the block of acme.example');
    expect(forwardingNotes('nginx', FORWARD)[0]).toContain('the server block of acme.example');
  });

  it('keeps a single-page app from answering for Wrapt in Caddy', () => {
    const about = (host: SiteHost) =>
      forwardingNotes(host, FORWARD).filter((note) => note.includes('try_files'));
    expect(about('caddy')).toEqual([
      'If this block uses try_files, put everything else in it into its own handle { … }. Otherwise the site answers for /_hx/ itself.',
    ]);
    for (const { value } of SITE_HOSTS) if (value !== 'caddy') expect(about(value)).toEqual([]);
  });

  it.each(['nginx', 'caddy'] as const)('says what %s has to know behind another proxy', (host) => {
    const name = host === 'nginx' ? 'nginx' : 'Caddy';
    expect(forwardingNotes(host, FORWARD)).toContain(
      `Behind another proxy or load balancer, ${name} has to know the visitor’s own address first, or visitors wait for consent more often than needed.`,
    );
    expect(forwardingNotes(host, FORWARD)).toContain('Behind Cloudflare, choose Cloudflare above.');
  });
});

describe('the tag', () => {
  it('is one line for a site and names the mode for an app', () => {
    expect(trackerTag('bk_example', 'site')).toBe(
      `<script async src="/_hx/s.js"\n  data-key="bk_example"></script>`,
    );
    expect(trackerTag('bk_example', 'app')).toBe(
      `<script async src="/_hx/s.js"\n  data-key="bk_example" data-mode="app"></script>`,
    );
  });
});

describe('the task for an agent', () => {
  it('holds the rule, the tag and the call of the cookie banner', () => {
    const text = connectTask({ what: 'site', host: 'nginx', key: 'bk_example', ...FORWARD });
    expect(text).toContain('Connect the site acme.example to Wrapt');
    expect(text).toContain('It runs on nginx.');
    expect(text).toContain(forwardingRule('nginx', FORWARD));
    expect(text).toContain(trackerTag('bk_example', 'site'));
    expect(text).toContain('hx.consent({ analytics: true });');
    expect(text).toContain('leave /_hx/ out of it');
  });

  it('tells the agent what to look out for, but not what to choose on the page', () => {
    const text = connectTask({ what: 'app', host: 'caddy', key: 'bk_example', ...FORWARD });
    expect(text).toContain('If this block uses try_files');
    expect(text).toContain('Behind another proxy or load balancer, Caddy');
    expect(text).not.toContain('above');
  });

  it('does not name a host it does not know', () => {
    const text = connectTask({ what: 'app', host: 'other', key: 'bk_example', ...FORWARD });
    expect(text).toContain('Connect the app acme.example to Wrapt');
    expect(text).not.toContain('It runs on');
    expect(text).toContain('Find out where it runs');
  });
});
