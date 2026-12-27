import type { PoolBucket } from '../types';

export type PoolDialog =
  | { kind: 'add' }
  | { kind: 'accept' }
  | { kind: 'credential'; bucket: PoolBucket }
  | { kind: 'edit'; bucket: PoolBucket }
  | { kind: 'slots'; bucket: PoolBucket }
  | { kind: 'remove'; bucket: PoolBucket };
