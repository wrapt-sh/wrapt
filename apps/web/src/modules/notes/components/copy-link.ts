import { notify } from '@/shell/sdk';

/** The link to a page (NTS-FR-01): `<origin>/notes/N-4`. */
export const pageUrl = (key: string): string => `${window.location.origin}/notes/${key}`;

/** Copies the page's link and says so (the palette's "Link copied"). */
export function copyPageLink(key: string): void {
  void navigator.clipboard.writeText(pageUrl(key)).then(
    () => {
      notify({ title: 'Link copied' });
    },
    () => {
      notify({ title: 'Could not copy the link', description: pageUrl(key) });
    },
  );
}

/** Downloads the page as Markdown (`GET /api/v1/notes/{key}/export`, a cookie-authenticated link). */
export function exportMarkdown(key: string): void {
  const link = document.createElement('a');
  link.href = `/api/v1/notes/${key}/export`;
  link.download = `${key}.md`;
  document.body.append(link);
  link.click();
  link.remove();
}
