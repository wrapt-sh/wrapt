import { useQuery } from '@tanstack/react-query';
import { auxQueryOptions, moduleRequest, useCurrentProject } from '@/shell/sdk';

/** What the CRM reads of `GET /projects/{slug}`: the project's currency (a slug or an old slug). */
interface ProjectCurrency {
  currency: string;
}

/**
 * The project's currency, read live (the bootstrap is a snapshot: an archived project is not in it,
 * and a change made in another session would not reach it).
 */
export const projectCurrencyQuery = (slug: string) => ({
  ...auxQueryOptions<ProjectCurrency>({
    module: 'crm',
    name: 'project-currency',
    params: { slug },
    fetch: (signal) =>
      moduleRequest<ProjectCurrency>('GET', '/api/v1/projects/{slug}', {
        pathParams: { slug },
        signal,
      }),
  }),
  staleTime: 15_000,
});

/**
 * The current project's currency (ADR-0112, CP3a): every CRM amount is in it. Until the project
 * answers, the bootstrap's value; `USD` only when neither is known, the value the pipeline's own
 * currency used to fall back to.
 */
export function useProjectCurrency(): string {
  const project = useCurrentProject();
  const slug = project?.slug;
  const live = useQuery({ ...projectCurrencyQuery(slug ?? ''), enabled: slug !== undefined });
  return live.data?.currency ?? project?.currency ?? 'USD';
}
