import type { Task } from '../types';
import { storyRows, storyViewer } from './story-data';

const row = storyRows[0];
if (!row) throw new Error('Missing task story');
export const panelStoryTask: Task = {
  ...row,
  ref: row.key,
  number: 1,
  description_md: 'A clearer invitation flow for new teammates.',
  description_rev: 2,
  created_at: row.updated_at,
  created_by: { user_id: storyViewer.id, via: { type: 'user', user_id: storyViewer.id } },
  updated_by: { user_id: storyViewer.id, via: { type: 'user', user_id: storyViewer.id } },
  archived_at: null,
  deleted_at: null,
  url: '/tasks/T-1',
  status_category: 'unstarted',
  started_at: null,
  completed_at: null,
  canceled_at: null,
  cancel_reason: null,
  custom: {},
  visibility: 'restricted',
  principals: [storyViewer.id],
  data_class: null,
  origin_channel: 'ui',
  ai_provenance: null,
  idempotency_key: null,
  attachments: null,
  subscribed: false,
  source: null,
  suggestion: null,
};
