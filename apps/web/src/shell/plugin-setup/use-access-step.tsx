import type { DataClass } from '@wrapt/api-client/platform';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { StepUpPrompt, isStepUpRequired } from '../auth/StepUp';
import { everyUserQuery, grantsQuery } from '../admin/queries';
import { useShellServices } from '../services';
import { CardChoices } from '../setup/look/choices';
import { IconBox, Line } from '../setup/look/parts';
import { grantClass } from './access';
import { SetupCheck, SetupChecks, SetupHead, SetupPanel } from './parts';
import type { SetupStep } from './SetupFrame';

type Who = 'me' | 'some';

const names = (list: readonly string[]): string =>
  list.length < 2
    ? (list[0] ?? '')
    : `${list.slice(0, -1).join(', ')} and ${list[list.length - 1] ?? ''}`;

export interface AccessStepProps {
  dataClass: DataClass;
  /** The question. */
  title: string;
  /** What the access covers, in one sentence. */
  line: string;
  /** Why it was given, for the list in Admin › Grants. */
  reason: string;
}

/**
 * "Who may see it?" for the numbers of a data class (mockup `PS.revenue`, ADR-0009): the
 * administrator gives access to themselves and to people they pick. It never takes access away.
 * `step` is null while the people are read, all of them (`pending`), and when there is nothing to
 * decide: the person has access already, and so has everybody else who can get it.
 */
export function useAccessStep({ dataClass, title, line, reason }: AccessStepProps): {
  pending: boolean;
  step: SetupStep | null;
} {
  const { api, user } = useShellServices();
  const users = useQuery({ ...everyUserQuery(api), retry: false });
  const grants = useQuery({ ...grantsQuery(api), retry: false });
  const [who, setWho] = useState<Who>('me');
  const [picked, setPicked] = useState<ReadonlySet<string>>(new Set());
  const [confirm, setConfirm] = useState(false);

  if (users.isPending || grants.isPending) return { pending: true, step: null };
  const unknown = users.data === undefined || grants.data === undefined;
  const having = new Set(
    (grants.data?.items ?? []).filter((g) => g.data_class === dataClass).map((g) => g.user_id),
  );
  // A guest never sees numbers, so nobody can give a guest access here.
  const others = (users.data?.items ?? []).filter(
    (p) => p.id !== user.id && p.status === 'active' && p.role !== 'guest',
  );
  const already = others.filter((p) => having.has(p.id));
  const without = others.filter((p) => !having.has(p.id));
  const mine = having.has(user.id) || user.dataClasses?.includes(`dc:${dataClass}`) === true;
  if (!unknown && mine && without.length === 0) return { pending: false, step: null };

  const choice: Who = without.length === 0 ? 'me' : who;
  const chosen = choice === 'some' ? without.filter((p) => picked.has(p.id)) : [];
  return {
    pending: false,
    step: {
      id: 'access',
      label: 'Access',
      content: (
        <>
          <SetupHead title={title}>{line}</SetupHead>
          <CardChoices<Who>
            label={title}
            value={choice}
            onChange={setWho}
            options={[
              {
                value: 'me',
                icon: <IconBox name="person" />,
                title: 'Only me',
                line: 'You can add people later in Admin › Grants.',
              },
              {
                value: 'some',
                icon: <IconBox name="team" />,
                title: 'Me and chosen people',
                line: 'Pick them below.',
                disabled: without.length === 0,
              },
            ]}
          />
          {choice === 'some' ? (
            <SetupPanel gap>
              <SetupChecks label="Chosen people">
                {without.map((person) => (
                  <SetupCheck
                    key={person.id}
                    title={person.display_name}
                    checked={picked.has(person.id)}
                    onChange={(on) => {
                      const next = new Set(picked);
                      if (on) next.add(person.id);
                      else next.delete(person.id);
                      setPicked(next);
                    }}
                  />
                ))}
              </SetupChecks>
            </SetupPanel>
          ) : null}
          <Line tone="faint">
            {unknown
              ? 'The other people cannot be read right now. '
              : already.length > 0
                ? `Has access already: ${names(already.map((p) => p.display_name))}. `
                : ''}
            Everybody else sees the page, but no numbers.
          </Line>
          {confirm ? (
            <StepUpPrompt
              onDismiss={() => {
                setConfirm(false);
              }}
            />
          ) : null}
        </>
      ),
      waiting: choice === 'some' && chosen.length === 0,
      describe: (error) => (isStepUpRequired(error) ? null : undefined),
      onNext: async () => {
        setConfirm(false);
        try {
          // The person comes last: their own access is what makes the page load again.
          for (const person of [...chosen.map((p) => p.id), ...(mine ? [] : [user.id])])
            await grantClass(api, person, dataClass, reason);
        } catch (error) {
          setConfirm(isStepUpRequired(error));
          throw error;
        } finally {
          void invalidateQueries({ queryKey: grantsQuery(api).queryKey });
        }
        return mine ? undefined : 'reload';
      },
    },
  };
}
