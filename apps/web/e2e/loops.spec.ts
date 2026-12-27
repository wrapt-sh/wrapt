import { expect, test, type Page, type Response } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { bindRepoToDefaultProject } from './support/projects.ts';
import { MAYA_STATE, TOM_STATE } from './support/users.ts';

/*
 * The Loops journey on the real server (AG7b D17): Maya creates the digest loop from its
 * template into a Notes space, tests it, publishes it through Review access, runs it, pauses it
 * with a reason and resumes it. Tom (a member) sees the loop and its runs as metadata only, cannot
 * pause it and can start a test run. The worker in `dev/e2e.sh` runs the digest for real.
 */

const isPost = (response: Response, path: RegExp): boolean =>
  response.request().method() === 'POST' && path.test(new URL(response.url()).pathname);

const runNow = (page: Page) => page.getByRole('button', { name: 'Run now', exact: true });

test('@LOOP-FR-01 @LOOP-FR-06 @LOOP-FR-20 @LOOP-FR-40 the digest loop is created, tested, published, run, paused and resumed; a member sees metadata only', async ({
  browser,
}) => {
  test.setTimeout(240_000);
  const stamp = Date.now().toString(36);
  const name = `Digest journey ${stamp}`;
  const mayaContext = await browser.newContext({ storageState: MAYA_STATE });
  const tomContext = await browser.newContext({ storageState: TOM_STATE });
  try {
    const maya = await mayaContext.newPage();

    // 1. Loops is a top-level menu item, not a tab of Threads. The list shows the seeded
    // digest.
    await maya.goto('/');
    await maya
      .getByRole('navigation', { name: 'Modules' })
      .getByRole('link', { name: 'Loops', exact: true })
      .click();
    await expect(maya).toHaveURL((url) => url.pathname.startsWith('/default/loops'));
    await expect(maya.getByRole('navigation', { name: /sections$/ })).toHaveCount(0);
    const list = maya.getByRole('navigation', { name: 'Loops' });
    await expect(list.getByRole('link', { name: /Weekly work digest/ }).first()).toBeVisible();
    await expectNoSeriousA11yViolations(maya);

    // 2. She creates a digest from the template into a Notes space.
    await maya.getByRole('button', { name: 'New loop', exact: true }).click();
    const dialog = maya.getByRole('dialog', { name: /loop$/ });
    await expect(dialog).toBeVisible();
    // There is no reads picker: what a loop reads is not chosen in the dialog.
    await expect(dialog.getByRole('group', { name: 'It can read' })).toHaveCount(0);
    await expect(dialog.getByRole('checkbox', { name: 'Web search' })).toHaveCount(0);
    await dialog.getByRole('button', { name: 'Weekly work digest', exact: true }).click();
    await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill(name);
    await dialog.getByRole('combobox', { name: 'Notes space' }).click();
    await maya.getByRole('option').first().click();
    await expectNoSeriousA11yViolations(maya);
    const created = maya.waitForResponse((r) => isPost(r, /^\/api\/v1\/loops$/));
    await dialog.getByRole('button', { name: 'Create loop' }).click();
    const createdResponse = await created;
    expect(createdResponse.status()).toBe(201);
    const key = ((await createdResponse.json()) as { loop: { key: string } }).loop.key;
    expect(key).toMatch(/^L-\d+$/);
    await expect(maya).toHaveURL((url) => url.pathname === `/default/loops/${key}`);
    await expect(maya.getByRole('heading', { level: 2, name })).toBeVisible();
    await expect(runNow(maya)).toHaveCount(0);

    // 3. She tests it: the run ends as a test with a would-be note she can preview.
    const testStarted = maya.waitForResponse((r) => isPost(r, /:run$/));
    await maya.getByRole('button', { name: 'Test', exact: true }).click();
    const testRun = (await (await testStarted).json()) as { number: number };
    const history = maya.getByRole('table', { name: 'Run history' });
    const testRow = history.locator(`tr[data-run="${String(testRun.number)}"]`);
    await expect(testRow).toContainText('Test', { timeout: 60_000 });
    await expect(testRow).toContainText(/\d+ tasks?, \d+ notes?/);
    await expectNoSeriousA11yViolations(maya);
    await testRow.getByRole('link').first().click();
    await expect(maya).toHaveURL(
      (url) => url.pathname === `/default/loops/${key}/runs/${String(testRun.number)}`,
    );
    const outputs = maya.getByRole('table', { name: 'Outputs' });
    await outputs
      .getByRole('row', { name: /New item/ })
      .getByRole('button', { name: 'Show preview' })
      .click();
    const preview = outputs.getByRole('region', { name: 'Preview' });
    await expect(preview.getByText(/^Weekly work digest, /)).toBeVisible();
    await expect(preview.getByText(/Changes in Tasks and Notes from/)).toBeVisible();
    await expectNoSeriousA11yViolations(maya);
    const testRunUrl = maya.url();

    // 4. She publishes through Review access, which shows what the loop may do.
    await maya.goto(`/loops/${key}`);
    await maya.getByRole('button', { name: 'Publish v1', exact: true }).first().click();
    const access = maya.getByRole('dialog', { name: 'Review access' });
    await expect(access.getByText('Publishing activates the loop.')).toBeVisible();
    await expectNoSeriousA11yViolations(maya);
    const publish = access.getByRole('button', { name: 'Publish v1', exact: true });
    await expect(publish).toBeEnabled();
    const published = maya.waitForResponse((r) => isPost(r, /:publish$/));
    await publish.click();
    expect((await published).status()).toBe(200);
    await expect(access).toHaveCount(0);
    await expect(runNow(maya)).toBeEnabled();

    // 5. She runs it now: the run finishes and its output is the written note.
    const started = maya.waitForResponse((r) => isPost(r, /:run$/));
    await runNow(maya).click();
    const normalRun = (await (await started).json()) as { number: number };
    const normalRow = history.locator(`tr[data-run="${String(normalRun.number)}"]`);
    await expect(normalRow).toContainText(/Done|Succeeded/, { timeout: 60_000 });
    await normalRow.getByRole('link').first().click();
    await expect(
      maya.getByRole('table', { name: 'Outputs' }).locator('a[href^="/r/N-"]'),
    ).toBeVisible();
    await maya.goto(`/loops/${key}`);

    // 6. Tom sees the loop and its runs as metadata; no preview, no pause; he can test it.
    const tom = await tomContext.newPage();
    await tom.goto(`/loops/${key}`);
    await expect(tom.getByRole('heading', { level: 2, name })).toBeVisible();
    const tomHistory = tom.getByRole('table', { name: 'Run history' });
    await expect(tomHistory.getByText('Visible to the owner').first()).toBeVisible();
    await expect(tom.getByRole('button', { name: 'Pause', exact: true })).toHaveCount(0);
    await tom.goto(testRunUrl);
    await expect(tom.getByText('Content is visible to the owner only')).toBeVisible();
    await expect(tom.getByRole('button', { name: 'Show preview' })).toHaveCount(0);
    await expect(tom.getByText(/^Weekly work digest, /)).toHaveCount(0);
    await tom.goto(`/loops/${key}`);
    const tomTest = tom.waitForResponse((r) => isPost(r, /:run$/));
    await tom.getByRole('button', { name: 'Test', exact: true }).click();
    expect((await tomTest).status()).toBe(202);

    // 7. Maya pauses it with a reason (banner), then resumes it.
    await maya.getByRole('button', { name: 'Pause', exact: true }).click();
    const pause = maya.getByRole('dialog', { name: 'Pause this loop' });
    await pause.getByRole('textbox', { name: 'Reason' }).fill('Journey pause');
    const paused = maya.waitForResponse((r) => isPost(r, /:pause$/));
    await pause.getByRole('button', { name: 'Pause loop' }).click();
    expect((await paused).status()).toBe(200);
    await expect(maya.getByRole('note', { name: 'Pause' })).toContainText('Journey pause');
    const resumed = maya.waitForResponse((r) => isPost(r, /:resume$/));
    await maya.getByRole('button', { name: 'Resume', exact: true }).click();
    expect((await resumed).status()).toBe(200);
    await expect(maya.getByRole('button', { name: 'Pause', exact: true })).toBeVisible();
    await expect(maya.getByRole('note', { name: 'Pause' })).toHaveCount(0);
    await expectNoSeriousA11yViolations(maya);
  } finally {
    await mayaContext.close();
    await tomContext.close();
  }
});

