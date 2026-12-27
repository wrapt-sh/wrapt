/**
 * The Notes view bar's subtitle (mockup `vNotes`: "N pages · agents read and write here too").
 * Without a count (the trees are still loading, or one failed) only the sentence shows, capitalised.
 */
export function notesSubtitle(count: number | undefined): string {
  if (count === undefined) return 'Agents read and write here too';
  return `${String(count)} ${count === 1 ? 'page' : 'pages'} · agents read and write here too`;
}
