import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { submitSignInForm } from './support/sign-in.ts';
import { MAYA } from './support/users.ts';

/*
 * The Threads sections of Admin on the real server (threads-ux-v2 H2, D11): Maya creates a project
 * (Admin > Projects), changes the default agent (Admin > Threads) and adds a pooled account, which
 * asks for the pooled-login acceptance (Admin > Account pool).
 *
 * Changing a setting and recording the acceptance need a recent sign-in (step-up, 15 minutes), and
 * the global setup signed Maya in at the start of the run, so this journey signs her in again.
 */

/** The second repository `dev/e2e.sh` puts on the allow-list (`WRAPT__THREADS__REPOS`). */
const REPO = 'acme-e2e/site';

/** A new context signed in as Maya just now (the login form, as the global setup does). */
async function freshMaya(browser: Browser): Promise<BrowserContext> {
  const context = await browser.newContext();
  const page = await context.newPage();
  await page.goto('/login');
  await submitSignInForm(page, MAYA);
  await page.waitForURL((url) => url.pathname === '/');
  await page.close();
  return context;
}

/** Opens Admin > Projects > Default > a tab (isolation is off: Default is the one project). */
async function openDefaultProject(page: Page, tab: 'Repos' | 'General'): Promise<void> {
  await page.goto('/admin/projects');
  await expect(page.getByRole('heading', { level: 2, name: 'Projects' })).toBeVisible();
  await page.getByRole('button', { name: 'Open Default' }).click();
  await page
    .getByRole('navigation', { name: 'Project sections' })
    .getByRole('button', { name: tab })
    .click();
}

/** Sets the default agent on Admin > Threads. */
async function setDefaultAgent(page: Page, agent: 'Claude Code' | 'Codex'): Promise<void> {
  await page.goto('/admin/threads.settings');
  const group = page.getByRole('group', { name: 'Default agent' });
  const button = group.getByRole('button', { name: agent, exact: true });
  await expect(button).toBeVisible();
  if ((await button.getAttribute('aria-pressed')) !== 'true') await button.click();
  await expect(button).toHaveAttribute('aria-pressed', 'true');
}

test('@THR-FR-1 an admin binds a repo to the project and a new thread lists it, then unbinds it', async ({
  browser,
}) => {
  test.setTimeout(120_000);
  const context = await freshMaya(browser);
  try {
    const page = await context.newPage();

    // 1. Admin > Projects > Default > Repos: a repo and its base branch (PJ5: one repo list per
    // project; the Threads project screens are gone).
    await openDefaultProject(page, 'Repos');
    await page.getByRole('textbox', { name: 'Repository (owner/name)' }).fill(REPO);
    await page.getByRole('textbox', { name: 'Base branch for the new repo' }).fill('trunk');
    await expectNoSeriousA11yViolations(page);
    await page.getByRole('button', { name: 'Add repo' }).click();
    const row = page.getByRole('row', { name: new RegExp(REPO) });
    await expect(row).toBeVisible();
    await expect(row.getByRole('textbox', { name: `Base branch of ${REPO}` })).toHaveValue('trunk');

    // 2. The composer's project chip lists it, read-only, with its base branch.
    await page.goto('/threads');
    await page.getByTitle('Project and the repos it checks out').click();
    const start = page.getByRole('dialog', { name: 'Project' });
    await expect(start.getByText(/^Repos it will check out/)).toBeVisible();
    await expect(start.getByText(REPO)).toBeVisible();
    await expect(start.getByText('trunk')).toBeVisible();
    await expectNoSeriousA11yViolations(page);

    // 3. Removing it takes it off the list again.
    await openDefaultProject(page, 'Repos');
    await page.getByRole('button', { name: `Remove ${REPO}` }).click();
    await expect(page.getByRole('row', { name: new RegExp(REPO) })).toHaveCount(0);
  } finally {
    await context.close();
  }
});

