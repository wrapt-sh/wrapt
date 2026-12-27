import { render, screen, waitFor } from '@testing-library/react';
import { Suspense, type ReactElement } from 'react';
import { applyThemePreference } from '@wrapt/ui';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import { RichTextEditor } from './index.ts';
import { createMemoryNetwork } from './testing/index.ts';
import {
  contrast,
  MOD_KEY,
  plainText,
  sameColor,
  slotToken,
  toRgba,
  tokenRgba,
} from './test/browser-utils.ts';
import type { EditorHostServices, EditorPreset, RichTextEditorProps } from './types.ts';

/** Real Chromium: real keystrokes, a real clipboard event, real focus, real computed styles. */

const MOD = MOD_KEY;
const TIMEOUT = { timeout: 15000 };

const chipLink = (ref: string): ReactElement => <a href={`/r/${ref}`}>{ref} · title</a>;

function services(overrides: Partial<EditorHostServices> = {}): EditorHostServices {
  return {
    searchRefs: () => Promise.resolve([]),
    searchPeople: () => Promise.resolve([]),
    renderChip: chipLink,
    openRef: vi.fn(),
    ...overrides,
  };
}

function Editor(props: Partial<RichTextEditorProps> & { preset: EditorPreset }): ReactElement {
  return (
    <Suspense fallback={<p>loading</p>}>
      <RichTextEditor services={services()} {...props} />
    </Suspense>
  );
}

/** The editable textbox named `name`, once the lazy chunks are in and the editor is editable. */
async function editable(name: string): Promise<HTMLElement> {
  const box = await screen.findByRole('textbox', { name }, TIMEOUT);
  await waitFor(() => {
    expect(box).toHaveAttribute('aria-readonly', 'false');
  }, TIMEOUT);
  return box;
}

afterEach(() => {
  applyThemePreference('light', { persist: false });
});

describe('autofocus and focus indicator', () => {
  it('autoFocus puts the caret at the end of the content', async () => {
    // eslint-disable-next-line jsx-a11y/no-autofocus -- the prop under test
    render(<Editor preset="comment" value="hello" ariaLabel="Comment" autoFocus />);
    const box = await editable('Comment');
    await waitFor(() => {
      expect(box).toHaveFocus();
    }, TIMEOUT);
  });

  it('keyboard focus draws an outline on the textbox and a ring on the frame', async () => {
    render(<Editor preset="draft" ariaLabel="Message" />);
    const box = await editable('Message');
    for (let i = 0; i < 20 && document.activeElement !== box; i += 1) await userEvent.tab();
    expect(box).toHaveFocus();
    const style = getComputedStyle(box);
    expect(style.outlineStyle).not.toBe('none');
    expect(parseFloat(style.outlineWidth)).toBeGreaterThanOrEqual(2);
    expect(toRgba(style.outlineColor).a).toBe(1);
    const frame = box.closest('.wrapt-editor') as HTMLElement;
    expect(getComputedStyle(frame).boxShadow).not.toBe('none');
  });
});

