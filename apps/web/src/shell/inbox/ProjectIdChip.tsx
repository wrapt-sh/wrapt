import { useProjects } from '@/shell/projects/current';
import { ProjectChip } from '@/shell/projects/ProjectChip';

/**
 * The chip of the project an Inbox row, a review row or a search hit belongs to (PRJ-FR-40). It
 * resolves the name from the bootstrap projects and renders nothing when the person has one
 * project (or none, projects off) or the id is not among theirs: never an id in the UI.
 */
export function ProjectIdChip({ projectId }: { projectId: string }) {
  const { enabled, projects } = useProjects();
  if (!enabled || projects.length < 2) return null;
  const project = projects.find((p) => p.id === projectId);
  if (!project) return null;
  return <ProjectChip slug={project.slug} name={project.name} />;
}
