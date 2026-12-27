import {
  NodeViewContent,
  NodeViewWrapper,
  ReactNodeViewRenderer,
  type NodeViewProps,
} from '@tiptap/react';
import { Icon } from '@wrapt/ui';
import {
  FileText,
  Image as ImageIcon,
  Info,
  CircleCheck,
  OctagonAlert,
  Paperclip,
  TriangleAlert,
} from 'lucide-react';
import type { ReactElement } from 'react';
import { Extension, type Extensions, type Node as TipTapNode } from '@tiptap/core';
import { NodeSelection, Plugin, PluginKey } from '@tiptap/pm/state';
import type { EditorHostServices } from '../types.ts';
import { useServices } from './context.ts';

/** React node views for the Wrapt nodes (plan 4.5). They change rendering, never the schema. */

const attr = (props: NodeViewProps, name: string): unknown => props.node.attrs[name];

function openMode(event: { metaKey: boolean; ctrlKey: boolean }): 'peek' | 'page' {
  return event.metaKey || event.ctrlKey ? 'page' : 'peek';
}

/** The attribute that holds the reference each chip node opens. */
const CHIP_REF_ATTRS = { entityRef: 'ref', childPage: 'note_id' } as const;

const isChipNode = (name: string): name is keyof typeof CHIP_REF_ATTRS =>
  Object.hasOwn(CHIP_REF_ATTRS, name);

/**
 * Opening chips happens inside ProseMirror, not on the node views: `services.renderChip` returns
 * the shell's chip, which is itself a link (ADR-0027), so the wrapper must stay non-interactive
 * (no nested interactive content, one tab stop). Click opens the peek, Mod-click the page; Enter
 * and Mod-Enter do the same for a selected chip. Mod-Enter still submits when no chip is selected.
 */
export function chipOpening(openRef: EditorHostServices['openRef']): Extension {
  return Extension.create({
    name: 'wraptChipOpening',
    // Above Enter and Mod-Enter handlers of the lists, the hard break and the submit shortcut.
    priority: 60000,
    addKeyboardShortcuts() {
      const open = (mode: 'peek' | 'page'): boolean => {
        const { selection } = this.editor.state;
        if (!(selection instanceof NodeSelection) || !isChipNode(selection.node.type.name)) {
          return false;
        }
        openRef(String(selection.node.attrs[CHIP_REF_ATTRS[selection.node.type.name]]), mode);
        return true;
      };
      return { Enter: () => open('peek'), 'Mod-Enter': () => open('page') };
    },
    addProseMirrorPlugins() {
      return [
        new Plugin({
          key: new PluginKey('wraptChipOpening'),
          props: {
            // A pointer click: ProseMirror calls this on mouseup for the node under the pointer.
            handleClickOn(_view, _pos, node, _nodePos, event) {
              if (!isChipNode(node.type.name)) return false;
              openRef(String(node.attrs[CHIP_REF_ATTRS[node.type.name]]), openMode(event));
              return true;
            },
          },
          view: (view) => {
            // The host link must never navigate inside the editor. Keyboard activation of the
            // link (Enter, detail 0) produces a click without a mouseup, so it opens here.
            const onClick = (event: Event): void => {
              if (!(event.target instanceof Element)) return;
              const chip = event.target.closest(
                '[data-type="entity-ref"], [data-type="child-page"]',
              );
              if (chip === null || !view.dom.contains(chip)) return;
              event.preventDefault();
              const mouse = event as MouseEvent;
              if (mouse.detail !== 0) return;
              const ref = chip.getAttribute('data-ref') ?? chip.getAttribute('data-note-id');
              if (ref !== null) openRef(ref, openMode(mouse));
            };
            view.dom.addEventListener('click', onClick);
            return {
              destroy() {
                view.dom.removeEventListener('click', onClick);
              },
            };
          },
        }),
      ];
    },
  });
}

function EntityRefView(props: NodeViewProps) {
  const services = useServices();
  const ref = String(attr(props, 'ref'));
  return (
    <NodeViewWrapper as="span" className="wrapt-ref" data-type="entity-ref" data-ref={ref}>
      <span className="wrapt-ref__chip" contentEditable={false}>
        {services.renderChip(ref)}
      </span>
    </NodeViewWrapper>
  );
}

