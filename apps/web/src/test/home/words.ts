import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';

/*
 * Home's row of words (Home Focus, D3): each list is
 * behind its word. These helpers find a word and open its list, as a person does.
 */

const escape = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/** The word of a list ("Needs you 7"), by its label. */
export function findWord(label: string): Promise<HTMLElement> {
  return screen.findByRole('button', { name: new RegExp(`^${escape(label)}(\\s|$)`) });
}

/** The word of a list, or `null` when Home has none. */
export function queryWord(label: string): HTMLElement | null {
  return screen.queryByRole('button', { name: new RegExp(`^${escape(label)}(\\s|$)`) });
}

/** Opens the list of `label` (unless it is open) and returns it: a region named by the word. */
export async function openList(label: string): Promise<HTMLElement> {
  const word = await findWord(label);
  if (word.getAttribute('aria-expanded') !== 'true') await userEvent.click(word);
  return screen.findByRole('region', { name: label });
}
