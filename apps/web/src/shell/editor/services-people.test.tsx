import { waitFor } from '@testing-library/react';
import type { EditorHostServices } from '@wrapt/editor';
import { afterEach, describe, expect, it } from 'vitest';
import { setModuleApi } from '@/data/module-api';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mountComments, setupCommentTests } from '../comments/test-helpers';
import { useEditorServices } from './services';

setupCommentTests();
afterEach(() => {
  setModuleApi(undefined);
});

async function start(): Promise<EditorHostServices> {
  let captured: EditorHostServices | undefined;
  function Probe() {
    captured = useEditorServices();
    return null;
  }
  const app = await mountComments(<Probe />);
  setModuleApi(app.services.api);
  await waitFor(() => {
    expect(captured).toBeDefined();
  });
  return captured as EditorHostServices;
}

describe('useEditorServices().searchPeople', () => {
  it('returns PersonSuggestions from the people directory', async () => {
    const services = await start();
    const tom = MOCK_USERS.find((entry) => entry.user.handle === '@tom')?.user;
    const result = await services.searchPeople('tom', new AbortController().signal);
    expect(result[0]).toEqual({ user_id: tom?.id, handle: '@tom', name: 'Tom Becker' });
    expect(result.every((person) => /^@/.test(person.handle) && person.name !== '')).toBe(true);
  });

  it('rejects when the signal is already aborted', async () => {
    const services = await start();
    const controller = new AbortController();
    controller.abort();
    await expect(services.searchPeople('tom', controller.signal)).rejects.toMatchObject({
      name: 'AbortError',
    });
  });
});
