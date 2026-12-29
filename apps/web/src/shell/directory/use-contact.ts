import { useQuery } from '@tanstack/react-query';
import type { Paths } from '@wrapt/api-client/client';
import type { FetchResultLike } from '@wrapt/api-client/query';
import { auxQueryOptions } from '@/data/bound-queries';
import { moduleRequest } from '@/data/module-api';
import { useCrmOn } from './use-crm-on';

type ResolvedRefs =
  Paths['/api/v1/refs:resolve']['get']['responses'][200]['content']['application/json'];
type Contact = Pick<ResolvedRefs['items'][number], 'state' | 'title'>;

/** What `refs:resolve` takes at once. */
const BATCH = 100;
const OPENS: readonly string[] = ['active', 'archived', 'merged'];

type Take = (batch: Promise<FetchResultLike<ResolvedRefs>>) => void;

let waiting: Map<string, Take[]> | undefined;

/** Contacts asked for in one task go out together: a table has one name in every row. */
function readContact(ref: string): Promise<FetchResultLike<Contact>> {
  if (!waiting) {
    const group = (waiting = new Map<string, Take[]>());
    setTimeout(() => {
      waiting = undefined;
      const refs = [...group.keys()];
      for (let at = 0; at < refs.length; at += BATCH) {
        const some = refs.slice(at, at + BATCH);
        const batch = moduleRequest<ResolvedRefs>('GET', '/api/v1/refs:resolve', {
          query: { refs: some.join(',') },
        });
        for (const one of some)
          group.get(one)?.forEach((take) => {
            take(batch);
          });
      }
    });
  }
  const group = waiting;
  return new Promise<FetchResultLike<ResolvedRefs>>((resolve) => {
    group.set(ref, [...(group.get(ref) ?? []), resolve]);
  }).then((batch) => ({
    ...batch,
    data: batch.data?.items.find((item) => item.ref === ref) ?? {
      state: 'unavailable',
      title: null,
    },
  }));
}

/**
 * Whether a person's or an organization's name (`P-n`, `C-n`) is a link. With the CRM on it always
 * is, and nothing is asked. With the CRM off the contact opens in the panel when another plugin
 * knows it and the reader may see it; otherwise its name stays text, also until the answer is here.
 */
export function useContact(refId: string | undefined): { opens: boolean; name: string | null } {
  const ref = refId ?? '';
  const crm = useCrmOn(ref !== '');
  const query = useQuery({
    ...auxQueryOptions<Contact>({
      module: 'shell',
      name: 'contact',
      params: ref,
      fetch: () => readContact(ref),
    }),
    staleTime: 60_000,
    enabled: !crm && ref !== '',
  });
  if (ref === '') return { opens: false, name: null };
  if (crm) return { opens: true, name: null };
  return { opens: OPENS.includes(query.data?.state ?? ''), name: query.data?.title ?? null };
}
