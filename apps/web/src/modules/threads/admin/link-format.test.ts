import { describe, expect, it } from 'vitest';
import { clockTime } from '../format';
import { linkNote, linkProblem, linkText, type RunnerLink } from './link-format';

const SINCE = '2026-12-02T08:31:00.000Z';
const link = (over: Partial<RunnerLink>): RunnerLink => ({
  direction: 'wrapt_dials',
  address: '192.168.1.61:8097',
  state: 'connected',
  update: null,
  changed_at: SINCE,
  ...over,
});

describe('the link problem line (mockup rnLinkProblem)', () => {
  it('says which side to update when the link versions differ', () => {
    expect(linkProblem(link({ state: 'version_refused', update: 'wrapt' }))).toBe(
      'Update Wrapt to use this runner',
    );
    expect(linkProblem(link({ state: 'version_refused', update: 'runner' }))).toBe(
      'Update this runner: it uses an older connection version',
    );
    expect(linkProblem(link({ state: 'version_refused', update: null }))).toBe(
      'Update this runner: it uses an older connection version',
    );
  });

  it('names the address Wrapt cannot reach, or the machine when there is none', () => {
    expect(linkProblem(link({ state: 'unreachable' }))).toBe(
      'Wrapt cannot reach 192.168.1.61:8097',
    );
    expect(linkProblem(link({ state: 'unreachable', address: null }))).toBe(
      'Wrapt cannot reach the machine',
    );
  });

  it('tells another key apart by who dials', () => {
    expect(linkProblem(link({ state: 'key_refused' }))).toBe(
      'Another machine answered at 192.168.1.61:8097',
    );
    expect(linkProblem(link({ state: 'key_refused', address: null }))).toBe(
      "Another machine answered at the machine's address",
    );
    expect(linkProblem(link({ state: 'key_refused', direction: 'runner_dials' }))).toBe(
      'A machine with another key tried to connect',
    );
  });

  it('says a reset machine must be paired again', () => {
    expect(linkProblem(link({ state: 'unknown_to_machine' }))).toBe(
      'The machine was reset: pair it again',
    );
  });

  it('waits for a runner that dials, and says nothing when Wrapt dials', () => {
    expect(linkProblem(link({ state: 'waiting', direction: 'runner_dials', address: null }))).toBe(
      'Waiting for the runner to connect',
    );
    expect(linkProblem(link({ state: 'waiting' }))).toBeNull();
  });

  it('says nothing for a connected link or no link', () => {
    expect(linkProblem(link({ state: 'connected' }))).toBeNull();
    expect(linkProblem(null)).toBeNull();
    expect(linkProblem(undefined)).toBeNull();
  });
});

describe('the Link row of the drawer (mockup rnLinkText)', () => {
  it('shows since when a link is connected', () => {
    expect(linkText(link({ state: 'connected' }))).toBe(`Connected since ${clockTime(SINCE)}`);
  });

  it('shows the problem, else Connecting or Waiting for the runner to connect', () => {
    expect(linkText(link({ state: 'unreachable' }))).toBe('Wrapt cannot reach 192.168.1.61:8097');
    expect(linkText(link({ state: 'waiting' }))).toBe('Connecting');
    expect(linkText(link({ state: 'waiting', direction: 'runner_dials', address: null }))).toBe(
      'Waiting for the runner to connect',
    );
  });
});

describe('the drawer note (mockup drawerRunner)', () => {
  it('explains a version refusal from either side', () => {
    expect(linkNote(link({ state: 'version_refused', update: 'wrapt' }))).toEqual({
      lead: 'This runner is newer than Wrapt.',
      rest: 'Update Wrapt, then the runner connects again by itself.',
    });
    expect(linkNote(link({ state: 'version_refused', update: 'runner' }))).toEqual({
      lead: 'Update this runner.',
      rest: 'Run the installer on the machine again; it connects again by itself. Its threads wait until then.',
    });
    expect(linkNote(link({ state: 'version_refused', update: null }))?.lead).toBe(
      'Update this runner.',
    );
  });

  it('names the address and the port Wrapt cannot reach', () => {
    expect(linkNote(link({ state: 'unreachable', address: '192.168.1.73:8097' }))).toEqual({
      lead: 'Wrapt cannot reach 192.168.1.73:8097.',
      rest: 'Check that the machine is on and on this network, and that port 8097 is open. Wrapt keeps trying. Running threads keep running.',
    });
  });

  it('drops the port clause without an address', () => {
    expect(linkNote(link({ state: 'unreachable', address: null }))).toEqual({
      lead: 'Wrapt cannot reach the machine.',
      rest: 'Check that the machine is on and on this network. Wrapt keeps trying. Running threads keep running.',
    });
  });

  it('explains another key and a reset machine', () => {
    expect(linkNote(link({ state: 'key_refused' }))).toEqual({
      lead: 'The machine at this address is not the one you paired.',
      rest: 'Wrapt sends it nothing. If the machine was reinstalled, pair it again and replace this runner.',
    });
    expect(linkNote(link({ state: 'unknown_to_machine' }))).toEqual({
      lead: 'The machine was reset and no longer has this pairing.',
      rest: 'Pair it again and choose this runner under “Replace an existing runner”; its threads continue there.',
    });
  });

  it('waits for the runner without a bold lead, and has no note otherwise', () => {
    expect(linkNote(link({ state: 'waiting', direction: 'runner_dials', address: null }))).toEqual({
      lead: '',
      rest: 'Waiting for the runner to connect.',
    });
    expect(linkNote(link({ state: 'waiting' }))).toBeNull();
    expect(linkNote(link({ state: 'connected' }))).toBeNull();
    expect(linkNote(null)).toBeNull();
  });
});
