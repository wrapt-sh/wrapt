import { Icon } from '@wrapt/ui';
import { User, Users } from 'lucide-react';
import { EntityChip, useContact, useEntity, usePluginEnabled } from '@/shell/sdk';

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
 * A company (`C-n`) or person (`P-n`) as the shell's entity chip with the name beside the key: the
 * name comes with the row when the server gave it, else the shell resolves it (rule 6: names, never
 * raw ids). While the CRM is off it opens the contact's panel, or it is the name as text, or nothing
 * without a name.
 */
export function CrmChip({ refId, title }: { refId: string; title?: string | undefined }) {
  const crm = usePluginEnabled('crm');
  const contact = useContact(refId);
  const entity = useEntity(crm && title === undefined ? refId : '');
  const name = title ?? titleOf(entity.data) ?? contact.name ?? undefined;
  if (!contact.opens) return name === undefined ? null : <span className="text-fg-2">{name}</span>;
  return (
    <EntityChip
      refId={refId}
      title={name}
      icon={<Icon icon={refId.startsWith('P-') ? User : Users} size={12} />}
    />
  );
}
