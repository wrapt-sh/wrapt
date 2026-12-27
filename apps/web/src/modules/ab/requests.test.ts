import { describe, expect, it } from 'vitest';
import { readPage } from './requests';

describe('readPage', () => {
  it("renames a row's decision outcome so it cannot replace the full experiment's decision object", async () => {
    const data = {
      items: [
        { key: 'AB-12', status: 'decided', decision: 'ship' },
        { key: 'AB-14', status: 'running' },
      ],
    };
    const result = await readPage(Promise.resolve({ data, response: new Response() }) as never);
    expect(result.data?.items[0]).toEqual({
      key: 'AB-12',
      status: 'decided',
      decision_outcome: 'ship',
    });
    expect(result.data?.items[0]).not.toHaveProperty('decision');
    expect(result.data?.items[1]).not.toHaveProperty('decision_outcome');
  });
});
