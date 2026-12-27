import { required } from '@/mocks/test-helpers';
import { screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MarkdownText } from '@/shell/comments/MarkdownText';
import { peopleApp, tom, ines } from './test-helpers';

describe('mention chips @SHL-FR-26', () => {
  it('resolves @maya to @Maya Lind with the handle title, preserving unknown typed handles', async () => {
    const app = await peopleApp();
    await app.mount(<MarkdownText markdown="Hello @maya and @ghost" />);
    expect((await screen.findByText('@Maya Lind')).parentElement).toHaveAttribute('title', '@maya');
    expect(await screen.findByText('@ghost')).toBeVisible();
  });
  it('batches five different handles in a comment into one request', async () => {
    const app = await peopleApp();
    app.rest.people = [tom, ines];
    await app.mount(<MarkdownText markdown="@tom @ines @omar @lena @gwen" />);
    await screen.findByText('@Tom Becker');
    expect(screen.getByText('@Ines Moreau').parentElement).toHaveAttribute('title', '@ines');
    expect(screen.getByText('@omar')).toBeVisible();
    expect(app.rest.requests).toHaveLength(1);
    expect(
      new URL(required(app.rest.requests[0]).url).searchParams.get('handles')?.split(','),
    ).toHaveLength(5);
  });
  it('uses the mockup entity chip styling with a small titled avatar before the mention', async () => {
    const app = await peopleApp();
    await app.mount(<MarkdownText markdown="Thanks @tom" />);
    const label = await screen.findByText('@Tom Becker');
    const chip = required(label.parentElement);
    // The chip's text is the label alone: the avatar draws its initials with CSS.
    expect(chip).toHaveTextContent(/^@Tom Becker$/);
    expect(chip).toHaveAttribute('title', '@tom');
    expect(chip).toHaveClass(
      'inline-flex',
      'items-center',
      'h-[22px]',
      'px-[7px]',
      'rounded-sm',
      'border',
      'border-line-2',
      'bg-surface',
      'text-sm',
    );
    const avatar = chip.querySelector('[data-avatar]');
    expect(avatar).toBe(chip.firstElementChild);
    expect(avatar).toHaveAttribute('data-initials', 'TB');
    expect(avatar).toHaveClass('size-5', 'text-[8.5px]');
    expect(avatar).toHaveAttribute('title', 'Tom Becker');
  });
});
