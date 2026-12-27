import { expect, test, type Page } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE, TOM_STATE } from './support/users.ts';

/** The seeded task Maya links to (WK1a's seed; the same key in every database). */
const TASK = 'T-8';

const body = (page: Page) => page.getByRole('textbox', { name: 'Page body', exact: true });
const saved = (page: Page) => page.locator('[data-slot="save-indicator"][data-state="saved"]');

/** What the caret checks read of TipTap's editor, which `@tiptap/core` sets as `editor` on the body. */
interface BodyEditor {
  state: {
    doc: { lastChild: { type: { name: string }; content: { size: number } } | null };
    selection: { empty: boolean; head: number; $head: { parent: unknown; parentOffset: number } };
  };
  view: { posAtDOM(node: Node, offset: number): number };
}

/** The last block of the page's document, as `paragraph` or `paragraph (empty)`. */
const lastBlock = (page: Page) =>
  body(page).evaluate((root) => {
    const last = (root as HTMLElement & { editor?: BodyEditor }).editor?.state.doc.lastChild;
    if (!last) return 'none';
    return last.content.size === 0 ? `${last.type.name} (empty)` : last.type.name;
  });

/**
 * Where the person's caret is: `end` once the body has focus and the browser's caret and the
 * editor's own selection are one collapsed position, the end of the document's last block.
 */
const caretPlace = (page: Page) =>
  body(page).evaluate((root) => {
    const editor = (root as HTMLElement & { editor?: BodyEditor }).editor;
    if (!editor) return 'no editor';
    if (document.activeElement !== root) return 'not focused';
    const { doc, selection } = editor.state;
    const last = doc.lastChild;
    if (
      !selection.empty ||
      last === null ||
      selection.$head.parent !== last ||
      selection.$head.parentOffset !== last.content.size
    ) {
      return `editor selection at ${String(selection.head)}, not at the end`;
    }
    const caret = document.getSelection();
    if (!caret?.isCollapsed || !caret.anchorNode || !root.contains(caret.anchorNode)) {
      return 'no browser caret in the body';
    }
    let at: number;
    try {
      at = editor.view.posAtDOM(caret.anchorNode, caret.anchorOffset);
    } catch {
      return 'browser caret outside the document';
    }
    return at === selection.head
      ? 'end'
      : `browser caret at ${String(at)}, editor selection at ${String(selection.head)}`;
  });

/**
 * Puts the person's caret at the end of the page body and returns once the browser and the editor
 * agree that it is there, so the next keystrokes land at the end.
 *
 * Chromium inserts typed text at the browser's caret, and the editor reads the change from there.
 * The editor follows a caret move only on the next `selectionchange`, and whenever it redraws
 * (a remote caret moving is enough) it writes its own selection back into the page. So right
 * after a click and Ctrl+End the two can disagree, and the text goes wherever the browser's caret
 * was left. In run 40452107194 Tom's paragraph went into "bold words": his browser's caret was
 * there (a click at the middle of the body lands on that line), while his editor's selection,
 * and the remote caret Maya saw, were at the end. Once both are at the end, a redraw writes the
 * same position back.
 */
async function caretToEnd(page: Page): Promise<void> {
  await expect(async () => {
    // The last block itself, not the middle of the body, which may be any line of the page.
    await body(page).locator(':scope > :last-child').click();
    await page.keyboard.press('ControlOrMeta+End');
    await expect.poll(() => caretPlace(page), { timeout: 2_000 }).toBe('end');
  }).toPass({ timeout: 15_000 });
}

