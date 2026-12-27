import { Icon } from '@wrapt/ui';
import { User, Users } from 'lucide-react';
import { EntityChip, useEntity, usePluginEnabled } from '@/shell/sdk';

/** What an entity is called, whatever its module names the field. */
function titleOf(entity: unknown): string | undefined {
  if (typeof entity !== 'object' || entity === null) return undefined;
  const record = entity as Record<string, unknown>;
  for (const key of ['title', 'name', 'full_name']) {
    const value = record[key];
    if (typeof value === 'string' && value !== '') return value;
  }
  return undefined;
}

/**
 * A CRM company (`C-n`) or person (`P-n`) as the shell's entity chip with the name beside the key:
 * the name comes with the row when the server gave it, else the shell resolves it (rule 6: names,
 * never raw ids). Nothing while the CRM plugin is not enabled (PL7): no link, no lookup.
 */
export function CrmChip({ refId, title }: { refId: string; title?: string | undefined }) {
  const crm = usePluginEnabled('crm');
  const entity = useEntity(crm && title === undefined ? refId : '');
  if (!crm) return null;
  return (
    <EntityChip
      refId={refId}
      title={title ?? titleOf(entity.data)}
      icon={<Icon icon={refId.startsWith('P-') ? User : Users} size={12} />}
    />
  );
}
