import { Icon } from '@wrapt/ui';
import { FileText, RefreshCw, SquareCheck, SquareTerminal, User, Users, Video } from 'lucide-react';
import { EntityChip, useEntity } from '@/shell/sdk';

function kindIcon(ref: string) {
  if (ref.startsWith('TH-')) return SquareTerminal;
  if (ref.startsWith('T-')) return SquareCheck;
  if (ref.startsWith('M-')) return Video;
  if (ref.startsWith('N-')) return FileText;
  if (ref.startsWith('C-')) return Users;
  if (ref.startsWith('P-')) return User;
  if (ref.startsWith('L-')) return RefreshCw;
  return null;
}

/** What an entity is called, whatever its module names the field. */
export function titleOf(entity: unknown): string | undefined {
  if (typeof entity !== 'object' || entity === null) return undefined;
  const record = entity as Record<string, unknown>;
  for (const key of ['title', 'name', 'full_name']) {
    const value = record[key];
    if (typeof value === 'string' && value !== '') return value;
  }
  return undefined;
}

/**
 * A reference as a chip with the entity's name, resolved through the shell (the owning module's
 * entity query), so the screen shows "Follow up with Kestrel", never a bare id (rule 6).
 */
export function NamedChip({
  refId,
  title: known,
  className,
}: {
  refId: string;
  /** The name when the caller already has it (a row of a list); otherwise it is resolved. */
  title?: string;
  className?: string;
}) {
  const entity = useEntity(known === undefined ? refId : '');
  const glyph = kindIcon(refId);
  const title = known ?? titleOf(entity.data);
  return (
    <EntityChip
      refId={refId}
      title={title}
      {...(className === undefined ? {} : { className })}
      icon={glyph ? <Icon icon={glyph} size={12} /> : undefined}
    />
  );
}
