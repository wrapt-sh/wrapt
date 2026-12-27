import { Mark, mergeAttributes } from '@tiptap/core';
import { isAllowedHref } from './href.ts';

declare module '@tiptap/core' {
  interface Commands<ReturnType> {
    link: {
      /** Applies a link to the selection; refuses an href that `isAllowedHref` rejects. */
      setLink: (attributes: { href: string }) => ReturnType;
      unsetLink: () => ReturnType;
    };
  }
}

/**
 * The Wrapt link mark (D7): `href` only, no linkifyjs. `isAllowedHref` guards the input
 * (`parseHTML`, `setLink`) and the output (`renderHTML` renders a disallowed href as an anchor
 * without `href`).
 */
export const WraptLink = Mark.create({
  name: 'link',
  inclusive: false,
  addOptions() {
    return { HTMLAttributes: {} };
  },
  addAttributes() {
    return {
      href: {
        isRequired: true,
        parseHTML: (element) => element.getAttribute('href'),
        rendered: false,
      },
    };
  },
  parseHTML() {
    return [
      {
        tag: 'a[href]',
        getAttrs: (element) => (isAllowedHref(element.getAttribute('href')) ? null : false),
      },
    ];
  },
  renderHTML({ mark, HTMLAttributes }) {
    const href: unknown = mark.attrs['href'];
    if (!isAllowedHref(href)) return ['a', {}, 0];
    return [
      'a',
      mergeAttributes(this.options.HTMLAttributes, HTMLAttributes, {
        href,
        rel: 'noopener noreferrer nofollow',
        target: '_blank',
      }),
      0,
    ];
  },
  addCommands() {
    return {
      setLink:
        (attributes) =>
        ({ commands }) =>
          isAllowedHref(attributes.href) ? commands.setMark(this.name, attributes) : false,
      unsetLink:
        () =>
        ({ commands }) =>
          commands.unsetMark(this.name, { extendEmptyMarkRange: true }),
    };
  },
});