function EntityCardView(props: NodeViewProps) {
  const services = useServices();
  const ref = String(attr(props, 'ref'));
  return (
    <NodeViewWrapper className="wrapt-card" data-type="entity-card" data-ref={ref}>
      <div className="wrapt-card__body" contentEditable={false}>
        {services.renderEmbed?.(ref) ?? services.renderChip(ref)}
      </div>
    </NodeViewWrapper>
  );
}

function ChildPageView(props: NodeViewProps) {
  const services = useServices();
  const key = String(attr(props, 'note_id'));
  return (
    <NodeViewWrapper className="wrapt-child-page" data-type="child-page" data-note-id={key}>
      <div className="wrapt-child-page__body" contentEditable={false}>
        {services.renderChildPage?.(key) ?? (
          <>
            <Icon icon={FileText} />
            {services.renderChip(key)}
          </>
        )}
      </div>
    </NodeViewWrapper>
  );
}

const CALLOUT_ICONS = {
  info: { icon: Info, label: 'Info' },
  success: { icon: CircleCheck, label: 'Success' },
  warning: { icon: TriangleAlert, label: 'Warning' },
  danger: { icon: OctagonAlert, label: 'Danger' },
} as const;

function CalloutView(props: NodeViewProps) {
  const raw = String(attr(props, 'variant'));
  const variant = (Object.hasOwn(CALLOUT_ICONS, raw) ? raw : 'info') as keyof typeof CALLOUT_ICONS;
  const { icon, label } = CALLOUT_ICONS[variant];
  return (
    <NodeViewWrapper
      className="wrapt-callout"
      data-type="callout"
      data-variant={variant}
      role="note"
    >
      <span className="wrapt-callout__icon" contentEditable={false}>
        <Icon icon={icon} />
        <span className="wrapt-sr-only">{label}</span>
      </span>
      <NodeViewContent className="wrapt-callout__content" />
    </NodeViewWrapper>
  );
}

function ImageView(props: NodeViewProps) {
  const services = useServices();
  const fileId = String(attr(props, 'file_id'));
  const alt = attr(props, 'alt') as string | null;
  const caption = attr(props, 'caption') as string | null;
  const url = services.fileUrl?.(fileId);
  return (
    <NodeViewWrapper className="harness-image" data-type="harness-image" data-file-id={fileId}>
      <figure className="harness-image__figure" contentEditable={false}>
        {url === undefined ? (
          <div className="harness-image__placeholder">
            <Icon icon={ImageIcon} />
            <span>{alt !== null && alt !== '' ? alt : 'Image'}</span>
          </div>
        ) : (
          <img
            className="harness-image__img"
            src={url}
            alt={alt ?? ''}
            loading="lazy"
            decoding="async"
          />
        )}
        {caption !== null && caption !== '' && <figcaption>{caption}</figcaption>}
      </figure>
    </NodeViewWrapper>
  );
}

/** `1536` becomes `1.5 KB`. */
export function formatBytes(bytes: number): string {
  const units = ['B', 'KB', 'MB', 'GB'];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const text = unit === 0 ? String(value) : value.toFixed(1).replace(/\.0$/, '');
  return `${text} ${units[unit] ?? 'B'}`;
}

function FileView(props: NodeViewProps) {
  const name = String(attr(props, 'name'));
  const size = attr(props, 'size') as number | null;
  return (
    <NodeViewWrapper
      className="harness-file"
      data-type="harness-file"
      data-file-id={String(attr(props, 'file_id'))}
    >
      <div className="harness-file__row" contentEditable={false}>
        <Icon icon={Paperclip} />
        <span className="harness-file__name">{name}</span>
        {typeof size === 'number' && (
          <span className="harness-file__size">{formatBytes(size)}</span>
        )}
      </div>
    </NodeViewWrapper>
  );
}

const VIEWS = {
  entityRef: EntityRefView,
  entityCard: EntityCardView,
  childPage: ChildPageView,
  callout: CalloutView,
  harnessImage: ImageView,
  harnessFile: FileView,
} as const;

/** Adds the React node views on top of the schema extensions with the same names. */
export function withNodeViews(extensions: Extensions): Extensions {
  return extensions.map((extension) => {
    const view = (VIEWS as Record<string, (props: NodeViewProps) => ReactElement>)[extension.name];
    if (view === undefined || extension.type !== 'node') return extension;
    return (extension as TipTapNode).extend({
      addNodeView() {
        return ReactNodeViewRenderer(view);
      },
    });
  });
}