test('@LOOP-FR-01 a VM loop is created in a project and sends the project, not repos', async ({
  browser,
}) => {
  test.setTimeout(120_000);
  const stamp = Date.now().toString(36);
  const name = `VM loop ${stamp}`;
  const mayaContext = await browser.newContext({ storageState: MAYA_STATE });
  try {
    const maya = await mayaContext.newPage();

    // The project is the workspace's Default project, with the e2e repo bound to it the way
    // Admin > Projects > Repos does (PJ5: the Threads project writes are gone).
    const projectName = await bindRepoToDefaultProject(mayaContext);

    await maya.goto('/loops');
    await maya.getByRole('button', { name: 'New loop', exact: true }).click();
    const dialog = maya.getByRole('dialog', { name: /loop$/ });
    await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill(name);
    await dialog.getByRole('textbox', { name: 'Instructions' }).fill('Summarise the README.');
    // The segmented control's radios are visually hidden inputs; click their visible label.
    await dialog.getByRole('radiogroup', { name: 'Kind' }).getByText('VM', { exact: true }).click();
    await expect(dialog.getByRole('radio', { name: 'VM' })).toBeChecked();
    await expect(dialog.getByRole('combobox', { name: 'Project' })).toContainText('No project');
    await dialog.getByRole('combobox', { name: 'Project' }).click();
    await maya.getByRole('option', { name: projectName, exact: true }).click();
    await expectNoSeriousA11yViolations(maya);
    const created = maya.waitForResponse((r) => isPost(r, /^\/api\/v1\/loops$/));
    await dialog.getByRole('button', { name: 'Create loop' }).click();
    const response = await created;
    expect(response.status(), await response.text()).toBe(201);
    const sent = response.request().postDataJSON() as {
      definition: { class: string; machine?: { project?: string; repos?: unknown } };
    };
    expect(sent.definition.class).toBe('sandbox');
    expect(sent.definition.machine?.project).toBeTruthy();
    expect(sent.definition.machine).not.toHaveProperty('repos');
    const key = ((await response.json()) as { loop: { key: string } }).loop.key;
    await expect(maya).toHaveURL((url) => url.pathname === `/default/loops/${key}`);
    await expect(maya.getByRole('heading', { level: 2, name })).toBeVisible();
  } finally {
    await mayaContext.close();
  }
});
