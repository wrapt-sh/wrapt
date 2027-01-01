import { PersonName } from '@/shell/people/PersonName';
import { usePluginName } from '@/shell/plugins/use-enabled-plugins';
import type { Proposal } from './api';

/** The server's own user, whom a plugin names when it works for nobody. */
const NOBODY = '00000000-0000-7000-8000-000000000001';

/**
 * Who proposed it, when that was neither a person nor an agent. A plugin may propose something for a
 * person who knows nothing of it, so both are named: nobody should approve it as that person's own.
 */
export function IntegrationLabel({
  actor,
}: {
  actor: Extract<Proposal['proposer'], { type: 'integration' }>;
}) {
  const plugin = actor.integration.startsWith('plugin:') ? actor.integration.slice(7) : null;
  const name = usePluginName(plugin ?? '');
  if (plugin === null) return <span>{actor.integration}</span>;
  return (
    <span>
      {name} plugin
      {actor.user_id !== NOBODY && (
        <>
          {' '}
          for <PersonName userId={actor.user_id} />
        </>
      )}
    </span>
  );
}
