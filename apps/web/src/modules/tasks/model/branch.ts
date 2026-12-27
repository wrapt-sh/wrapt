/** TSK-FR-52: a copyable ASCII branch name, at most 60 characters. */
export function branchName(key: string, title: string): string {
  const prefix = `${key.toLowerCase()}/`;
  const slug =
    title
      .normalize('NFKD')
      .replace(/[\u0300-\u036f]/g, '')
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '') || 'task';
  return prefix + slug.slice(0, Math.max(0, 60 - prefix.length)).replace(/-+$/, '');
}
