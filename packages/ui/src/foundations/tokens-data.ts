import tokensCss from '../tokens.css?raw';
import { parseTokenBlocks } from '../tokens/parse';

/** The declared tokens (light, plus every theme-independent one), parsed from the same text the app ships. */
export const ROOT_TOKENS = parseTokenBlocks(tokensCss).root;

export { tokensCss };

const COLOR_VALUE = /^(#|rgba?\(|oklch\(|hsla?\()/;

/** Names of the colour tokens, in file order. */
export const COLOR_TOKENS = Object.entries(ROOT_TOKENS)
  .filter(([, value]) => COLOR_VALUE.test(value))
  .map(([name]) => name);

/** Token names with a prefix, in file order. */
export function tokensWithPrefix(...prefixes: string[]): string[] {
  return Object.keys(ROOT_TOKENS).filter((name) => prefixes.some((p) => name.startsWith(p)));
}
