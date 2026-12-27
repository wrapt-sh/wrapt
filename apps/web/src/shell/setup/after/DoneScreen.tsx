import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useShellServices } from '@/shell/services';
import { stepSection } from '../destinations';
import { Fact, Head } from '../look/parts';
import { Nav } from '../look/Shell';
import { factsQuery, stillLooking } from './facts';

/** A fact that is still missing, with the page that adds it. */
const NotYet = ({ step, page, onLeave }: { step: string; page: string; onLeave: () => void }) => (
  <>
    <span className="ob3-later">Not yet</span> ·{' '}
    <Link to="/admin/$section" params={{ section: stepSection(step) }} onClick={onLeave}>
      {page}
    </Link>
  </>
);

/** OpenCode's models on the computer Wrapt runs on; they need no account. */
const LOCAL_MODELS = 'OpenCode with local models';

const capital = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);

const hostOf = (origin: string): string => {
  try {
    return new URL(origin).host;
  } catch {
    return origin;
  }
};

export interface DoneScreenProps {
  /** "this Mac". */
  here: string;
  /** Wrapt is left for one of the app's pages. */
  onLeave: () => void;
  onOpen: () => void;
}

/** "Wrapt is ready": what the server has now, and the way in. Setup is complete already. */
export function DoneScreen({ here, onLeave, onOpen }: DoneScreenProps) {
  const { api } = useShellServices();
  const query = factsQuery(api);
  // Every read renders again, also one that brings the same facts: Done counts them.
  const facts = useQuery({
    ...query,
    retry: false,
    notifyOnChangeProps: ['data', 'dataUpdatedAt'],
  }).data;
  const reads = useQueryClient().getQueryState(query.queryKey)?.dataUpdateCount ?? 0;
  const looking = stillLooking(facts, reads);
  const solo = facts?.use === 'solo';
  const team = facts?.use === 'team';
  const host = facts?.origin === undefined ? null : hostOf(facts.origin);
  return (
    <>
      <Head mark="check" title="Wrapt is ready">
        {solo || host === null ? (
          'Start with a thread: tell an agent what you need.'
        ) : team ? (
          <>
            Your team&apos;s Wrapt runs at <span className="mono">{host}</span>.
          </>
        ) : (
          <>
            Open it here, or in a browser or on your phone at <span className="mono">{host}</span>.
          </>
        )}
      </Head>
      {facts === undefined ? (
        <p role="status" className="ob3-note">
          Reading what is set up…
        </p>
      ) : (
        <div className="ob3-facts">
          <Fact icon={solo ? 'laptop' : 'server'} label="Wrapt runs on">
            {solo ? capital(here) : (host ?? 'This server')}
          </Fact>
          {facts.runner === undefined ? null : (
            <Fact icon="agents" label="Agents work">
              {facts.runner === null ? (
                <NotYet step="runner" page="Admin › Runners" onLeave={onLeave} />
              ) : facts.runner.kind === 'host' ? (
                `In folders on ${solo ? here : 'this server'}`
              ) : (
                `On ${facts.runner.name}`
              )}
            </Fact>
          )}
          {facts.agents === undefined ? null : (
            <Fact icon="link" label="AI accounts">
              {facts.localModels?.here === true ? (
                [...facts.agents.filter((name) => name !== 'OpenCode'), LOCAL_MODELS].join(', ')
              ) : facts.agents.length === 0 && looking ? (
                <span className="ob3-later">Looking for local models</span>
              ) : facts.agents.length === 0 ? (
                <NotYet step="ai" page="Admin › AI accounts" onLeave={onLeave} />
              ) : (
                facts.agents.join(', ')
              )}
            </Fact>
          )}
          {facts.project === undefined ? null : (
            <Fact icon="repo" label="Project">
              {facts.project.name}
              {facts.project.repos === 0
                ? ''
                : ` · ${String(facts.project.repos)} ${facts.project.repos === 1 ? 'repository' : 'repositories'}`}
            </Fact>
          )}
          {team && facts.invited !== undefined ? (
            <Fact icon="team" label="People">
              {facts.invited === 0 ? 'Only you so far' : `${String(facts.invited)} invited`}
            </Fact>
          ) : null}
        </div>
      )}
      <Nav next="Open Wrapt" onNext={onOpen} />
    </>
  );
}
