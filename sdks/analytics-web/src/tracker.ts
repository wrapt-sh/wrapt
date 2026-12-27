/** The browser tracker (ADR-0063, plan D2-D8). */

import {
  CONSENT_COOKIE_NAME,
  buildMessage,
  decodeConsentCookie,
  encodeConsentCookie,
  mayUseDevice,
  maySend,
  wireConsent,
  type CallInput,
  type Campaign,
  type Choice,
  type CollectionMode,
  type Context,
  type WraptContext,
  type JsonObject,
  type Message,
  type MessageType,
  type PageContext,
  type WireConsent,
} from '@wrapt/analytics-core';
import { parseCampaign } from './campaign.ts';
import {
  ID_COOKIE,
  SESSION_COOKIE,
  expireCookie,
  readCookie,
  writeConsentMirror,
} from './cookies.ts';
import { resolveEnv, type Env } from './env.ts';
import { LINKER_PARAM, makeToken, verifyToken } from './linker.ts';
import { resolvePolicy } from './policy.ts';
import { STORE_KEY, STORE_MAX, createSender, newEntry, type Entry, type Sender } from './queue.ts';
import type { ConsentOptions, Hx, InitOptions, WebModule, WebModuleHost } from './types.ts';
import { LIBRARY_NAME, VERSION } from './version.ts';

const HELD_MAX = 100;
const RESERVED = [
  '$pageview',
  '$pageleave',
  '$click',
  '$form_submit',
  '$identify',
  '$alias',
  '$groupidentify',
  '$consent',
  '$company_resolved',
];
const SNAKE = /^[a-z][a-z0-9_]*$/;

// History patching is shared per window: one patch, many listeners.
const historyListeners = new WeakMap<object, Set<() => void>>();

function listenHistory(win: Window, fn: () => void): () => void {
  let set = historyListeners.get(win);
  if (!set) {
    const s = new Set<() => void>();
    set = s;
    historyListeners.set(win, s);
    for (const name of ['pushState', 'replaceState'] as const) {
      const orig = win.history[name].bind(win.history) as (...a: unknown[]) => unknown;
      win.history[name] = ((...a: unknown[]) => {
        const r = orig(...a);
        for (const l of [...s]) l();
        return r;
      }) as History[typeof name];
    }
  }
  set.add(fn);
  const owned = set;
  return () => owned.delete(fn);
}

function stripHash(href: string): string {
  const i = href.indexOf('#');
  return i < 0 ? href : href.slice(0, i);
}

