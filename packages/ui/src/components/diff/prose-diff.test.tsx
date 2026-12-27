import { fireEvent, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { Markdown } from '../markdown';
import { ProseDiff } from './prose-diff';

afterEach(() => vi.restoreAllMocks());

function wideViewport() {
  vi.spyOn(window, 'matchMedia').mockImplementation((query) => ({
    matches: true,
    media: query,
    onchange: null,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
    // The DOM type still declares the legacy listener pair, so the mock implements it.
    /* eslint-disable @typescript-eslint/no-deprecated */
    addListener: () => undefined,
    removeListener: () => undefined,
    /* eslint-enable @typescript-eslint/no-deprecated */
    dispatchEvent: () => false,
  }));
}

describe('ProseDiff @SHL-FR-61', () => {
  it('renders inline Markdown source with semantic changes and hidden prefixes', () => {
    const { container } = render(
      <ProseDiff
        before={'## Notes\n\nOld **bold** text.'}
        after={'## Notes\n\nNew **bold** text.'}
        className="custom"
      />,
    );
    const region = screen.getByRole('region', { name: 'Text changes' });
    expect(region).toHaveAttribute('tabindex', '0');
    expect(region).toHaveClass('custom');
    expect(region).toHaveAttribute('data-layout', 'inline');
    expect(region.querySelector('[data-slot="diff-text"]')).toHaveClass('whitespace-pre-wrap');
    expect(container.querySelector('del')).toHaveTextContent('removed: Old');
    expect(container.querySelector('ins')).toHaveTextContent('added: New');
    expect(container.querySelector('del')).toHaveClass('line-through');
    expect(container.querySelector('ins')).toHaveClass('underline');
    expect(screen.getByText('removed:')).toHaveClass('sr-only');
    expect(screen.getByText('added:')).toHaveClass('sr-only');
    expect(region).toHaveTextContent('**bold**');
    expect(container.querySelector('strong, h2')).toBeNull();
    expect(container.querySelector('del')).toHaveAttribute('tabindex', '-1');
    expect(container.querySelector('ins')).toHaveAttribute('tabindex', '-1');
  });

  it('renders both columns with unchanged text and only their own changes', () => {
    wideViewport();
    render(
      <ProseDiff
        before="Keep old ending"
        after="Keep new ending"
        layout="side-by-side"
        label="Description changes"
      />,
    );
    const region = screen.getByRole('region', { name: 'Description changes' });
    expect(region).toHaveAttribute('data-layout', 'side-by-side');
    const before = screen.getByRole('group', { name: 'Before' });
    const after = screen.getByRole('group', { name: 'After' });
    expect(before).toHaveTextContent('Keep removed: old ending');
    expect(after).toHaveTextContent('Keep added: new ending');
    expect(before.querySelector('ins')).toBeNull();
    expect(after.querySelector('del')).toBeNull();
  });

  it('moves focus between changes with n/p, wrapping at either end', () => {
    const { container } = render(
      <ProseDiff before="old first and old last" after="new first and new last" />,
    );
    const region = screen.getByRole('region');
    const changes = Array.from(container.querySelectorAll('del, ins'));
    expect(changes).toHaveLength(4);
    region.focus();
    fireEvent.keyDown(region, { key: 'n' });
    expect(changes[0]).toHaveFocus();
    fireEvent.keyDown(document.activeElement ?? region, { key: 'n' });
    expect(changes[1]).toHaveFocus();
    fireEvent.keyDown(document.activeElement ?? region, { key: 'p' });
    expect(changes[0]).toHaveFocus();
    fireEvent.keyDown(document.activeElement ?? region, { key: 'p' });
    expect(changes[3]).toHaveFocus();
    fireEvent.keyDown(document.activeElement ?? region, { key: 'n' });
    expect(changes[0]).toHaveFocus();
    region.focus();
    fireEvent.keyDown(region, { key: 'p' });
    expect(changes[3]).toHaveFocus();
  });

  it.each(['altKey', 'ctrlKey', 'metaKey', 'shiftKey'])(
    'ignores navigation with %s held',
    (modifier) => {
      render(<ProseDiff before="Old" after="New" />);
      const region = screen.getByRole('region');
      region.focus();
      fireEvent.keyDown(region, { key: 'n', [modifier]: true });
      expect(region).toHaveFocus();
    },
  );

  it.each(['input', 'textarea'])('ignores keys from a nested %s', (tag) => {
    render(<ProseDiff before="Old" after="New" />);
    const region = screen.getByRole('region');
    const input = document.createElement(tag);
    region.append(input);
    input.focus();
    fireEvent.keyDown(input, { key: 'n' });
    fireEvent.keyDown(input, { key: 'p' });
    expect(input).toHaveFocus();
  });

  it('offers a Preview toggle only with a host renderer and shows the effective after text', async () => {
    const user = userEvent.setup();
    const renderPreview = vi.fn((markdown: string) => <Markdown markdown={markdown} />);
    render(
      <ProseDiff before="Old **source**" after="New **source**" renderPreview={renderPreview} />,
    );
    const toggle = screen.getByRole('button', { name: 'Preview' });
    expect(toggle).toHaveAttribute('aria-pressed', 'false');
    expect(renderPreview).not.toHaveBeenCalled();
    await user.click(toggle);
    expect(toggle).toHaveAttribute('aria-pressed', 'true');
    expect(renderPreview).toHaveBeenCalledWith('New **source**');
    expect(screen.getByText('source').tagName).toBe('STRONG');
    expect(screen.getByRole('region').querySelector('del, ins')).toBeNull();
    await user.click(toggle);
    expect(screen.getByRole('region').querySelector('ins')).toHaveTextContent('New');
  });

  it('shows identical source as plain text with no changes or Preview control', () => {
    const { container } = render(<ProseDiff before="Same source" after="Same source" />);
    expect(screen.getByRole('region')).toHaveTextContent('Same source');
    expect(container.querySelector('del, ins')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Preview' })).not.toBeInTheDocument();
    const region = screen.getByRole('region');
    region.focus();
    fireEvent.keyDown(region, { key: 'n' });
    expect(region).toHaveFocus();
  });

  it.each([false, true])(
    'renders a bounded fallback as whole removal/insertion with a note (wide: %s)',
    (wide) => {
      if (wide) wideViewport();
      const beforeText = 'b'.repeat(30_500);
      const afterText = 'a'.repeat(30_500);
      const { container } = render(<ProseDiff before={beforeText} after={afterText} />);
      expect(screen.getByText('Too many changes to compare word by word')).toBeInTheDocument();
      const before = screen.getByRole('group', { name: 'Before' });
      const after = screen.getByRole('group', { name: 'After' });
      expect(before.querySelector('del')).toHaveTextContent(beforeText);
      expect(after.querySelector('ins')).toHaveTextContent(afterText);
      expect(container.querySelectorAll('del, ins')).toHaveLength(2);
      expect(within(before).getByText('removed:')).toHaveClass('sr-only');
      expect(within(after).getByText('added:')).toHaveClass('sr-only');
      expect(container.querySelector('[data-slot="diff-columns"]')).toHaveClass(
        wide ? 'grid-cols-2' : 'grid-cols-1',
      );
    },
  );

  it('treats HTML-looking source as literal text', () => {
    const source = '<img src=x onerror=alert(1)>';
    const { container } = render(<ProseDiff before="" after={source} />);
    expect(screen.getByText(source)).toBeInTheDocument();
    expect(container.querySelector('img, script')).toBeNull();
  });
});