test('@THR-FR-1 an admin changes the default agent and the new-thread composer follows', async ({
  browser,
}) => {
  test.setTimeout(120_000);
  const context = await freshMaya(browser);
  const page = await context.newPage();
  try {
    await setDefaultAgent(page, 'Codex');
    await expectNoSeriousA11yViolations(page);

    // The model chip shows Codex's model, and its tab is marked Default.
    await page.goto('/threads');
    await page.getByTitle('Agent, model and reasoning').click();
    const start = page.getByRole('dialog', { name: 'Agent, model and reasoning' });
    await expect(start.getByRole('tab', { name: 'Codex' })).toContainText('Default');
    await expect(start.getByRole('tab', { name: 'Codex' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await expect(start.getByRole('tab', { name: 'Claude Code' })).not.toContainText('Default');
  } finally {
    // The other journeys start Claude Code threads: put the default back.
    await setDefaultAgent(page, 'Claude Code');
    await context.close();
  }
});

test('@THR-FR-1 @THR-FR-30 an admin adds a pooled account, records the acceptance, and the old pool path leads here', async ({
  browser,
}) => {
  test.setTimeout(120_000);
  const stamp = Date.now().toString(36);
  const label = `e2e-pool-ui-${stamp}`;
  const context = await freshMaya(browser);
  try {
    const page = await context.newPage();

    // 1. /threads/pool is gone from Threads: it leads to the Admin section.
    await page.goto('/threads/pool');
    await expect(page).toHaveURL((url) => url.pathname === '/admin/threads.pool');
    await expect(page.getByRole('heading', { level: 2, name: 'Account pool' })).toBeVisible();

    // 2. Add account: a shared Claude account. No acceptance exists yet, so the section asks.
    await page.getByRole('button', { name: 'Add account' }).click();
    const add = page.getByRole('dialog', { name: 'Add account' });
    await add.getByRole('button', { name: 'Details (optional)' }).click();
    await add.getByLabel('Label', { exact: true }).fill(label);
    await add.getByLabel('Plan', { exact: true }).fill('Claude Max');
    await expectNoSeriousA11yViolations(page);
    await add.getByRole('button', { name: 'Add account' }).click();
    await expect(add).toHaveCount(0);
    const accept = page.getByRole('dialog', { name: 'Record pooled-login acceptance' });
    await expect(accept).toBeVisible();
    await accept.getByLabel('Note', { exact: true }).fill('E2E: shared logins accepted');
    await expectNoSeriousA11yViolations(page);
    await accept.getByRole('button', { name: 'Record acceptance' }).click();
    await expect(accept).toHaveCount(0);

    // 3. The account is listed as a shared login, and nothing waits for acceptance.
    const row = page.getByRole('row', { name: new RegExp(label) });
    await expect(row).toBeVisible();
    await expect(row.getByText('Shared login')).toBeVisible();
    await expect(page.getByText(/waiting for shared-login acceptance/)).toHaveCount(0);

    // 4. `?accept=1` opens the acceptance dialog; closing it strips the parameter.
    await page.goto('/admin/threads.pool?accept=1');
    const again = page.getByRole('dialog', { name: 'Record pooled-login acceptance' });
    await expect(again).toBeVisible();
    await again.getByRole('button', { name: 'Cancel' }).click();
    await expect(again).toHaveCount(0);
    await expect(page).toHaveURL((url) => !url.searchParams.has('accept'));
    await expectNoSeriousA11yViolations(page);
  } finally {
    await context.close();
  }
});

test('@THR-FR-161 @THR-FR-162 @THR-FR-164 @THR-FR-165 an admin writes a skill, edits it into a second version, picks it for a project and a thread, and deletes it', async ({
  browser,
}) => {
  test.setTimeout(120_000);
  const stamp = Date.now().toString(36);
  const skill = `e2e-skill-${stamp}`;
  const project = 'Default';
  const context = await freshMaya(browser);
  try {
    const page = await context.newPage();
    await page.goto('/admin/threads.skills');
    await expect(page.getByRole('heading', { level: 2, name: 'Skills' })).toBeVisible();
    // The built-ins are listed with their lock tag and no version.
    const builtin = page.getByRole('row', { name: /wrapt-context/ });
    await expect(builtin.getByText('built-in')).toBeVisible();

    // 1. New skill: the description goes to the SKILL.md frontmatter.
    await page.getByRole('button', { name: 'New skill' }).click();
    const editor = page.getByRole('dialog', { name: 'New skill' });
    await editor.getByLabel('Name', { exact: true }).fill(skill);
    await editor.getByLabel('Description', { exact: true }).fill('Written by the Admin journey');
    await editor.getByLabel('SKILL.md', { exact: true }).fill('# E2E skill\n\nDo the thing.');
    await expectNoSeriousA11yViolations(page);
    await editor.getByRole('button', { name: 'Create skill' }).click();
    await expect(editor).toHaveCount(0);
    const drawer = page.getByRole('dialog', { name: skill });
    await expect(drawer.getByRole('heading', { name: 'E2E skill' })).toBeVisible();
    await expect(drawer.getByText('First version')).toBeVisible();

    // 2. Edit: a second version appears in the history, with Restore for the first.
    await drawer.getByRole('button', { name: 'Edit' }).click();
    const edit = page.getByRole('dialog', { name: `Edit ${skill}` });
    await edit.getByLabel('Change note', { exact: true }).fill('Second look');
    await edit.getByLabel('SKILL.md', { exact: true }).fill('# E2E skill\n\nDo the thing twice.');
    await edit.getByRole('button', { name: 'Save new version' }).click();
    await expect(edit).toHaveCount(0);
    await expect(drawer.getByText('Do the thing twice.')).toBeVisible();
    await expect(drawer.getByText('Second look')).toBeVisible();
    await expect(drawer.getByRole('button', { name: 'Restore v1' })).toBeVisible();
    await expectNoSeriousA11yViolations(page);
    await drawer.getByRole('button', { name: 'Close' }).first().click();

    // 3. The project takes it into its skillset (Admin > Projects > Default > Repos > Skills).
    await openDefaultProject(page, 'Repos');
    await page.getByRole('button', { name: 'Edit skills' }).click();
    const picker = page.getByRole('dialog', { name: `Skills for threads in ${project}` });
    await picker.getByRole('checkbox', { name: skill }).click();
    await picker.getByRole('button', { name: 'Save skills' }).click();
    await expect(picker).toHaveCount(0);
    await expect(page.getByRole('list', { name: 'Library skills' }).getByText(skill)).toBeVisible();

    // 4. The composer's Skills panel prefills it from the current project; built-ins are always on.
    await page.goto('/threads');
    await page.getByRole('button', { name: 'Add' }).click();
    await page.getByRole('menuitem', { name: /^Skills/ }).click();
    const start = page.getByRole('group', { name: 'Skills' });
    await expect(start.getByRole('checkbox', { name: skill })).toBeChecked();
    await expect(start.getByText('Built-in, always on')).toBeVisible();
    await expect(start.getByText('wrapt-context')).toBeVisible();

    // 5. Delete asks first, names the project, and removes the skill.
    await page.goto('/admin/threads.skills');
    await page.getByRole('row', { name: new RegExp(skill) }).click();
    await page.getByRole('dialog', { name: skill }).getByRole('button', { name: 'Delete' }).click();
    const confirm = page.getByRole('dialog', { name: `Delete ${skill}?` });
    await expect(confirm.getByText(new RegExp(`Used by ${project}`))).toBeVisible();
    await confirm.getByRole('button', { name: 'Delete skill' }).click();
    await expect(confirm).toHaveCount(0);
    await expect(page.getByRole('row', { name: new RegExp(skill) })).toHaveCount(0);
  } finally {
    await context.close();
  }
});
