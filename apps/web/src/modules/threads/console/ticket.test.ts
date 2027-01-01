import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, beforeAll, expect, it } from 'vitest';
import { getTicket } from './ticket';

const detail = "The terminal opens after the next start of this thread's machine.";
const server = setupServer(
  http.post('*/api/v1/threads/:key/console/ticket', () =>
    HttpResponse.json(
      {
        type: 'https://wrapt.example/problems/terminal_after_restart',
        title: 'Conflict',
        status: 409,
        code: 'terminal_after_restart',
        detail,
      },
      { status: 409, headers: { 'content-type': 'application/problem+json' } },
    ),
  ),
);
beforeAll(() => {
  server.listen();
});
afterAll(() => {
  server.close();
});

it('keeps the words of the server when it gives no ticket', async () => {
  await expect(getTicket('TH-1')).rejects.toMatchObject({ status: 409, reason: detail });
});
