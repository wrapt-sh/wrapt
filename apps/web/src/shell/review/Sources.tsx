import { EntityChip } from '@/shell/entity/EntityChip';
import type { Proposal } from './api';

export function Sources({ sources }: { sources: Proposal['sources'] }) {
  if (!sources?.length) return null;
  return (
    <section aria-label="Sources" className="space-y-2">
      <h3 className="text-sm font-medium text-fg-2">Sources</h3>
      <ul className="space-y-2 text-sm">
        {sources.map((source, index) => {
          let url: URL | undefined;
          try {
            const parsed = new URL(source.url ?? '');
            if (parsed.protocol === 'https:' || parsed.protocol === 'http:') url = parsed;
          } catch {
            /* Untrusted malformed URLs stay text. */
          }
          return (
            <li key={index} className="space-y-1 break-words">
              {url ? (
                <>
                  <a
                    className="text-accent-ink underline underline-offset-2"
                    href={url.href}
                    title={url.href}
                    target="_blank"
                    rel="noopener noreferrer nofollow"
                  >
                    {source.label || url.host}
                  </a>
                  <span className="text-fg-2"> · {url.host}</span>
                </>
              ) : (
                <span>
                  {source.label}
                  {source.url ? ` · ${source.url}` : ''}
                </span>
              )}
              {source.ref && (
                <div>
                  <EntityChip refId={source.ref} />
                </div>
              )}
              {source.quote && (
                <blockquote className="border-l-2 border-line-2 pl-2 whitespace-pre-wrap text-fg-2">
                  {source.quote}
                </blockquote>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
