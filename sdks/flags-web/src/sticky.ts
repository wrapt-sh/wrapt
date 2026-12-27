/**
 * Synchronous cookie sticky-bucket service (plan D8). It implements the interface that the engine
 * calls (`getAllAssignmentsSync`, `saveAssignments`) with GrowthBook's document format and cookie
 * naming (`<prefix><attributeName>||<attributeValue>`, a JSON `{attributeName, attributeValue,
 * assignments}` body, name and value percent-encoded), so the cookies match
 * `BrowserCookieStickyBucketService`. It is ours because the vendored class is not exported by
 * `@wrapt/flags-core` and needs a cookie library.
 */

export const STICKY_PREFIX = '_hx_sb_';
const MAX_AGE = 180 * 86_400;

interface StickyDoc {
  attributeName: string;
  attributeValue: string;
  assignments: Record<string, string>;
}

function isDoc(v: unknown): v is StickyDoc {
  if (typeof v !== 'object' || v === null) return false;
  const d = v as Record<string, unknown>;
  return (
    typeof d.attributeName === 'string' &&
    typeof d.attributeValue === 'string' &&
    typeof d.assignments === 'object' &&
    d.assignments !== null
  );
}

export class CookieStickyBucketService {
  constructor(
    private readonly doc: Document,
    private readonly secure: () => boolean,
  ) {}

  private read(name: string): string | undefined {
    let raw = '';
    try {
      raw = this.doc.cookie;
    } catch {
      return undefined;
    }
    for (const part of raw.split(';')) {
      const eq = part.indexOf('=');
      if (eq > 0 && part.slice(0, eq).trim() === name) return part.slice(eq + 1).trim();
    }
    return undefined;
  }

  getAssignmentsSync(attributeName: string, attributeValue: string): StickyDoc | null {
    const raw = this.read(
      encodeURIComponent(`${STICKY_PREFIX}${attributeName}||${attributeValue}`),
    );
    if (raw === undefined) return null;
    try {
      const data: unknown = JSON.parse(decodeURIComponent(raw));
      return isDoc(data) ? data : null;
    } catch {
      return null;
    }
  }

  getAllAssignmentsSync(attributes: Record<string, string>): Record<string, StickyDoc> {
    const docs: Record<string, StickyDoc> = {};
    for (const [name, value] of Object.entries(attributes)) {
      const d = this.getAssignmentsSync(name, value);
      if (d) docs[`${d.attributeName}||${d.attributeValue}`] = d;
    }
    return docs;
  }

  saveAssignments(d: StickyDoc): Promise<void> {
    try {
      this.doc.cookie =
        `${encodeURIComponent(`${STICKY_PREFIX}${d.attributeName}||${d.attributeValue}`)}=` +
        `${encodeURIComponent(JSON.stringify(d))}; Max-Age=${MAX_AGE}; Path=/; SameSite=Lax` +
        (this.secure() ? '; Secure' : '');
    } catch {
      /* cookies blocked */
    }
    return Promise.resolve();
  }

  /** Deletes every sticky cookie (device use stopped, ADR-0068). */
  clear(): void {
    let raw = '';
    try {
      raw = this.doc.cookie;
    } catch {
      return;
    }
    for (const part of raw.split(';')) {
      const name = part.split('=')[0]?.trim();
      if (name?.startsWith(STICKY_PREFIX)) {
        try {
          this.doc.cookie = `${name}=; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/`;
        } catch {
          /* ignore */
        }
      }
    }
  }
}
