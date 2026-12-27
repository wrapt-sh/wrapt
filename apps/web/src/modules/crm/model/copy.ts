import type { DealCard } from '../types';

/** The part of a card a copy reads. */
type Copyable = Pick<DealCard, 'deal' | 'company_name'>;

/** Absolute `/crm/deals/{key}` URL for an origin such as `https://wrapt.example`. */
export function dealUrl(key: string, origin: string): string {
  return `${origin.replace(/\/+$/, '')}/crm/deals/${encodeURIComponent(key)}`;
}

/** Absolute `/crm/companies/{key}` URL for an origin. */
export function companyUrl(key: string, origin: string): string {
  return `${origin.replace(/\/+$/, '')}/crm/companies/${encodeURIComponent(key)}`;
}

export const copyKey = (card: Pick<Copyable, 'deal'>): string => card.deal;
export const copyCompanyName = (card: Pick<Copyable, 'company_name'>): string => card.company_name;

const escapeMarkdown = (text: string): string => text.replace(/([\\[\]])/g, '\\$1');
const escapeHtml = (text: string): string =>
  text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

/** Markdown link `[Company](url)`; brackets in the name are escaped. */
export function copyAsLink(card: Pick<Copyable, 'company_name'>, url: string): string {
  return `[${escapeMarkdown(card.company_name)}](${url})`;
}

/** The same link as an HTML anchor, for the `text/html` flavour of the clipboard. */
export function copyAsHtmlLink(card: Pick<Copyable, 'company_name'>, url: string): string {
  return `<a href="${escapeHtml(url)}">${escapeHtml(card.company_name)}</a>`;
}

export const COPY_FAILED = 'Could not copy';

/** Writes `text`, and `html` too when the browser can; resolves `'Copied'` or the failure text. */
export async function writeClipboard(text: string, html?: string): Promise<string> {
  try {
    if (html !== undefined && typeof ClipboardItem !== 'undefined') {
      await navigator.clipboard.write([
        new ClipboardItem({
          'text/plain': new Blob([text], { type: 'text/plain' }),
          'text/html': new Blob([html], { type: 'text/html' }),
        }),
      ]);
    } else {
      await navigator.clipboard.writeText(text);
    }
    return 'Copied';
  } catch {
    return COPY_FAILED;
  }
}
