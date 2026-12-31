import { render, screen } from '@testing-library/react';
import { expect, it } from 'vitest';
import { CodeDiff, Markdown } from './ui';

it('shows the parts of the kit that load when they are first used', async () => {
  render(
    <>
      <Markdown markdown="Fix the **broken** links" className="p-1" />
      <CodeDiff path="notes.md" patch={'--- a/notes.md\n+++ b/notes.md\n@@ -1 +1 @@\n-a\n+b\n'} />
    </>,
  );
  expect((await screen.findByText('broken')).tagName).toBe('STRONG');
  expect(await screen.findByRole('region', { name: /notes\.md/ })).toBeVisible();
});
