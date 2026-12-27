import { describe, expect, it } from 'vitest';
import {
  canDeleteVersion,
  canWriteVersions,
  itemsLabel,
  restoreSummary,
  versionNameProblem,
  versionTitle,
} from './model';

describe('versions model', () => {
  it('requires a name of 1 to 255 characters', () => {
    expect(versionNameProblem('Draft')).toBeUndefined();
    expect(versionNameProblem('x'.repeat(255))).toBeUndefined();
    expect(versionNameProblem('   ')).toMatch(/name/);
    expect(versionNameProblem('x'.repeat(256))).toMatch(/255/);
  });

  it('titles a named version by its name and any other as Automatic', () => {
    expect(versionTitle({ kind: 'manual', label: 'Draft' })).toBe('Draft');
    expect(versionTitle({ kind: 'auto', label: null })).toBe('Automatic');
    expect(versionTitle({ kind: 'auto' })).toBe('Automatic');
  });

  it('counts items and summarises a restore', () => {
    expect(itemsLabel(1)).toBe('1 item');
    expect(itemsLabel(12)).toBe('12 items');
    expect(restoreSummary('Draft', { version_id: 'v', restored: 1, changed: 2, removed: 3 })).toBe(
      '“Draft”: 1 restored, 2 changed, 3 removed.',
    );
  });

  it('lets editors and owners write, editors and owners delete (as the backend), and only named versions', () => {
    expect(canWriteVersions('viewer')).toBe(false);
    expect(canWriteVersions('commenter')).toBe(false);
    expect(canWriteVersions('editor')).toBe(true);
    expect(canWriteVersions('owner')).toBe(true);
    expect(canDeleteVersion('owner', { kind: 'manual' })).toBe(true);
    expect(canDeleteVersion('owner', { kind: 'auto' })).toBe(false);
    expect(canDeleteVersion('editor', { kind: 'manual' })).toBe(true);
    expect(canDeleteVersion('editor', { kind: 'auto' })).toBe(false);
    expect(canDeleteVersion('commenter', { kind: 'manual' })).toBe(false);
    expect(canDeleteVersion('viewer', { kind: 'manual' })).toBe(false);
    expect(canDeleteVersion(undefined, { kind: 'manual' })).toBe(false);
  });
});
