import { useCurrentProject } from '@/shell/sdk';

/**
 * The slug of the current project (PRD-14), for the `?project=` of the list and count reads. It is
 * `undefined` when the shell knows no project (a server before PJ1a), and then nothing is added.
 */
export function useThreadProject(): string | undefined {
  return useCurrentProject()?.slug;
}

/** `{ project }` when there is a project, else nothing, so a query key only changes with one. */
export const inProject = (project: string | undefined): { project?: string } =>
  project === undefined ? {} : { project };