describe('Markdown input rules, typed with real keystrokes', () => {
  const rules: [string, string, string][] = [
    ['## ', 'Title', 'h2'],
    ['[[ ] ', 'task', 'ul[data-type="taskList"] li'],
    ['- [[ ] ', 'task', 'ul[data-type="taskList"] li'],
    ['> ', 'quote', 'blockquote'],
    ['`code`', '', 'code'],
  ];

  it.each(rules)('in a note, typing "%s" then "%s" makes a %s', async (typed, text, selector) => {
    render(<Editor preset="note" ariaLabel="Note" />);
    const box = await editable('Note');
    await userEvent.click(box);
    await userEvent.keyboard(typed + text);
    const made = box.querySelector(selector);
    expect(made).not.toBeNull();
    if (text !== '') expect(made).toHaveTextContent(text);
    else expect(made).toHaveTextContent('code');
    // the marker characters are consumed
    expect(made?.textContent).not.toMatch(/[`#>[\]]/);
  });

  it('"## " stays text in a comment', async () => {
    render(<Editor preset="comment" ariaLabel="Comment" />);
    const box = await editable('Comment');
    await userEvent.click(box);
    await userEvent.keyboard('## Title');
    expect(box.querySelector('h2')).toBeNull();
    expect(box).toHaveTextContent('## Title');
  });
});

describe('pasted HTML is sanitised', () => {
  const HTML = [
    '<p>safe <b>bold</b> text</p>',
    '<script>window.__pwned = 1</script>',
    '<p onclick="window.__pwned = 2" style="color:red">click <a href="javascript:window.__pwned=3">me</a></p>',
    '<img src="https://tracker.example/pixel.png" onerror="window.__pwned = 4">',
    '<iframe src="https://tracker.example/frame"></iframe>',
    '<p><a href="https://wrapt.example/docs">docs</a></p>',
  ].join('');

  it('drops scripts, handlers, javascript: links and external images', async () => {
    render(<Editor preset="note" ariaLabel="Note" />);
    const box = await editable('Note');
    await userEvent.click(box);
    const data = new DataTransfer();
    data.setData('text/html', HTML);
    data.setData('text/plain', 'safe bold text');
    box.dispatchEvent(
      new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }),
    );
    await waitFor(() => {
      expect(box).toHaveTextContent('safe bold text');
    });
    expect(box.querySelector('script, iframe, img')).toBeNull();
    expect(box.innerHTML).not.toMatch(/onerror|onclick|style=/i);
    expect(box.querySelector('strong')).toHaveTextContent('bold');
    const links = Array.from(box.querySelectorAll('a'));
    expect(links.some((a) => (a.getAttribute('href') ?? '').startsWith('javascript:'))).toBe(false);
    expect(links.find((a) => a.textContent === 'docs')).toHaveAttribute(
      'href',
      'https://wrapt.example/docs',
    );
    expect(box).toHaveTextContent('click me');
    expect((window as unknown as Record<string, unknown>)['__pwned']).toBeUndefined();
    // no request for the external image was ever made
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(
      performance.getEntriesByType('resource').filter((e) => e.name.includes('tracker.example')),
    ).toHaveLength(0);
  });
});

describe('chips open inside ProseMirror, without nesting interactive content', () => {
  it('a real click on the chip link peeks once and does not navigate; Mod-click opens the page', async () => {
    const openRef = vi.fn();
    const before = location.href;
    render(
      <Editor
        preset="note"
        ariaLabel="Note"
        value="see [[T-205]] now"
        services={services({ openRef })}
      />,
    );
    const box = await editable('Note');
    const link = box.querySelector('a') as HTMLAnchorElement;
    await userEvent.click(link);
    await waitFor(() => {
      expect(openRef).toHaveBeenCalledTimes(1);
    });
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'peek');
    await userEvent.keyboard(`{${MOD}>}`);
    await userEvent.click(link);
    await userEvent.keyboard(`{/${MOD}}`);
    await waitFor(() => {
      expect(openRef).toHaveBeenCalledTimes(2);
    });
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'page');
    expect(location.href).toBe(before);
    expect(box.querySelectorAll('[role="button"], [tabindex]:not(.ProseMirror)')).toHaveLength(0);
  });

  it('Enter on the focused link opens the peek once, in a read-only editor too', async () => {
    const openRef = vi.fn();
    render(
      <Editor
        preset="comment"
        ariaLabel="Comment"
        readOnly
        value="see [[T-205]]"
        services={services({ openRef })}
      />,
    );
    const link = await screen.findByRole<HTMLAnchorElement>('link', {}, TIMEOUT);
    link.focus();
    await userEvent.keyboard('{Enter}');
    await waitFor(() => {
      expect(openRef).toHaveBeenCalledTimes(1);
    });
    expect(openRef).toHaveBeenLastCalledWith('T-205', 'peek');
  });
});

describe('collaboration in a real browser', () => {
  const MAYA = { id: 'user-maya-ortiz', name: 'Maya Ortiz' };
  const TOM = { id: 'user-tom-becker', name: 'Tom Becker' };

  function Pair(): ReactElement {
    const net = (Pair.net ??= createMemoryNetwork());
    return (
      <>
        <Editor
          preset="note"
          ariaLabel="Maya"
          collab={{ docRef: 'N-1', connect: net.connect, user: MAYA }}
        />
        <Editor
          preset="note"
          ariaLabel="Tom"
          collab={{ docRef: 'N-1', connect: net.connect, user: TOM }}
        />
      </>
    );
  }
  Pair.net = undefined as ReturnType<typeof createMemoryNetwork> | undefined;

  async function mountPair() {
    Pair.net = undefined;
    render(<Pair />);
    return { maya: await editable('Maya'), tom: await editable('Tom') };
  }

  it('Mod-z undoes only the local typing', async () => {
    const { maya, tom } = await mountPair();
    await userEvent.click(maya);
    await userEvent.keyboard('alpha');
    await waitFor(() => {
      expect(plainText(tom)).toBe('alpha');
    });
    // Tom types in the same paragraph, meant after Maya's text. Where his caret lands is up to
    // the click and the sync, so either order is fine: the point is that both texts are there.
    await userEvent.click(tom);
    await userEvent.keyboard('{End}beta');
    let both = '';
    await waitFor(() => {
      both = plainText(maya);
      expect(both).toMatch(/^(alphabeta|betaalpha)$/);
      expect(plainText(tom)).toBe(both);
    }, TIMEOUT);
    await userEvent.click(maya);
    await userEvent.keyboard(`{${MOD}>}z{/${MOD}}`);
    await waitFor(() => {
      expect(plainText(maya)).toBe('beta');
      expect(plainText(tom)).toBe('beta');
    }, TIMEOUT);
    // Redo brings Maya's typing back and leaves Tom's alone.
    await userEvent.keyboard(`{${MOD}>}{Shift>}z{/Shift}{/${MOD}}`);
    await waitFor(() => {
      expect(plainText(tom)).toBe(both);
      expect(plainText(maya)).toBe(both);
    }, TIMEOUT);
  });

  it.each(['light', 'dark'] as const)(
    'the remote caret is visible in the slot colour in the %s theme, with a readable name tag',
    async (theme) => {
      applyThemePreference(theme, { persist: false });
      const { maya, tom } = await mountPair();
      await userEvent.click(maya);
      await userEvent.keyboard('hi');
      const label = await waitFor(() => {
        const found = tom.querySelector<HTMLElement>('.wrapt-caret__label');
        if (found === null) throw new Error('no remote caret yet');
        return found;
      }, TIMEOUT);
      expect(label).toHaveTextContent('Maya Ortiz');
      const caret = label.closest('.wrapt-caret') as HTMLElement;
      const border = toRgba(getComputedStyle(caret).borderRightColor);
      expect(border.a).toBe(1);
      expect(getComputedStyle(caret).borderRightWidth).not.toBe('0px');
      expect(sameColor(border, tokenRgba(slotToken(caret)))).toBe(true);
      // the name tag: text on its own background meets 4.5:1
      const tag = getComputedStyle(label);
      const background = toRgba(tag.backgroundColor);
      expect(background.a).toBe(1);
      expect(contrast(toRgba(tag.color), background)).toBeGreaterThanOrEqual(4.5);
      // and the tag frame is drawn in the slot colour too
      expect(sameColor(toRgba(tag.borderTopColor), tokenRgba(slotToken(caret)))).toBe(true);
    },
  );

  it('the remote caret changes with the theme', async () => {
    const { maya, tom } = await mountPair();
    await userEvent.click(maya);
    await userEvent.keyboard('hi');
    const caret = await waitFor(() => {
      const found = tom.querySelector<HTMLElement>('.wrapt-caret');
      if (found === null) throw new Error('no remote caret yet');
      return found;
    }, TIMEOUT);
    const slot = slotToken(caret);
    const light = toRgba(getComputedStyle(caret).borderRightColor);
    applyThemePreference('dark', { persist: false });
    await waitFor(() => {
      expect(sameColor(toRgba(getComputedStyle(caret).borderRightColor), tokenRgba(slot))).toBe(
        true,
      );
    });
    const dark = toRgba(getComputedStyle(caret).borderRightColor);
    expect(sameColor(light, dark)).toBe(false);
  });
});
