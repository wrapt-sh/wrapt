/**
 * The slice of `window.location` that boot, sign-out and the mock sign-in use. Injected so tests
 * can follow a navigation (by booting again at the new URL) instead of leaving the page.
 */
export interface LocationAdapter {
  readonly href: string;
  readonly pathname: string;
  readonly search: string;
  readonly hash: string;
  /** Navigates and keeps the current entry in history. */
  assign: (url: string) => void;
  /** Navigates and replaces the current entry. */
  replace: (url: string) => void;
  /** Reloads the document at the current URL, fragment included (`assign(href)` would only move to the fragment). */
  reload: () => void;
}

/** The real `window.location`. */
export function browserLocation(): LocationAdapter {
  return {
    get href() {
      return window.location.href;
    },
    get pathname() {
      return window.location.pathname;
    },
    get search() {
      return window.location.search;
    },
    get hash() {
      return window.location.hash;
    },
    assign: (url) => {
      window.location.assign(url);
    },
    replace: (url) => {
      window.location.replace(url);
    },
    reload: () => {
      window.location.reload();
    },
  };
}

/** A fake that records navigations; `url` is a path or absolute URL. Used by tests and journeys. */
export function createFakeLocation(url: string): LocationAdapter & {
  navigations: { kind: 'assign' | 'replace' | 'reload'; url: string }[];
} {
  const parsed = new URL(url, 'http://app.example');
  const navigations: { kind: 'assign' | 'replace' | 'reload'; url: string }[] = [];
  return {
    href: parsed.href,
    pathname: parsed.pathname,
    search: parsed.search,
    hash: parsed.hash,
    navigations,
    assign: (target) => {
      navigations.push({ kind: 'assign', url: target });
    },
    replace: (target) => {
      navigations.push({ kind: 'replace', url: target });
    },
    reload: () => {
      navigations.push({ kind: 'reload', url: parsed.href });
    },
  };
}

let current: LocationAdapter | undefined;

/** The location adapter of the running app: what `boot` was given, or the real one. */
export function appLocation(): LocationAdapter {
  return (current ??= browserLocation());
}

/** Boot registers its adapter so code outside it (sign-out) navigates the same way. */
export function setAppLocation(location: LocationAdapter | undefined): void {
  current = location;
}
