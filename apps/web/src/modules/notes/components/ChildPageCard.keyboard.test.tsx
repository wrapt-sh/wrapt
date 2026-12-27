import { RichTextEditor, type EditorHostServices } from '@wrapt/editor';
import { configure, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Suspense } from 'react';
import { beforeAll, describe, expect, it, vi } from 'vitest';

// The card reads its page through the shell's entity cache; the module's own tests stand in for it.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useEntity: () => ({ data: { title: 'Pricing page copy', icon: '💰' }, isError: false }),
}));

const { ChildPageCard } = await import('./ChildPageCard');

/*
 * The sub-page card must be reachable by keyboard in a read-only page body (WCAG 2.1.1): Tab
 * lands on it, Enter opens the page in the peek, and the browser never navigates.
 */
beforeAll(() => {
  configure({ asyncUtilTimeout: 10_000 });
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

describe('the sub-page card in a read-only page body', () => {
  it('takes focus on Tab and opens the page in the peek on Enter, without navigating', async () => {
    const openRef = vi.fn();
    const services: EditorHostServices = {
      searchRefs: () => Promise.resolve([]),
      searchPeople: () => Promise.resolve([]),
      renderChip: (ref) => <span>{ref}</span>,
      renderChildPage: (key) => <ChildPageCard noteKey={key} />,
      openRef,
    };
    const user = userEvent.setup();
    const { container } = render(
      <Suspense fallback={<p>Loading editor</p>}>
        <RichTextEditor
          preset="note"
          ariaLabel="Page body"
          placeholder=""
          readOnly
          value={'Intro\n\n```harness-subpage\nN-4\n```\n'}
          services={services}
        />
      </Suspense>,
    );
    const title = await screen.findByText('Pricing page copy');
    const link = title.closest('a');
    expect(link).not.toBeNull();
    const before = window.location.href;

    await user.tab();
    expect(link).toHaveFocus();
    await user.keyboard('{Enter}');

    expect(openRef).toHaveBeenCalledTimes(1);
    expect(openRef).toHaveBeenCalledWith('N-4', 'peek');
    expect(window.location.href).toBe(before);
    expect(container.querySelector('[data-type="child-page"]')).not.toBeNull();
  });
});
