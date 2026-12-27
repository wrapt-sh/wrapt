import {
  Children,
  isValidElement,
  useMemo,
  useRef,
  useState,
  type ComponentProps,
  type ReactNode,
} from 'react';
import ReactMarkdown, { type Components, type ExtraProps } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { cn } from '../lib/cn';
import { Button } from './button';
import { remarkWraptTokens } from './markdown-plugin';

export interface MarkdownProps {
  markdown: string;
  renderRef?: (ref: string, label: string | undefined) => ReactNode;
  renderMention?: (handle: string) => ReactNode;
  className?: string;
}

/** Only explicit web/mail links and local root/fragment links may navigate. */
function safeUrl(url: string): string | undefined {
  if (/^(https?:|mailto:)/i.test(url)) return url;
  if (url.startsWith('#') || (url.startsWith('/') && !url.startsWith('//') && !/[\s\\]/.test(url)))
    return url;
  return undefined;
}

function ImagePlaceholder({ src, alt }: { src: string | undefined; alt: string | undefined }) {
  const [loaded, setLoaded] = useState<string>();
  let host: string | undefined;
  try {
    const url = new URL(src ?? '');
    if (url.protocol === 'https:' || url.protocol === 'http:') host = url.host;
  } catch {
    // A relative or malformed source cannot load until there is a trusted media host.
  }
  if (src && host && loaded === src) {
    return <img src={src} alt={alt ?? ''} className="my-2 max-h-96 max-w-full rounded-sm" />;
  }
  return (
    <span className="my-1 inline-flex max-w-full flex-wrap items-center gap-2 rounded-sm border border-line px-2 py-1 text-sm text-fg-2">
      {alt ? <span>{alt}</span> : null}
      {host && src ? (
        <Button
          size="sm"
          onClick={() => {
            setLoaded(src);
          }}
        >
          Image from {host} · Load
        </Button>
      ) : (
        <span>Image unavailable</span>
      )}
    </span>
  );
}

// Keep this component type stable so a parent render does not reset image consent.
function MarkdownImage({ src, alt }: ComponentProps<'img'>) {
  return <ImagePlaceholder src={typeof src === 'string' ? src : undefined} alt={alt} />;
}

function CodeBlock({ children }: { children?: ReactNode }) {
  const pre = useRef<HTMLPreElement>(null);
  async function copy(): Promise<void> {
    try {
      await navigator.clipboard.writeText(pre.current?.textContent ?? '');
    } catch {
      // Clipboard access may be unavailable or denied; the code stays selectable.
    }
  }
  return (
    <div className="my-2 overflow-hidden rounded-sm border border-line bg-sunken">
      <div className="flex justify-end border-b border-line px-1 py-0.5">
        <Button size="sm" variant="ghost" onClick={() => void copy()}>
          Copy
        </Button>
      </div>
      <pre ref={pre} className="overflow-x-auto p-3 font-mono text-sm">
        {children}
      </pre>
    </div>
  );
}

type TokenProps = ExtraProps & { children?: ReactNode };

// Stable ancestors preserve image consent when the host rerenders a list, table or link.
const MARKDOWN_COMPONENTS: Components = {
  a: ({ href, children }) => {
    if (!href) return <span>{children}</span>;
    const external = /^https?:/i.test(href);
    return (
      <a
        href={href}
        className="text-accent-ink underline decoration-accent/40 underline-offset-2 hover:decoration-accent"
        {...(external
          ? { rel: 'noopener noreferrer nofollow', target: '_blank', title: href }
          : {})}
      >
        {children}
      </a>
    );
  },
  img: MarkdownImage,
  pre: CodeBlock,
  code: ({ children }) => (
    <code className="rounded-xs bg-sunken px-1 py-0.5 font-mono text-sm in-[pre]:bg-transparent in-[pre]:p-0">
      {children}
    </code>
  ),
  table: ({ children }) => (
    <div className="my-2 overflow-x-auto">
      <table className="w-full border-collapse text-left text-sm">{children}</table>
    </div>
  ),
  th: ({ children }) => (
    <th className="border border-line bg-sunken px-2 py-1 font-medium">{children}</th>
  ),
  td: ({ children }) => <td className="border border-line px-2 py-1">{children}</td>,
  // GFM task-list checkboxes are read-only; their adjacent text supplies their name.
  li: ({ children, ...props }) => {
    const parts = Children.toArray(children);
    const label = parts
      .filter((part) => typeof part === 'string' || typeof part === 'number')
      .join('')
      .trim();
    return (
      <li className="my-0.5" {...(props.className ? { className: props.className } : {})}>
        {parts.map((part) =>
          isValidElement<ComponentProps<'input'>>(part) && part.type === 'input' ? (
            <input key="task" {...part.props} aria-label={label || 'Task'} />
          ) : (
            part
          ),
        )}
      </li>
    );
  },
};

/** Read-only CommonMark/GFM. All entity rendering is supplied by the host application. */
export function Markdown({ markdown, renderRef, renderMention, className }: MarkdownProps) {
  // With stable renderers the chips keep their place, and their focus, when the host renders again.
  const components = useMemo<
    Components & Record<'wrapt-ref' | 'wrapt-mention', (props: TokenProps) => ReactNode>
  >(
    () => ({
      ...MARKDOWN_COMPONENTS,
      'wrapt-ref': ({ node, children }) => {
        const ref = node?.properties.ref;
        const label = node?.properties.label;
        return renderRef && typeof ref === 'string'
          ? renderRef(ref, typeof label === 'string' ? label : undefined)
          : children;
      },
      'wrapt-mention': ({ node, children }) => {
        const handle = node?.properties.handle;
        return renderMention && typeof handle === 'string' ? renderMention(handle) : children;
      },
    }),
    [renderRef, renderMention],
  );
  return (
    <div
      className={cn(
        'min-w-0 text-md leading-relaxed break-words text-fg [&_p]:my-2 [&_p:first-child]:mt-0 [&_p:last-child]:mb-0 [&_ul]:my-2 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:my-2 [&_ol]:list-decimal [&_ol]:pl-5 [&_h1]:mt-4 [&_h1]:mb-2 [&_h1]:text-xl [&_h1]:font-semibold [&_h2]:mt-3 [&_h2]:mb-2 [&_h2]:text-lg [&_h2]:font-semibold [&_h3]:my-2 [&_h3]:font-semibold [&_blockquote]:border-l-2 [&_blockquote]:border-line-2 [&_blockquote]:pl-3 [&_blockquote]:text-fg-2 [&_hr]:my-3 [&_hr]:border-line',
        className,
      )}
    >
      <ReactMarkdown
        skipHtml
        remarkPlugins={[remarkGfm, remarkWraptTokens]}
        urlTransform={safeUrl}
        components={components}
      >
        {markdown}
      </ReactMarkdown>
    </div>
  );
}
