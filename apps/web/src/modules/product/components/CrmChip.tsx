import { Icon } from '@wrapt/ui';
import { Users } from 'lucide-react';
import { EntityLink, usePluginEnabled } from '@/shell/sdk';

/**
 * A CRM company (`C-n`) as the mockup's chip (`chip(c)`): the people icon and the company's name,
 * no key (rule 6: names, never raw ids). The server gives the name with the row, so no second
 * read is needed; the link still opens the company by its key.
 */
export function CrmChip({ refId, title }: { refId: string; title: string }) {
  // The link opens a CRM page: nothing while that plugin is not enabled (PL7).
  if (!usePluginEnabled('crm')) return null;
  return (
    <EntityLink
      refId={refId}
      className="inline-flex h-5.5 max-w-full items-center gap-1.5 rounded-md border border-line-2 bg-surface px-1.75 align-middle text-sm leading-none whitespace-nowrap text-fg hover:bg-hover"
    >
      <span className="inline-flex shrink-0 text-fg-3">
        <Icon icon={Users} size={12} />
      </span>
      <span className="max-w-65 truncate">{title}</span>
    </EntityLink>
  );
}
