/**
 * "Maya Lind" becomes "ML"; a single word contributes its first Unicode character. Its own module
 * so the eager account trigger can use it without pulling `Avatar` into the initial bundle.
 */
export function initialsOf(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const letters = words.length > 1 ? [words[0], words[words.length - 1]] : [words[0]];
  return letters
    .map((word) => (word ? Array.from(word)[0] : ''))
    .join('')
    .toUpperCase();
}
