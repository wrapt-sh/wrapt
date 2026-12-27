import { describe, expect, it } from 'vitest';
import { personNameProblem, teamNameProblem } from './names';

describe('names the server takes', () => {
  it('asks for a name', () => {
    expect(personNameProblem('  ')).toBe('Type your name.');
    expect(teamNameProblem('')).toBe("Type your team's name.");
  });

  it('counts characters as the server does, without the spaces around', () => {
    expect(personNameProblem(` ${'é'.repeat(100)} `)).toBeNull();
    expect(personNameProblem('é'.repeat(101))).toBe('Use at most 100 characters.');
    expect(teamNameProblem('\u{1F600}'.repeat(80))).toBeNull();
    expect(teamNameProblem('a'.repeat(81))).toBe('Use at most 80 characters.');
  });

  it('refuses control characters', () => {
    expect(personNameProblem('Maya\tLind')).toBe('Use letters, numbers and signs only.');
  });
});
