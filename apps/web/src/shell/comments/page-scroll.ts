import { useCallback, useEffect, useState } from 'react';

interface Layout {
  list: HTMLOListElement | null;
  scroll: HTMLElement | null;
  offset: number;
  page: boolean;
}
function pageScroll(list: HTMLElement): HTMLElement | null {
  // Skip the stream's fallback wrapper: a host's scroll container owns the whole entity page.
  let parent = list.parentElement?.parentElement ?? null;
  while (parent) {
    if (
      parent.hasAttribute('data-page-scroll') ||
      /auto|scroll/.test(getComputedStyle(parent).overflowY)
    )
      return parent;
    parent = parent.parentElement;
  }
  return null;
}
const offsetOf = (list: HTMLElement, scroll: HTMLElement) =>
  Math.max(
    0,
    list.getBoundingClientRect().top -
      scroll.getBoundingClientRect().top +
      scroll.scrollTop -
      scroll.clientTop,
  );

/** Account for the entity details above the list without needing a package-level scrollMargin. */
export function useCommentScroll() {
  const [layout, setLayout] = useState<Layout>({
    list: null,
    scroll: null,
    offset: 0,
    page: false,
  });
  const listRef = useCallback((list: HTMLOListElement | null) => {
    if (!list) return;
    const page = pageScroll(list),
      scroll = page ?? list.parentElement;
    if (scroll) setLayout({ list, scroll, offset: offsetOf(list, scroll), page: page !== null });
  }, []);
  const { list, scroll } = layout;
  useEffect(() => {
    if (!list || !scroll) return;
    const observer = new ResizeObserver(() => {
      const offset = offsetOf(list, scroll);
      setLayout((previous) => (previous.offset === offset ? previous : { ...previous, offset }));
    });
    observer.observe(list);
    observer.observe(scroll);
    return () => {
      observer.disconnect();
    };
  }, [list, scroll]);
  return {
    listRef,
    scrollElement: layout.scroll,
    offset: layout.offset,
    hasPageScroll: layout.page,
  };
}
