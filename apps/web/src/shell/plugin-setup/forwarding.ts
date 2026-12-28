/**
 * How a site or an app sends its visits to Wrapt through its own address: its host forwards the
 * path `/_hx/` to this server (ADR-0133 section 3). The server only sees that host, so a rule names
 * the site and the visitor in two headers, and overwrites what a visitor may have sent in them.
 * Vercel names both by itself. Shared by Web and Product analytics.
 */

/** The path that is forwarded. */
const PATH = '/_hx/';
const SITE = 'X-Wrapt-Site-Host';
const VISITOR = 'X-Wrapt-Visitor-Address';

export const SITE_HOSTS = [
  { value: 'cloudflare', label: 'Cloudflare' },
  { value: 'vercel', label: 'Vercel' },
  { value: 'caddy', label: 'Caddy' },
  { value: 'nginx', label: 'nginx' },
  { value: 'other', label: 'Something else' },
] as const;

/** Where a site runs. */
export type SiteHost = (typeof SITE_HOSTS)[number]['value'];

export interface Forwarding {
  /** The site's or the app's own host, such as `acme.example`. */
  site: string;
  /** Where visitors' computers reach this server, such as `https://wrapt.example`. */
  to: string;
}

const RULES: Readonly<Record<SiteHost, (site: string, to: URL) => string>> = {
  // https://developers.cloudflare.com/workers/runtime-apis/request/ (a request with another
  // address), https://developers.cloudflare.com/fundamentals/reference/http-headers/
  cloudflare: (site, to) => `// A Worker on the route ${site}${PATH}*
export default {
  async fetch(request) {
    const { pathname, search } = new URL(request.url);
    const forward = new Request("${to.origin}" + pathname + search, request);
    forward.headers.set("${SITE}", "${site}");
    forward.headers.set("${VISITOR}", request.headers.get("CF-Connecting-IP"));
    return fetch(forward);
  },
};`,
  // https://vercel.com/docs/rewrites (external origins): it sends `x-forwarded-host`,
  // `x-forwarded-for` and `x-real-ip` itself.
  vercel: (_site, to) => `{
  "rewrites": [
    {
      "source": "${PATH}:path*",
      "destination": "${to.origin}${PATH}:path*"
    }
  ]
}`,
  // https://caddyserver.com/docs/caddyfile/directives/reverse_proxy. `Host` is set for versions
  // before 2.11, which keep the site's own. `trusted_proxies` passes on what stood in
  // `X-Forwarded-For`; this server only takes it as a second hint (ADR-0133 section 4).
  caddy: (site, to) => `handle ${PATH}* {
	reverse_proxy ${to.origin} {
		header_up Host ${to.host}
		header_up ${SITE} ${site}
		header_up ${VISITOR} {client_ip}
		trusted_proxies 0.0.0.0/0 ::/0
	}
}`,
  // https://nginx.org/en/docs/http/ngx_http_proxy_module.html. `^~` keeps the usual rule for
  // `.js` files from taking the tracker.
  nginx: (site, to) =>
    [
      `location ^~ ${PATH} {`,
      `    proxy_pass ${to.origin};`,
      ...(to.protocol === 'https:' ? ['    proxy_ssl_server_name on;'] : []),
      `    proxy_set_header Host ${to.host};`,
      `    proxy_set_header ${SITE} ${site};`,
      `    proxy_set_header ${VISITOR} $remote_addr;`,
      '    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;',
      '    proxy_cache off;',
      '}',
    ].join('\n'),
  other: (site, to) => `From: https://${site}${PATH}…
To:   ${to.origin}${PATH}…

Set these headers, also when the visitor sent them:
${SITE}: ${site}
${VISITOR}: the visitor's IP address`,
};

/** The rule to put into the settings of the site's host. */
export const forwardingRule = (host: SiteHost, { site, to }: Forwarding): string =>
  RULES[host](site, new URL(to));

const UNCACHED = `If a rule on your site caches everything, leave ${PATH} out of it.`;

const CHOOSE_CLOUDFLARE = 'Behind Cloudflare, choose Cloudflare above.';

const behindProxy = (server: string) =>
  `Behind another proxy or load balancer, ${server} has to know the visitor’s own address first, or visitors wait for consent more often than needed.`;

const NOTES: Readonly<Record<SiteHost, (site: string) => readonly string[]>> = {
  // The first line of its code says where it goes.
  cloudflare: () => ['It follows Cloudflare’s documentation. We have not tested it ourselves.'],
  vercel: () => [
    'Add it to vercel.json in the root folder of the project, then deploy.',
    'It follows Vercel’s documentation. We have not tested it ourselves.',
  ],
  caddy: (site) => [
    `Add it to the block of ${site} in the Caddyfile, then reload Caddy.`,
    // Caddy runs `try_files` before `handle`.
    `If this block uses try_files, put everything else in it into its own handle { … }. Otherwise the site answers for ${PATH} itself.`,
    CHOOSE_CLOUDFLARE,
    behindProxy('Caddy'),
  ],
  nginx: (site) => [
    `Add it to the server block of ${site}, then reload nginx.`,
    CHOOSE_CLOUDFLARE,
    behindProxy('nginx'),
  ],
  other: () => ['Set this up where your site’s addresses are handled.'],
};

/** Where the rule goes and what to look out for, one short note each. */
export const forwardingNotes = (
  host: SiteHost,
  { site }: Pick<Forwarding, 'site'>,
): readonly string[] => [...NOTES[host](site), UNCACHED];

/** What is being connected: a site (Web analytics) or an app (Product analytics). */
export type Connected = 'site' | 'app';

/** The tag for every page. An app counts only what it names, so its tag says that it is one. */
export const trackerTag = (key: string, what: Connected): string =>
  `<script async src="${PATH}s.js"\n  data-key="${key}"${what === 'app' ? ' data-mode="app"' : ''}></script>`;

/** The call that lets the tracker measure somebody who has to be asked first (ADR-0068). */
export const CONSENT_CALL = 'hx.consent({ analytics: true });';

/** The two changes as a job for an agent. */
export function connectTask({
  what,
  host,
  key,
  ...forward
}: Forwarding & { what: Connected; host: SiteHost; key: string }): string {
  const label = SITE_HOSTS.find((h) => h.value === host)?.label ?? '';
  const notes = forwardingNotes(host, forward).filter((note) => note !== CHOOSE_CLOUDFLARE);
  return `Connect the ${what} ${forward.site} to Wrapt, our analytics. ${
    host === 'other'
      ? 'Find out where it runs and write the rule below in the form its host needs.'
      : `It runs on ${label}.`
  }

1. Forward one path to Wrapt:

${forwardingRule(host, forward)}

${notes.join('\n')}

2. Add this to every page, before the closing head tag:

${trackerTag(key, what)}

3. If the ${what} has a cookie banner, call this when a visitor agrees to analytics:

${CONSENT_CALL}

Change nothing else, and open a pull request.`;
}
