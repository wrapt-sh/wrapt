import { ofPlugin } from './core';
import { mockInbox, raiseMockItem } from './inbox';
import { mockLoops } from './loops';
import { mockReview, seedMockLoopProposals } from './review';
import { mockThreads } from './threads';

/** The loops of the mock world that need no plugin, and what they say without one. */
const CORE_LOOPS: Readonly<Record<string, { name: string; instructions: string; runs?: string }>> =
  {
    'L-2': {
      name: 'Look for library updates',
      instructions:
        'Every night, look for new versions of the libraries that acme-app and acme-cli use. For each one that fixes a security problem, start a thread that updates it and opens a draft PR.',
      runs: 'Two updates found, one draft PR opened',
    },
    'L-4': {
      name: 'Changelog posts for LinkedIn and X',
      instructions:
        'Read the PRs merged to acme-app and acme-cli since the last run. Pick the one or two changes a customer would notice. Draft one LinkedIn post and one X post in our voice: plain, specific, no hype, no emoji. Link the changelog.',
    },
    'L-6': {
      name: 'Triage production errors',
      instructions:
        'Run the triage-errors skill on new production errors from Acme error tracking. For each error with a clear cause, write the fix with a regression test and open a draft PR.',
    },
  };

/**
 * Leaves in the mock world what a Wrapt without plugins has: its threads and loops, two results of
 * a loop to review, and the Inbox items about them, so that lists and their counts agree. Call it
 * after the other seeds.
 */
export function seedCoreWorld(): void {
  for (const [key, record] of mockThreads.threads)
    if (ofPlugin(record.thread)) mockThreads.threads.delete(key);

  for (const [key, loop] of mockLoops.loops) {
    const core = CORE_LOOPS[key];
    if (core === undefined) {
      mockLoops.loops.delete(key);
      continue;
    }
    loop.name = core.name;
    for (const { definition } of loop.versions)
      Object.assign(definition as object, { instructions: core.instructions, writes: [] });
    for (const run of loop.runs) {
      run.summary = core.runs ?? run.summary;
      for (const output of run.outputs) output.tool = null;
    }
  }

  seedMockLoopProposals();
  for (const [key, proposal] of mockReview.items) {
    if (!proposal.source_ref.startsWith('L-4/')) mockReview.items.delete(key);
    else proposal.rationale_md = 'Draft about a change that was merged this week.';
  }

  for (const items of mockInbox.items.values())
    for (const [id, item] of items)
      if (ofPlugin(item) || /^Granola|PC-/.test(`${item.title} ${item.source_ref ?? ''}`))
        items.delete(id);
  for (const proposal of mockReview.items.values())
    for (const reviewer of proposal.reviewers)
      raiseMockItem(reviewer, {
        type_id: 'review.request',
        class: 'review_request',
        severity: 'warn',
        lifecycle: 'condition',
        done_allowed: false,
        source_ref: proposal.key,
        subject_ref: null,
        primary_action: 'review',
        title: `Review ${proposal.key}`,
        body_md: '',
        dedupe_key: `review:${proposal.key}`,
        actor_kind: proposal.proposer.type,
        actor_user_id: proposal.created_by,
        created_at: proposal.created_at,
        updated_at: proposal.updated_at,
      });
  for (const user of mockInbox.items.keys())
    raiseMockItem(user, {
      type_id: 'threads.waiting_for_reply',
      class: 'action_item',
      title: 'Fix the broken links in the docs is waiting for your reply',
      body_md: '',
      subject_ref: 'TH-6',
      primary_action: 'reply',
      lifecycle: 'condition',
      done_allowed: false,
      dedupe_key: 'threads:TH-6:reply',
      created_at: '2026-10-24T08:20:00Z',
      updated_at: '2026-10-24T08:20:00Z',
    });
}
