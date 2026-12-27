import { useQuery } from '@tanstack/react-query';
import { auxQueryOptions } from '@/shell/sdk';
import { fetchBlob } from '../requests';

/** The raw text of a `blob:<id>` ref (an `output_ref`, a `diff_ref` or a `text_ref`), fetched when asked. */
export function useBlob(threadKey: string, ref: string | undefined, enabled: boolean) {
  const id = ref?.replace(/^blob:/, '');
  return useQuery({
    ...auxQueryOptions<string>({
      module: 'threads',
      name: 'blob',
      params: `${threadKey}:${id ?? ''}`,
      fetch: async (signal) => ({
        data: await fetchBlob(threadKey, id ?? '', signal),
        response: new Response(),
      }),
    }),
    enabled: enabled && id !== undefined,
  });
}
