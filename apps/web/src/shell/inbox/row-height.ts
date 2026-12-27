/**
 * The inbox row height in px: 40 on desktop, 48 on a phone, where buttons are 44 px tall (OS3e).
 * The row and the virtual grid's offsets both read it, so positioned rows never overlap or gap.
 */
export function inboxRowHeight(phone: boolean): number {
  return phone ? 48 : 40;
}
