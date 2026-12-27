const KEY_SUFFIX = /\s+(?:API\s+)?key$/i;

/** "A", "A and B", "A, B and C". */
function joinNames(names: readonly string[]): string {
  if (names.length <= 1) return names.join('');
  return `${names.slice(0, -1).join(', ')} and ${names.at(-1) ?? ''}`;
}

/**
 * The line under the composer for the credentials a thread's owner has not added, from the
 * labels the server lists (`credentials_missing`): "No Acme key: this thread runs without Acme."
 * A label that does not end in "key" is named as it is.
 */
export function missingCredentialsText(labels: readonly string[]): string {
  const items = labels.map((raw) => {
    const label = raw.trim();
    return KEY_SUFFIX.test(label)
      ? { isKey: true, shown: label.replace(KEY_SUFFIX, '') }
      : { isKey: false, shown: label };
  });
  const many = items.length > 1;
  const allKeys = items.every((item) => item.isKey);
  const subject = joinNames(items.map((item) => item.shown));
  const what = allKeys ? `${subject} ${many ? 'keys' : 'key'}` : subject;
  const without = many ? 'them' : allKeys ? subject : 'it';
  return `No ${what}: this thread runs without ${without}.`;
}
