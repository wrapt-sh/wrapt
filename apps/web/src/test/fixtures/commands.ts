/**
 * Fixture commands for the tasks module (plan 4.10): a sub-page "Assign to…" with 120 fictional
 * people (to exercise virtualisation in the app palette), a command that is offered to admins
 * only, and one whose `run` rejects (to test that the palette stays open and announces it).
 */
import type { Command, CommandContext } from '@/shell/sdk';

const FIRST = [
  'Maya',
  'Tom',
  'Sofia',
  'Daniel',
  'Priya',
  'Lena',
  'Omar',
  'Ines',
  'Jonas',
  'Amara',
  'Felix',
  'Noor',
];
const LAST = [
  'Lind',
  'Becker',
  'Reyes',
  'Park',
  'Okafor',
  'Novak',
  'Haddad',
  'Moreau',
  'Silva',
  'Tanaka',
];

/** 12 first names times 10 last names: 120 fictional people, `.example` addresses only. */
export const FIXTURE_PEOPLE: readonly { id: string; name: string; email: string }[] = FIRST.flatMap(
  (first, i) =>
    LAST.map((last, j) => ({
      id: (i * LAST.length + j + 1).toString().padStart(3, '0'),
      name: `${first} ${last}`,
      email: `${first.toLowerCase()}.${last.toLowerCase()}@wrapt.example`,
    })),
);

/** Who was assigned, in order; tests read and clear it. */
export const assigned: string[] = [];

export const FIXTURE_ASSIGN_COUNT = FIXTURE_PEOPLE.length;

export function createTaskCommands(ctx: CommandContext): readonly Command[] {
  return [
    {
      id: 'tasks.assign',
      title: 'Assign to…',
      keywords: ['owner', 'person', 'delegate'],
      placeholder: 'Assign to…',
      children: () =>
        FIXTURE_PEOPLE.map((person): Command => ({
          id: `tasks.assign.${person.id}`,
          title: person.name,
          group: person.email,
          run: () => {
            assigned.push(person.name);
          },
        })),
    },
    {
      id: 'tasks.export',
      title: 'Export report',
      keywords: ['download', 'csv'],
      run: () => Promise.reject(new Error('The export service is unavailable')),
    },
    {
      id: 'tasks.audit',
      title: 'Open audit log',
      href: '/tasks',
      when: () => ctx.user.role === 'admin',
    },
  ];
}