test('@NTS-FR-30 @NTS-FR-31 @NTS-FR-32 @NTS-FR-20 @NTS-FR-21 two people edit one page live, link a task, mention a person, and the server keeps the Markdown', async ({
  browser,
}) => {
  test.setTimeout(90_000);
  const stamp = Date.now().toString(36);
  const title = `Notes journey ${stamp}`;
  const mayaContext = await browser.newContext({ storageState: MAYA_STATE });
  const tomContext = await browser.newContext({ storageState: TOM_STATE });
  try {
    // 1. Maya opens Notes from the module rail and creates a page in a workspace space.
    const maya = await mayaContext.newPage();
    const tom = await tomContext.newPage();
    await maya.goto('/');
    await maya.getByRole('link', { name: 'Notes', exact: true }).first().click();
    await expect(maya).toHaveURL((url) => url.pathname.startsWith('/default/notes'));
    // /notes first redirects to a readable page once the recent list loads, and the home view
    // repeats that redirect on every re-render until the page screen replaces it, so a "+" in
    // between is sent back to the old page. Wait for the landing page itself (its title box only
    // renders on a loaded page), not just its URL. The new page's key comes from the response.
    const titleBox = maya.getByRole('textbox', { name: 'Page title', exact: true });
    await expect(titleBox).toBeVisible();
    const created = maya.waitForResponse(
      (response) =>
        new URL(response.url()).pathname === '/api/v1/notes' &&
        response.request().method() === 'POST' &&
        response.status() === 201,
    );
    await maya.getByRole('button', { name: 'New page in Engineering', exact: true }).click();
    const key = ((await (await created).json()) as { key: string }).key;
    expect(key).toMatch(/^N-\d+$/);
    await expect(maya).toHaveURL((url) => url.pathname === `/default/notes/${key}`);
    // The tree's "+" makes an untitled page and puts the caret in its title.
    // An untitled page shows an empty field with the placeholder "New page" (UI5 D9).
    await expect(titleBox).toHaveValue('');
    await expect(titleBox).toHaveAttribute('placeholder', 'New page');
    await titleBox.fill(title);
    await titleBox.press('Enter');
    await expect(maya.getByRole('link', { name: title, exact: true }).first()).toBeVisible();
    await expect(body(maya)).toBeEditable();

    // 2. Tom opens the same page in his own context.
    await tom.goto(`/notes/${key}`);
    await expect(body(tom)).toBeEditable();

    // 3. Maya types a heading, a bulleted list and bold text.
    await body(maya).click();
    await maya.keyboard.type('## Plan heading\n');
    await maya.keyboard.type('- first item\n');
    await maya.keyboard.type('second ');
    await maya.keyboard.press('ControlOrMeta+b');
    await maya.keyboard.type('bold words');
    await maya.keyboard.press('ControlOrMeta+b');
    await maya.keyboard.press('Enter');
    await maya.keyboard.press('Enter');
    await expect(body(tom).getByRole('heading', { name: 'Plan heading' })).toBeVisible();
    await expect(body(tom).getByRole('listitem').first()).toHaveText('first item');
    await expect(body(tom).locator('strong')).toHaveText('bold words');
    // Maya's caret, with her name, is on Tom's screen.
    await expect(body(tom).locator('.wrapt-caret__label', { hasText: 'Maya Lind' })).toBeVisible();

    // Tom types a paragraph after Maya's list, in the empty paragraph her second Enter left.
    await expect.poll(() => lastBlock(tom)).toBe('paragraph (empty)');
    await caretToEnd(tom);
    await tom.keyboard.type('Tom adds a paragraph.');
    await expect(body(maya).getByText('Tom adds a paragraph.')).toBeVisible();
    await expect(
      body(maya).locator('.wrapt-caret__label', { hasText: 'Tom Becker' }),
    ).toBeVisible();

    // 4. Maya links a task and mentions Tom from the `@` people list, in a new paragraph after
    // Tom's. Her Enter must split at the end, not at a caret her editor has not caught up with
    // (the "bold words" item split).
    await caretToEnd(maya);
    await maya.keyboard.press('Enter');
    await maya.keyboard.type(`See [[${TASK}]] and `);
    await maya.keyboard.type('@to');
    const people = maya.getByRole('listbox', { name: 'People' });
    await people.getByRole('option', { name: /Tom Becker/ }).click();
    await maya.keyboard.type('thanks');
    await expect(body(maya).locator(`a[data-ref="${TASK}"]`)).toBeVisible();
    await expect(body(tom).locator(`a[data-ref="${TASK}"]`)).toBeVisible();
    await expect(body(tom).getByText('@tom', { exact: true })).toBeVisible();

    // 5. Both windows reach "Saved" (after the server's `persisted`).
    await expect(saved(maya)).toBeVisible({ timeout: 20_000 });
    await expect(saved(tom)).toBeVisible({ timeout: 20_000 });

    // 6. The server's canonical Markdown has what was typed.
    // The Markdown projection follows the saved document a moment later, and the screen holds no
    // document version to ask for (`min_version`), so the read is retried until it has the text.
    let markdown = '';
    await expect(async () => {
      const response = await maya.request.get(`/api/v1/notes/${key}/content?format=markdown`);
      expect(response.ok()).toBe(true);
      markdown = ((await response.json()) as { body: string }).body;
      expect(markdown).toContain('Tom adds a paragraph.');
      expect(markdown).toContain('@tom');
      // The last text typed, so a projection taken mid-typing is read again.
      expect(markdown).toContain(`See [[${TASK}]] and @tom thanks`);
    }).toPass({ timeout: 20_000 });
    expect(markdown).toContain('## Plan heading\n');
    expect(markdown).toContain('- first item\n- second **bold words**\n');
    expect(markdown).toContain('Tom adds a paragraph.\n');
    expect(markdown).toContain(`See [[${TASK}]] and @tom thanks`);
    // A typed mention is a mention node, not text that Markdown has to escape.
    expect(markdown).not.toContain('\\@');

    // 7. The final page has no serious accessibility violation.
    await expectNoSeriousA11yViolations(maya);
  } finally {
    await tomContext.close();
    await mayaContext.close();
  }
});
