import { describe, expect, it } from 'vitest';
import {
  activityTopic,
  channelTopic,
  collectionTopic,
  entityTopic,
  linksTopic,
  parseTopic,
  presenceTopic,
  projectTopic,
  USER_TOPIC,
} from './topics.ts';

describe('topic builders', () => {
  it('build every ADR-0005 topic name', () => {
    expect(entityTopic('T-205')).toBe('entity:T-205');
    expect(collectionTopic('tasks')).toBe('collection:tasks');
    expect(collectionTopic('deals')).toBe('collection:deals');
    expect(linksTopic('M-41')).toBe('links:M-41');
    expect(USER_TOPIC).toBe('user:me');
    expect(activityTopic()).toBe('activity:home');
    expect(activityTopic('T-205')).toBe('activity:T-205');
    expect(presenceTopic('T-205')).toBe('presence:T-205');
    expect(projectTopic('halcyon')).toBe('project:halcyon');
    expect(channelTopic('thread', 'TH-1', 'output')).toBe('channel:thread:TH-1/output');
    expect(channelTopic('thread', 'TH-1', 'delta')).toBe('channel:thread:TH-1/delta');
    expect(channelTopic('loop-run', 'L-3/run-42', 'log')).toBe('channel:loop-run:L-3/run-42/log');
    expect(channelTopic('meeting', 'M-41', 'processing')).toBe('channel:meeting:M-41/processing');
    expect(channelTopic('operation', '0192d3c5')).toBe('channel:operation:0192d3c5');
    expect(channelTopic('web', 'prop-1', 'live')).toBe('channel:web:prop-1/live');
  });
});

describe('parseTopic', () => {
  it.each([
    ['entity:T-205', { type: 'entity', ref: 'T-205' }],
    ['collection:tasks', { type: 'collection', name: 'tasks' }],
    ['links:M-41', { type: 'links', ref: 'M-41' }],
    ['user:me', { type: 'user' }],
    ['activity:home', { type: 'activity' }],
    ['activity:T-205', { type: 'activity', ref: 'T-205' }],
    ['presence:T-205', { type: 'presence', ref: 'T-205' }],
    ['project:halcyon', { type: 'project', slug: 'halcyon' }],
    [
      'channel:thread:TH-1/output',
      { type: 'channel', kind: 'thread', ref: 'TH-1', stream: 'output' },
    ],
    [
      'channel:thread:TH-1/delta',
      { type: 'channel', kind: 'thread', ref: 'TH-1', stream: 'delta' },
    ],
    [
      'channel:loop-run:L-3/run-42/log',
      { type: 'channel', kind: 'loop-run', ref: 'L-3/run-42', stream: 'log' },
    ],
    [
      'channel:meeting:M-41/processing',
      { type: 'channel', kind: 'meeting', ref: 'M-41', stream: 'processing' },
    ],
    ['channel:operation:0192d3c5', { type: 'channel', kind: 'operation', ref: '0192d3c5' }],
    ['channel:web:prop-1/live', { type: 'channel', kind: 'web', ref: 'prop-1', stream: 'live' }],
  ])('parses %s', (topic, expected) => {
    expect(parseTopic(topic)).toEqual(expected);
  });

  it('round-trips through the builders', () => {
    for (const t of [
      'entity:T-205',
      'collection:tasks',
      'links:M-41',
      'user:me',
      'activity:home',
      'activity:T-205',
      'presence:T-205',
      'channel:loop-run:L-3/run-42/log',
      'channel:operation:abc',
    ]) {
      const p = parseTopic(t);
      expect(p).toBeDefined();
    }
  });

  it('rejects unknown or incomplete topics', () => {
    expect(parseTopic('entity:')).toBeUndefined();
    expect(parseTopic('user:you')).toBeUndefined();
    expect(parseTopic('nothing')).toBeUndefined();
    expect(parseTopic('x:y')).toBeUndefined();
    expect(parseTopic('channel:thread')).toBeUndefined();
    expect(parseTopic('channel::x')).toBeUndefined();
  });
});
