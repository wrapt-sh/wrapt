import type { ProblemDocument } from '@wrapt/api-client/query';
import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { MERGED } from '@/shell/mocks/fixtures';
import { createMockRefResolver } from '@/shell/mocks/resolver';
import { currentMockSession, mockState, mockUserOf } from './state';
import { authenticate, listParams, problem } from './http';
import { resolveMockAb } from './ab';
import { resolveMockBoard } from './boards';
import { resolveMockCampaignRef } from './campaigns';
import { resolveMockCrmRef } from './crm';
import { resolveMockContactRef } from './directory';
import { resolveMockLoop, resolveMockLoopFixtureRef } from './loops';
import { resolveMockMeeting } from './meetings';
import { resolveMockNote } from './notes';
import { resolveMockThread } from './threads';
import { resolveMockTaskRef } from './tasks';

/** The time the stand-in takes to answer, as the in-process resolver did in the app. */
const REF_DELAY_MS = 120;

/** One resolver shared by single/batch refs and comments' readable-subject check. */
export async function resolveMockRef(ref: string): Promise<ResolvedRefDto | undefined> {
  const auth = authenticate();
  if (auth instanceof Response) return undefined;
  if (/^T-\d+$/i.test(ref)) return resolveMockTaskRef(ref);
  const note = resolveMockNote(ref, auth.session.userId);
  if (note) return note;
  const ab = resolveMockAb(ref, auth.session.userId);
  if (ab) return ab;
  const board = resolveMockBoard(ref, auth.session.userId);
  if (board) return board;
  const loop = resolveMockLoop(ref, auth.session.userId);
  if (loop) return loop;
  const fixture = resolveMockLoopFixtureRef(ref);
  if (fixture) return fixture;
  const meeting = resolveMockMeeting(ref, auth.session.userId);
  if (meeting) return meeting;
  const thread = resolveMockThread(ref, auth.session.userId);
  if (thread) return thread;
  const campaign = resolveMockCampaignRef(ref, auth.session.userId);
  if (campaign) return campaign;
  // The shell's merge fixtures (C-912 into C-7) keep their meaning for the comments tests.
  const crm = Object.hasOwn(MERGED, ref.toUpperCase())
    ? undefined
    : (resolveMockContactRef(ref, auth.user) ?? resolveMockCrmRef(ref, auth.session.userId));
  if (crm) return crm;
  const role = mockState.users.find((u) => u.id === auth.session.userId)?.role ?? auth.user.role;
  const answer = await createMockRefResolver({
    user: { role, dataClasses: auth.user.dataClasses.map((c) => `dc:${c}`) },
  }).resolve(ref);
  delete answer.can_restore;
  return answer;
}

/**
 * `GET /api/v1/refs/{ref}` over the in-process resolver's data (plan D25): what `pnpm dev:mock`
 * answers now that the shell resolves refs over HTTP. Like the server, an unknown or invisible
 * ref is a 200 with `state: unavailable`, and no session is a 401.
 */
export const refHandlers: HttpHandler[] = [
  http.get('/api/v1/refs\\:resolve', async ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, ['refs']);
    if (params instanceof Response) return params;
    const refs = params.get('refs')?.split(',') ?? [];
    if (refs.length < 1 || refs.length > 100 || refs.some((r) => r.trim() === ''))
      return problem(422, 'invalid_query', 'Use 1 to 100 refs');
    return HttpResponse.json(
      { items: await Promise.all(refs.map((ref) => resolveMockRef(ref))) },
      { headers: { 'Cache-Control': 'no-store' } },
    );
  }),
  http.get<{ ref: string }, never, ResolvedRefDto | ProblemDocument>(
    '/api/v1/refs/:ref',
    async ({ params }) => {
      const session = currentMockSession();
      const mockUser = session ? mockUserOf(session.userId) : undefined;
      if (!session || !mockUser) {
        const body: ProblemDocument = {
          type: 'https://wrapt.example/problems/unauthenticated',
          title: 'Sign in to continue',
          status: 401,
          code: 'unauthenticated',
        };
        return HttpResponse.json(body, {
          status: 401,
          headers: { 'Content-Type': 'application/problem+json' },
        });
      }
      const role = mockState.users.find((u) => u.id === mockUser.user.id)?.role ?? mockUser.role;
      if (/^T-\d+$/i.test(params.ref)) {
        return HttpResponse.json(resolveMockTaskRef(params.ref), {
          headers: { 'Cache-Control': 'no-store' },
        });
      }
      const campaign = resolveMockCampaignRef(params.ref, mockUser.user.id);
      if (campaign)
        return HttpResponse.json(campaign, { headers: { 'Cache-Control': 'no-store' } });
      // `C-`, `P-` and `D-` keys, as the batch resolver above answers them.
      const crm = Object.hasOwn(MERGED, params.ref.toUpperCase())
        ? undefined
        : (resolveMockContactRef(params.ref, mockUser) ??
          resolveMockCrmRef(params.ref, mockUser.user.id));
      if (crm) return HttpResponse.json(crm, { headers: { 'Cache-Control': 'no-store' } });
      const resolver = createMockRefResolver({
        user: { role, dataClasses: mockUser.dataClasses.map((c) => `dc:${c}`) },
        delayMs: REF_DELAY_MS,
      });
      const answer = await resolver.resolve(params.ref);
      // The server has no `can_restore`; the stand-in must not claim more than the contract.
      delete answer.can_restore;
      return HttpResponse.json(answer, { headers: { 'Cache-Control': 'no-store' } });
    },
  ),
];
