import type { OutreachSendRequest } from '@wrapt/api-client/platform';
import { MOCK_USERS } from './fixtures';

/**
 * The sends the mock mail server starts with (ADR-0110, fictional data). Each belongs to one
 * sender; the Sent panel and the list endpoint show a person their own only.
 */
export interface MockSend {
  /** The sender's user id. */
  userId: string;
  /** The `Idempotency-Key` header of the request that made it. */
  key: string;
  /** The request body it was made from, to tell a replay from a reused key (seeds have none). */
  print?: string;
  request: OutreachSendRequest;
}

export const MOCK_SEND_ID = (n: number): string =>
  `0192f3a0-0000-7000-8000-0000000d${String(n).padStart(4, '0')}`;

const MAYA = MOCK_USERS[0]?.user.id ?? '';
const TOM = MOCK_USERS[1]?.user.id ?? '';
const MAYA_SENDER = { name: 'Maya Lind', address: 'maya@wrapt.example' };
const hoursAgo = (n: number): string => new Date(Date.now() - n * 3_600_000).toISOString();

export function initialMockSends(): MockSend[] {
  return [
    {
      userId: MAYA,
      key: 'seed-maya-1',
      request: {
        id: MOCK_SEND_ID(1),
        status: 'sent',
        to: ['jonas@kestrel-robotics.example'],
        cc: [],
        subject: 'Kestrel Robotics: next steps after the intro call',
        source_ref: { kind: 'crm_company', ref: 'C-1' },
        subject_refs: ['C-1'],
        sender: MAYA_SENDER,
        created_at: hoursAgo(30),
        sent_at: hoursAgo(30),
      },
    },
    {
      userId: MAYA,
      key: 'seed-maya-2',
      request: {
        id: MOCK_SEND_ID(2),
        status: 'sent',
        to: ['lea@tessellate.example'],
        cc: ['sam@driftwood.example'],
        subject: 'Intro to the trial workspace',
        source_ref: { kind: 'crm_company', ref: 'C-2' },
        subject_refs: ['C-2'],
        sender: MAYA_SENDER,
        created_at: hoursAgo(5),
        sent_at: hoursAgo(5),
      },
    },
    {
      userId: TOM,
      key: 'seed-tom-1',
      request: {
        id: MOCK_SEND_ID(3),
        status: 'sent',
        to: ['grace.lin@brightline.example'],
        cc: [],
        subject: 'Follow-up on the platform review',
        source_ref: { kind: 'crm_company', ref: 'C-3' },
        subject_refs: ['C-3'],
        sender: { name: 'Tom Becker', address: 'tom@wrapt.example' },
        created_at: hoursAgo(8),
        sent_at: hoursAgo(8),
      },
    },
  ];
}