export function createTracker(partial: Partial<Env> = {}): Hx {
  const env = resolveEnv(partial);
  const { win } = env;
  const doc = win.document;

  let inited = false;
  let key = '';
  let apiHost = '/_hx';
  let appMode: 'web' | 'app' = 'web';
  let mode: CollectionMode = 'consent_required';
  let policyVersion = 0;
  let choice: Choice = {};
  let epoch = 0;
  let userId: string | undefined;
  let groupId: string | undefined;
  let groups: Record<string, string> = {};
  let adoptedId: string | undefined;
  let debugOn = false;
  let cfg: InitOptions = { key: '' };
  let campaign: Campaign | undefined;
  let adopting: Promise<void> | undefined;
  let deferred: (() => void)[] = [];
  let held: Entry[] = [];
  let stored = false;
  let sender: Sender;
  const changeCbs = new Set<() => void>();
  const cleanups: (() => void)[] = [];
  const moduleApis = new Set<string>();

  // page state
  let currentHref = '';
  let currentReferrer = '';
  let lastPageAt = -Infinity;
  let lastPageUrl = '';
  let stripping = false;
  let engagedMs = 0;
  let visibleSince: number | undefined;
  let maxScroll = 0;
  let leaveSent = false;
  let linkToken: string | undefined;
  let linkTimer: unknown;

  const log = (...a: unknown[]): void => {
    if (debugOn) env.console.debug('[hx]', ...a);
  };
  const warn = (m: string): void => {
    env.console.warn('[hx] ' + m);
  };
  const gpc = (): boolean =>
    (win.navigator as Navigator & { globalPrivacyControl?: boolean }).globalPrivacyControl === true;
  const wire = (c: Choice = choice): WireConsent => wireConsent(mode, c, { gpc: gpc() });
  const may = (c: Choice = choice): boolean => mayUseDevice(mode, c);
  const notify = (): void => {
    for (const cb of [...changeCbs]) {
      try {
        cb();
      } catch (e) {
        log('onChange callback failed', e);
      }
    }
  };

  // ---- identity -----------------------------------------------------------------------------

  const cookieId = (): string | undefined => readCookie(doc, ID_COOKIE);
  const currentId = (): string | undefined => {
    if (!may()) return undefined;
    const c = cookieId();
    if (c) adoptedId = undefined; // the edge established the identity; the linker ID is retired
    return c || adoptedId;
  };

  function purgeDevice(): void {
    const host = win.location.hostname;
    expireCookie(doc, host, ID_COOKIE);
    expireCookie(doc, host, SESSION_COOKIE);
    adoptedId = undefined;
    linkToken = undefined;
    removeStore();
  }

  function removeStore(): void {
    stored = false;
    try {
      env.storage()?.removeItem(STORE_KEY);
    } catch {
      /* ignore */
    }
  }

  function persist(): void {
    if (!may()) return;
    const st = env.storage();
    if (!st) return;
    try {
      const msgs = sender._queue.slice(-STORE_MAX).map((e) => e._msg);
      if (msgs.length === 0) {
        st.removeItem(STORE_KEY);
        stored = false;
      } else {
        st.setItem(STORE_KEY, JSON.stringify(msgs));
        stored = true;
      }
    } catch {
      /* quota or blocked storage */
    }
  }

  function replayStore(): void {
    const st = env.storage();
    if (!st) return;
    try {
      const raw = st.getItem(STORE_KEY);
      st.removeItem(STORE_KEY);
      if (!raw) return;
      const arr: unknown = JSON.parse(raw);
      if (!Array.isArray(arr)) return;
      for (const m of arr.slice(-STORE_MAX)) {
        if (m && typeof m === 'object' && typeof (m as Message).messageId === 'string') {
          const e = newEntry(m as Message);
          e._json = JSON.stringify(m);
          sender._add(e);
        }
      }
    } catch {
      /* corrupt store */
    }
  }

  // ---- messages -----------------------------------------------------------------------------

  function pageContext(
    href: string = win.location.href,
    referrer: string = currentReferrer,
  ): PageContext {
    let u: URL;
    try {
      u = new URL(href, win.location.href);
    } catch {
      u = new URL(win.location.href);
    }
    return {
      path: u.pathname,
      referrer,
      search: u.search,
      title: doc.title,
      url: u.href,
    };
  }

  function build(
    type: MessageType,
    input: CallInput,
    o: { page?: PageContext; evidence?: boolean } = {},
  ): Message {
    const wrapt: WraptContext = { source: appMode };
    if (cfg.namespace) wrapt.namespace = cfg.namespace;
    if (cfg.release) wrapt.release = cfg.release;
    if (cfg.environment) wrapt.environment = cfg.environment;
    if (debugOn) wrapt.debug = true;
    if ((win.navigator as Navigator & { webdriver?: boolean }).webdriver) wrapt.webdriver = true;
    if (o.evidence) wrapt.evidence = true;
    const scr = win.screen as Screen | undefined;
    const context: Context = {
      page: o.page || pageContext(),
      screen: { width: scr?.width || 0, height: scr?.height || 0 },
      locale: win.navigator.language,
    };
    if (campaign) context.campaign = campaign;
    const lookup =
      groupId !== undefined || Object.keys(groups).length > 0
        ? { ...(groupId !== undefined ? { groupId } : {}), groups: { ...groups } }
        : undefined;
    return buildMessage(
      type,
      input,
      {
        library: { name: LIBRARY_NAME, version: VERSION },
        harness: wrapt,
        context,
        groups: lookup,
      },
      { now: env.now, allowAnonymous: true },
    );
  }

  /** Identity and consent snapshot of a message (D5): taken when it is released for sending. */
  function stamp(e: Entry): void {
    e._msg.context.consent = wire();
    if (may()) {
      const id = currentId();
      if (id) e._msg.anonymousId = id;
      else e._epoch = epoch;
    } else {
      delete e._msg.userId;
      delete e._msg.context.groupId;
      delete e._msg.context.groups;
    }
  }

  /** Bootstrap exception: the first serialisation may take an ID that appeared in the same epoch. */
  function finalise(e: Entry): void {
    if (e._epoch !== undefined && e._epoch === epoch && !e._msg.anonymousId && may()) {
      const id = cookieId();
      if (id) e._msg.anonymousId = id;
    }
  }

  function warnName(event: string): void {
    if (!debugOn) return;
    if (event.startsWith('$')) {
      if (!RESERVED.includes(event)) warn(`event name "${event}" is reserved ($-prefix)`);
    } else if (!SNAKE.test(event)) {
      warn(`event name "${event}" should be snake_case`);
    }
  }

  /** Returns false when the call was dropped, so the caller does not remember its identifiers. */
  function emit(type: MessageType, input: CallInput, page?: PageContext): boolean {
    if (!inited) {
      warn('call before init ignored');
      return false;
    }
    if (adopting) {
      deferred.push(() => {
        emit(type, input, page);
      });
      return true;
    }
    const hold = mode === 'consent_required' && choice.analytics === undefined;
    if (!hold) {
      if (!maySend(mode, choice)) {
        log('dropped (no consent)', type);
        return false;
      }
      if ((type === 'identify' || type === 'group') && !may()) {
        log('dropped (identification needs device use)', type);
        return false;
      }
    }
    const msg = build(type, { ...input, userId }, page ? { page } : {});
    const e = newEntry(msg);
    log(type, msg);
    if (hold) {
      held.push(e);
      if (held.length > HELD_MAX) held = held.slice(-HELD_MAX);
      return true;
    }
    stamp(e);
    sender._add(e);
    return true;
  }

  // ---- consent ------------------------------------------------------------------------------

  /** Entry for an already-stamped message, serialised now. */
  function serialiseNow(label: string, msg: Message): Entry {
    const e = newEntry(msg);
    e._json = JSON.stringify(msg);
    log(label, msg);
    return e;
  }

  function queueNow(label: string, msg: Message): void {
    sender._add(serialiseNow(label, msg));
  }

  function emitEvidence(
    prev: Choice,
    next: WireConsent,
    prevWire: WireConsent,
    o: ConsentOptions,
  ): Entry {
    const properties: JsonObject = {
      previous: prevWire as unknown as JsonObject,
      current: next as unknown as JsonObject,
      mode,
      policy_version: policyVersion,
      source: o.source ?? 'api',
    };
    if (o.cmpVersion) properties.cmp_version = o.cmpVersion;
    const prevMay = may(prev);
    const input: CallInput = { event: '$consent', properties };
    const id = prevMay ? currentId() : undefined;
    if (id) input.anonymousId = id;
    if (prevMay && userId) input.userId = userId;
    const msg = build('track', input, { evidence: true });
    msg.context.consent = next;
    // serialised now: the cookies it may need are deleted next; the caller enqueues it after
    // any clearing, so adding it cannot flush ordinary messages under the previous state
    return serialiseNow('$consent', msg);
  }

  function consent(input: Choice, o: ConsentOptions = {}): void {
    if (!inited) {
      warn('consent() before init ignored');
      return;
    }
    const next: Choice = { ...choice };
    for (const k of ['analytics', 'ad_storage', 'ad_user_data', 'ad_personalization'] as const) {
      const v = input[k];
      if (typeof v === 'boolean') next[k] = v;
    }
    if (JSON.stringify(next) === JSON.stringify(choice)) return;
    const prev = choice;
    const prevWire = wire(prev);
    const nextWire = wire(next);
    const evidence =
      JSON.stringify(prevWire) !== JSON.stringify(nextWire)
        ? emitEvidence(prev, nextWire, prevWire, o)
        : undefined;
    choice = next;
    writeConsentMirror(
      doc,
      encodeConsentCookie(next, policyVersion),
      win.location.protocol === 'https:',
    );
    if (prev.analytics !== false && next.analytics === false) {
      sender._clear((e) => e._msg.context.harness?.evidence !== true);
      held = [];
      epoch += 1;
      purgeDevice();
      if (evidence) sender._add(evidence);
    } else {
      if (evidence) sender._add(evidence);
      if (next.analytics === true && held.length > 0) {
        const release = held;
        held = [];
        for (const e of release) {
          stamp(e);
          sender._add(e);
        }
      }
    }
    notify();
  }

  // ---- pages --------------------------------------------------------------------------------

  const visible = (): boolean => doc.visibilityState !== 'hidden';

  function scrollDepth(): number {
    const el = doc.documentElement;
    const total = el.scrollHeight;
    if (!total || total <= 0) return maxScroll;
    const top = win.scrollY || win.pageYOffset || el.scrollTop || 0;
    const pct = Math.round(((top + (win.innerHeight || el.clientHeight || 0)) / total) * 100);
    maxScroll = Math.max(maxScroll, Math.min(100, Math.max(0, pct)));
    return maxScroll;
  }

  function engaged(): number {
    return engagedMs + (visibleSince !== undefined ? env.now() - visibleSince : 0);
  }

  function resetEngagement(): void {
    engagedMs = 0;
    maxScroll = 0;
    visibleSince = visible() ? env.now() : undefined;
    leaveSent = false;
  }

  function sendPageleave(page: PageContext): void {
    if (!inited || leaveSent) return;
    leaveSent = true;
    const properties = { engaged_ms: Math.round(engaged()), scroll_depth: scrollDepth() };
    emit('track', { event: '$pageleave', properties }, page);
  }

  function sendPage(extra?: JsonObject): void {
    const now = env.now();
    const ctx = pageContext(currentHref);
    if (ctx.url === lastPageUrl && now - lastPageAt < 1000) return;
    lastPageUrl = ctx.url || '';
    lastPageAt = now;
    const properties: JsonObject = {
      path: ctx.path,
      url: ctx.url,
      title: ctx.title,
      referrer: ctx.referrer,
      search: ctx.search,
      ...extra,
    };
    emit('page', { properties }, ctx);
  }

  function onRoute(): void {
    if (!inited || stripping) return;
    const href = win.location.href;
    if (!cfg.hashRouting && href !== currentHref && stripHash(href) === stripHash(currentHref)) {
      currentHref = href;
      return;
    }
    if (href === currentHref && env.now() - lastPageAt < 1000) return;
    const old = pageContext(currentHref);
    sendPageleave(old);
    currentReferrer = currentHref;
    currentHref = href;
    resetEngagement();
    sendPage();
  }

  function onHidden(): void {
    if (visibleSince !== undefined) {
      engagedMs += env.now() - visibleSince;
      visibleSince = undefined;
    }
    sendPageleave(pageContext(currentHref));
    unload();
  }

  function onPageHide(): void {
    if (inited) onHidden();
  }

  function onVisibility(): void {
    if (!inited) return;
    if (doc.visibilityState === 'hidden') {
      onHidden();
    } else {
      if (leaveSent) resetEngagement();
      else visibleSince = env.now();
    }
  }

  function unload(): void {
    sender._beacon(() => {
      if (stored) persist();
    });
    persist();
  }

  // ---- linker -------------------------------------------------------------------------------

  function refreshToken(): void {
    const subtle = env.subtle;
    const id = currentId();
    if (!subtle || !id) {
      linkToken = undefined;
      return;
    }
    makeToken(subtle, id, env.now()).then(
      (t) => {
        linkToken = t;
      },
      () => undefined,
    );
  }

  function armLinkTimer(): void {
    linkTimer = env.setTimeout(() => {
      refreshToken();
      armLinkTimer();
    }, 60_000);
  }

  function decorate(ev: Event): void {
    const hosts = cfg.crossDomain || [];
    const target = ev.target as Element | null;
    const a = target?.closest<HTMLAnchorElement>('a[href]');
    if (!a) return;
    if (!linkToken) {
      refreshToken();
      return;
    }
    if (!may() || !currentId()) return;
    let u: URL;
    try {
      u = new URL(a.href, win.location.href);
    } catch {
      return;
    }
    if (!hosts.includes(u.hostname) && !hosts.includes(u.host)) return;
    u.searchParams.set(LINKER_PARAM, linkToken);
    a.href = u.toString();
  }

  function stripLinker(): string | null {
    const u = new URL(win.location.href);
    const raw = u.searchParams.get(LINKER_PARAM);
    if (raw === null && !u.searchParams.has(LINKER_PARAM)) return null;
    u.searchParams.delete(LINKER_PARAM);
    stripping = true;
    try {
      win.history.replaceState(win.history.state, '', u.pathname + u.search + u.hash);
    } finally {
      stripping = false;
    }
    return raw || '';
  }

  // ---- listeners ----------------------------------------------------------------------------

  function on(
    target: EventTarget,
    type: string,
    fn: (e: Event) => void,
    opts?: AddEventListenerOptions | boolean,
  ): void {
    target.addEventListener(type, fn, opts);
    cleanups.push(() => {
      target.removeEventListener(type, fn, opts);
    });
  }

  // ---- modules ------------------------------------------------------------------------------

  const host: WebModuleHost = {
    ids: () => {
      const id = currentId();
      return {
        ...(id ? { anonymousId: id } : {}),
        ...(userId ? { userId } : {}),
        ...(groupId ? { groupId } : {}),
        groups: { ...groups },
      };
    },
    consent: () => wire(),
    mode: () => mode,
    mayUseDevice: () => may(),
    track: (event, props) => {
      hx.track(event, props);
    },
    onChange: (cb) => {
      changeCbs.add(cb);
      return () => changeCbs.delete(cb);
    },
    policyVersion: () => policyVersion,
    inited: () => inited,
    identify: (traits) => {
      emit('identify', { traits });
    },
    send: (type, input) => {
      if (!inited) return;
      const { evidence, ...call } = input;
      const isEvidence = evidence === true || call.context?.harness?.evidence === true;
      if (call.context?.harness) {
        // the tracker's own wrapt context (source, release, ...) always wins
        const ctx = { ...call.context };
        delete ctx.harness;
        call.context = ctx;
      }
      const msg = build(type, call, { evidence: isEvidence });
      queueNow('send (ungated) ' + type, msg);
    },
  };

  function injectModule(file: 'a' | 'f' | 'x'): void {
    if (doc.querySelector(`script[data-hx-module="${file}"]`)) return;
    const s = doc.createElement('script');
    s.async = true;
    s.src = `${apiHost}/${file}.js`;
    s.setAttribute('data-hx-module', file);
    ((doc.head as HTMLElement | null) || doc.documentElement).appendChild(s);
  }

  // ---- public API ---------------------------------------------------------------------------

  const hx: Hx = {
    init(options) {
      if (inited) {
        warn('init called twice; ignored');
        return;
      }
      if (!(options as InitOptions | undefined)?.key) {
        warn('init requires a key');
        return;
      }
      cfg = options;
      key = options.key;
      apiHost = (options.apiHost ?? '/_hx').replace(/\/+$/, '');
      appMode = options.mode ?? 'web';
      const policy = resolvePolicy(options.policy, (win as unknown as { __hxp?: unknown }).__hxp);
      mode = policy.mode;
      policyVersion = policy.version;
      const mirror = decodeConsentCookie(readCookie(doc, CONSENT_COOKIE_NAME));
      choice = mirror ? { ...mirror.choice } : {};
      sender = createSender({
        _env: env,
        _key: key,
        _url: `${apiHost}/e`,
        _debug: () => debugOn,
        _log: log,
        _finalise: finalise,
      });
      sender._onSettled = () => {
        if (stored) persist();
      };
      inited = true;

      if (choice.analytics === false) purgeDevice();
      campaign = parseCampaign(win.location.search);
      currentReferrer = doc.referrer;

      const rawLinker = stripLinker();
      currentHref = win.location.href;
      const subtle = env.subtle;
      if (rawLinker && may() && !cookieId() && subtle) {
        adopting = verifyToken(subtle, rawLinker, env.now()).then((id) => {
          if (id) adoptedId = id;
          adopting = undefined;
          const run = deferred;
          deferred = [];
          for (const f of run) f();
        });
      }

      if (may()) replayStore();

      cleanups.push(listenHistory(win, onRoute));
      on(win, 'popstate', onRoute);
      if (options.hashRouting) on(win, 'hashchange', onRoute);
      on(win, 'pagehide', onPageHide);
      on(doc, 'visibilitychange', onVisibility);
      on(
        win,
        'scroll',
        () => {
          scrollDepth();
        },
        { passive: true },
      );
      on(
        doc,
        'submit',
        (ev) => {
          const form = ev.target as HTMLFormElement | null;
          const id = currentId();
          if (!form || !id) return;
          for (const input of form.querySelectorAll('input[name="hx_anonymous_id"]')) {
            (input as HTMLInputElement).value = id;
          }
        },
        true,
      );
      if ((options.crossDomain?.length ?? 0) > 0) {
        on(doc, 'pointerdown', decorate, true);
        on(doc, 'keydown', decorate, true);
        refreshToken();
        armLinkTimer();
      }

      resetEngagement();
      if (env.loadModules) {
        if (options.autocapture ?? appMode === 'web') injectModule('a');
        if (options.forms ?? appMode === 'web') injectModule('f');
        if (options.flags === true) injectModule('x');
      }
      sendPage();
      notify();
    },

    track(event, props) {
      if (typeof event !== 'string' || event === '') {
        warn('track needs an event name');
        return;
      }
      warnName(event);
      emit('track', { event, ...(props ? { properties: props } : {}) });
    },

    page(props) {
      if (!inited) return;
      currentHref = win.location.href;
      sendPage(props);
    },

    identify(id, traits) {
      if (typeof id !== 'string' || id === '') {
        warn('identify needs a user id');
        return;
      }
      const prev = userId;
      userId = id; // a held message is built before the decision and needs it
      if (!emit('identify', { userId: id, ...(traits ? { traits } : {}) })) userId = prev;
      notify();
    },

    group(type, groupKey, traits) {
      if (!groupKey) {
        warn('group needs a key');
        return;
      }
      if (!emit('group', { type, groupId: groupKey, ...(traits ? { traits } : {}) })) {
        notify();
        return;
      }
      groups = { ...groups, [type]: groupKey };
      if (type === 'account') groupId = groupKey;
      notify();
    },

    consent,

    reset() {
      if (!inited) return;
      if (sender._queue.length > 0) void sender._flush(); // snapshots travel with their messages
      held = []; // pre-consent messages belong to the identity that ended
      epoch += 1;
      userId = undefined;
      groupId = undefined;
      groups = {};
      purgeDevice();
      notify();
    },

    debug(on = true) {
      debugOn = on;
    },

    use(module: WebModule) {
      if (module.api) {
        const name = module.name;
        if (Object.prototype.hasOwnProperty.call(hx, name) && !moduleApis.has(name)) {
          warn(`module name "${name}" collides with an hx method; module ignored`);
          return;
        }
        moduleApis.add(name);
        (hx as unknown as Record<string, unknown>)[name] = module.api;
      }
      module.setup(host);
    },

    async flush() {
      if (!inited) return;
      if (adopting) await adopting;
      await sender._flush();
    },

    destroy() {
      const wasInited = inited;
      for (const c of cleanups.splice(0)) c();
      if (wasInited) sender._destroy();
      if (linkTimer !== undefined) env.clearTimeout(linkTimer);
      inited = false;
    },
  };

  return hx;
}
