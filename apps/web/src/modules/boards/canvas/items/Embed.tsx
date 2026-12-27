import { isHttpUrl, urlHost } from '@wrapt/board-engine';
import { Icon } from '@wrapt/ui';
import { Link } from 'lucide-react';
import { stringData } from '../item-style';
import { useEmbedStatus } from '../ui-hooks';
import { ItemBox, type ItemViewProps } from './Item';

/**
 * An embed card (mockup `.bi-embed`): the link of a web page. With a preview (`d.title`, loaded by
 * a person through "Load preview", or by placing the card or pasting the link) it shows the site
 * name, title and description; without one, only the host name. A preview that could not be
 * loaded says so. Drawing the card never fetches anything (ADR-0057): the text comes from the
 * item's data, which an agent can only fill with what it writes itself.
 */
export function Embed(view: ItemViewProps) {
  const { item } = view;
  const url = stringData(item, 'url');
  const host = isHttpUrl(url) ? urlHost(url) : 'Embed';
  const title = stringData(item, 'title');
  const description = stringData(item, 'description');
  const site = stringData(item, 'site');
  const status = useEmbedStatus(item.id);
  const unavailable = status === 'unavailable';
  const full = title !== '' && !unavailable;
  const cardClass = [
    'bi-card flex flex-col justify-start gap-1.5 overflow-hidden rounded-lg border bg-surface px-3 py-2.5 shadow-sm',
    unavailable ? 'unavail border-dashed border-line-2' : 'border-line-2',
    full ? '' : 'hostonly',
  ].join(' ');
  const hostClass = [
    'bi-ct font-mono text-[13.5px]/[1.35] font-medium',
    unavailable ? 'text-fg-3' : 'text-fg',
  ].join(' ');
  return (
    <ItemBox
      view={view}
      type="embed"
      label={`Link: ${title === '' ? host : title}`}
      className={cardClass}
    >
      {full ? (
        <>
          <div className="bi-site text-[10.5px] font-semibold tracking-[.06em] text-fg-3 uppercase">
            {site === '' ? host : site}
          </div>
          <div className="bi-ct text-[13.5px]/[1.35] font-medium text-fg">{title}</div>
          {description !== '' && (
            <div className="bi-desc line-clamp-3 text-[12px]/[1.4] text-fg-2">{description}</div>
          )}
        </>
      ) : (
        <>
          <div className={hostClass}>{host}</div>
          {unavailable && <div className="bi-desc text-[12px] text-fg-3">Preview unavailable</div>}
          {status === 'loading' && (
            <div className="bi-desc text-[12px] text-fg-3">Loading preview…</div>
          )}
        </>
      )}
      <div className="bi-host mt-auto flex min-w-0 items-center gap-[5px] font-mono text-[11.5px] text-fg-3">
        <Icon icon={Link} size={13} className="flex-none" />
        <span className="truncate">{full ? host : url}</span>
      </div>
    </ItemBox>
  );
}
