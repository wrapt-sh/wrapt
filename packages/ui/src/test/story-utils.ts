/** The computed colour a token resolves to in the current theme, as the browser reports it. */
export function tokenColor(token: string): string {
  const probe = document.createElement('span');
  probe.style.color = `var(${token})`;
  document.body.append(probe);
  const value = getComputedStyle(probe).color;
  probe.remove();
  return value;
}

/** True when the element shows a visible outline (the base `:focus-visible` rule, not removed by a utility). */
export function hasFocusOutline(el: Element): boolean {
  const { outlineStyle, outlineWidth } = getComputedStyle(el);
  return outlineStyle !== 'none' && outlineWidth !== '0px';
}

/** True when the element shows a focus ring drawn as a box-shadow (fields: Input, Select trigger). */
export function hasFocusRing(el: Element): boolean {
  return getComputedStyle(el).boxShadow !== 'none';
}
