/* Wrapt service worker (ADR-0116, OS3e). A classic script with no build step of its own: the
 * build plugin (vite-pwa.ts) fills in the two placeholders below. It caches the app shell and the
 * hashed build assets only: install stores `/` and the first screen's files (the injected list);
 * every other hashed asset is stored the first time it is fetched. Nothing under /api/ or /auth/, nothing with an Authorization header,
 * nothing cross-origin and no response to a navigation is ever stored, so no cache holds personal
 * data. A new worker takes over only when the tabs close (it never forces an early takeover).
 * Server push (OS3f) only displays the JSON payload and opens a same-origin link on click; it
 * fetches nothing. */
'use strict';

const PRECACHE = /* __PRECACHE__ */ [];
const VERSION = '__VERSION__';
const PREFIX = 'wrapt-shell-';
const CACHE = PREFIX + VERSION;
const SHELL = '/';
/** Hashed Vite output: a name that ends in a content hash never changes its bytes. */
const HASHED_ASSET = /^\/assets\/.*-[\w-]{8,}\.(?:js|css|woff2)$/;

/** Only a complete, same-origin 200 is worth keeping (never opaque, partial or error responses). */
function storable(response) {
  return response.status === 200 && response.type === 'basic';
}

/**
 * Fetches `url` and stores it; rejects (failing the install) when it is not storable. The shell is
 * revalidated (a cached `index.html` could name the assets of another build); a hashed asset never
 * changes its bytes, so the HTTP cache may answer it.
 */
async function precache(cache, url) {
  const response = await (url === SHELL ? fetch(url, { cache: 'no-cache' }) : fetch(url));
  if (!storable(response))
    throw new Error('sw: cannot precache ' + url + ' (' + response.status + ')');
  await cache.put(url, response);
}

self.addEventListener('install', (event) => {
  const assets = PRECACHE.filter((path) => HASHED_ASSET.test(path));
  event.waitUntil(
    caches
      .open(CACHE)
      .then((cache) => Promise.all([SHELL, ...assets].map((url) => precache(cache, url)))),
  );
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((names) =>
        Promise.all(
          names
            .filter((name) => name.startsWith(PREFIX) && name !== CACHE)
            .map((name) => caches.delete(name)),
        ),
      ),
  );
});

self.addEventListener('fetch', (event) => {
  const request = event.request;
  if (request.method !== 'GET') return;
  if (request.headers.has('Authorization')) return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  if (/^\/(?:api|auth)(?:\/|$)/.test(url.pathname)) return;

  if (request.mode === 'navigate') {
    // Network first; offline falls back to the shell stored at install. A navigation response is
    // never written back, so this worker's shell always matches its own hashed assets.
    event.respondWith(
      fetch(request).catch(() =>
        caches
          .open(CACHE)
          .then((cache) => cache.match(SHELL))
          .then((shell) => shell || Response.error()),
      ),
    );
    return;
  }

  if (HASHED_ASSET.test(url.pathname)) {
    event.respondWith(
      caches.open(CACHE).then(async (cache) => {
        const hit = await cache.match(url.pathname);
        if (hit) return hit;
        const response = await fetch(request);
        if (storable(response)) await cache.put(url.pathname, response.clone());
        return response;
      }),
    );
  }
  // Everything else goes straight to the network and is never stored.
});

const GENERIC_TITLE = 'Wrapt';
const GENERIC_BODY = 'New activity in Wrapt';

/** Reads the push payload `{v, title, body, url, tag}`; any bad or empty data gives the generic text. */
function pushPayload(event) {
  let data = null;
  try {
    data = event.data ? event.data.json() : null;
  } catch {
    data = null;
  }
  const text = (value, fallback) =>
    typeof value === 'string' && value.length > 0 ? value : fallback;
  if (data === null || typeof data !== 'object') data = {};
  return {
    title: text(data.title, GENERIC_TITLE),
    body: text(data.body, GENERIC_BODY),
    url: typeof data.url === 'string' ? data.url : '/',
    tag: text(data.tag, 'wrapt'),
  };
}

/** A same-origin path (with query and hash) for `raw`; anything else, or malformed, is `/`. */
function safePath(raw) {
  try {
    const url = new URL(raw, self.location.origin);
    if (url.origin !== self.location.origin) return '/';
    return url.pathname + url.search + url.hash;
  } catch {
    return '/';
  }
}

self.addEventListener('push', (event) => {
  const payload = pushPayload(event);
  event.waitUntil(
    self.registration.showNotification(payload.title, {
      body: payload.body,
      tag: payload.tag,
      icon: '/icon-192.png',
      data: { url: safePath(payload.url) },
    }),
  );
});

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const data = event.notification.data;
  const path = safePath(data && typeof data.url === 'string' ? data.url : '/');
  event.waitUntil(
    self.clients.matchAll({ type: 'window', includeUncontrolled: true }).then((windows) => {
      const open = windows.find((client) => {
        try {
          return new URL(client.url).origin === self.location.origin;
        } catch {
          return false;
        }
      });
      if (open) {
        return open.navigate(path).then(
          (client) => (client || open).focus(),
          () => open.focus(),
        );
      }
      return self.clients.openWindow(path);
    }),
  );
});
