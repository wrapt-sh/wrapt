import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MailMarkdown } from './MailMarkdown';

describe('MailMarkdown', () => {
  it('renders the Markdown', async () => {
    render(<MailMarkdown text={'Hi **Jonas**\n\n- one\n- two'} />);
    // The renderer is a lazy chunk: the first load in a cold run can take a while.
    expect((await screen.findByText('Jonas', {}, { timeout: 15_000 })).tagName).toBe('STRONG');
    expect(screen.getAllByRole('listitem')).toHaveLength(2);
  }, 20_000);

  it('does not render raw HTML as elements', async () => {
    const { container } = render(
      <MailMarkdown text={'<script>alert(1)</script><img src=x onerror=alert(1)>'} />,
    );
    // The renderer loads lazily: wait until the text is drawn.
    await screen.findByText(/alert\(1\)/, {}, { timeout: 15_000 });
    expect(container.querySelector('script, img')).toBeNull();
  }, 20_000);

  it('says so when there is nothing to preview', () => {
    render(<MailMarkdown text={'  \n'} />);
    expect(screen.getByText('Nothing to preview yet.')).toBeVisible();
  });
});
