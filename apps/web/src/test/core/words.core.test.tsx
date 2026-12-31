import { screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { FIRST_PARTY_PLUGINS } from '@/shell/plugins/first-party.gen';
import { isPluginRef } from '@/mocks/core';
import { openCore, setupCoreTests } from './core-app';

setupCoreTests();

/** The names of the plugins, as a menu or a text writes them ("Tasks", "A/B Tests"). */
const NAMES = new RegExp(
  `(?<![\\w-])(${FIRST_PARTY_PLUGINS.map((p) => p.name.replace(/[/]/g, '\\/')).join('|')})(?![\\w-])`,
);
/** What people keep in them, and the services that only they use. */
const THINGS =
  /\b(tasks?|deals?|meetings?|campaigns?|whiteboards?|revenue|companies|contacts|stripe|granola|gmail|google calendar)\b/i;

/** Every text a person can see or hear on the page, with where it is. */
function textsOf(root: HTMLElement): string[] {
  const texts: string[] = [];
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  while (walker.nextNode()) texts.push(walker.currentNode.textContent ?? '');
  for (const element of root.querySelectorAll('[aria-label], [placeholder], [title]'))
    for (const name of ['aria-label', 'placeholder', 'title'])
      texts.push(element.getAttribute(name) ?? '');
  return texts.map((text) => text.trim()).filter((text) => text !== '');
}

const namesPlugin = (text: string): boolean =>
  NAMES.test(text) ||
  THINGS.test(text) ||
  (text.match(/\b[A-Z]{1,3}-\d+\b/g) ?? []).some(isPluginRef);

describe('no screen of a Wrapt without plugins names one', () => {
  it.each([
    ['/', 'Ask a question'],
    ['/threads', 'Message for a new thread'],
    ['/threads/TH-6', 'Message Claude Code'],
    ['/loops', 'Look for library updates'],
    ['/loops?new=1', 'Create loop'],
    ['/loops/L-4', 'Changelog posts for LinkedIn and X'],
    ['/inbox', 'Fix the broken links in the docs is waiting for your reply'],
    ['/inbox/review', 'loops.post_draft'],
    ['/search', 'Type in the search box to find work, threads and loops.'],
    ['/settings', 'Profile'],
    ['/settings/notifications', 'Action items'],
    ['/settings/tokens', 'Create token'],
    ['/settings/connections', 'GitHub account'],
    ['/admin/projects', 'Shared by every project'],
    ['/admin/users', 'Maya Lind'],
    ['/admin/signin', 'Sign-in'],
    ['/admin/grants', 'Secrets'],
    ['/admin/integrations', 'GitHub'],
    ['/admin/email', 'Outgoing mail'],
    ['/admin/onboarding', 'Connect your GitHub account'],
    ['/admin/plugins', 'No plugins installed'],
    ['/admin/instance', 'Setup status'],
    ['/admin/audit', 'Audit'],
  ])('%s', async (url, landmark) => {
    const { container, queryClient } = await openCore(url);
    const seen = () => textsOf(container.ownerDocument.body);
    await waitFor(() => {
      expect(seen().some((text) => text.includes(landmark))).toBe(true);
    });
    await waitFor(() => {
      expect(queryClient.isFetching()).toBe(0);
      expect(screen.queryByText(/^Loading/)).toBeNull();
    });
    expect(seen().filter(namesPlugin)).toEqual([]);
  });
});
