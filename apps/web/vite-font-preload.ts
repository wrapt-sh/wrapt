import type { HtmlTagDescriptor, Plugin } from 'vite';

/** The two latin subsets the shell preloads (ADR-0020 fonts budget: 2 files). */
export const REQUIRED_FONTS = [
  /(?:^|\/)inter-latin-opsz-normal-[\w-]+\.woff2$/,
  /(?:^|\/)jetbrains-mono-latin-wght-normal-[\w-]+\.woff2$/,
];
const FONT_NAMES = ['inter-latin-opsz-normal-*.woff2', 'jetbrains-mono-latin-wght-normal-*.woff2'];

/** Preload tags for the required fonts among the emitted `fileNames`; throws when one is missing. */
export function fontPreloadTags(fileNames: string[], base: string): HtmlTagDescriptor[] {
  const prefix = base.endsWith('/') ? base : `${base}/`;
  return REQUIRED_FONTS.map((pattern, i) => {
    const file = fileNames.find((name) => pattern.test(name));
    if (file === undefined) {
      throw new Error(
        `vite-font-preload: no ${FONT_NAMES[i] ?? 'font'} in the bundle; did Fontsource rename it?`,
      );
    }
    return {
      tag: 'link',
      attrs: {
        rel: 'preload',
        as: 'font',
        type: 'font/woff2',
        href: `${prefix}${file}`,
        crossorigin: '',
      },
      injectTo: 'head',
    };
  });
}

/** Build-only plugin: injects `<link rel="preload" as="font">` for the two latin fonts. */
export function fontPreload(): Plugin {
  let base = '/';
  return {
    name: 'wrapt:font-preload',
    apply: 'build',
    configResolved(config) {
      base = config.base;
    },
    transformIndexHtml: {
      order: 'post',
      handler(_html, ctx) {
        if (!ctx.bundle) return [];
        return fontPreloadTags(Object.keys(ctx.bundle), base);
      },
    },
  };
}
