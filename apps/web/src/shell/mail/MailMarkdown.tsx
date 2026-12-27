import { ProposalMarkdown } from '../review/ProposalMarkdown';

/**
 * The Preview of the compose dialog: the message as Markdown. Raw HTML in the text is shown as
 * text (the shared `Markdown` does not render it), and the empty message says so. Mockup `.ml-prev`.
 */
export function MailMarkdown({ text }: { text: string }) {
  return (
    <div
      data-slot="mail-preview"
      className="min-h-47.5 rounded-sm border border-line bg-surface px-3 py-2.5 text-md"
    >
      {text.trim() === '' ? (
        <p className="text-fg-3">Nothing to preview yet.</p>
      ) : (
        <ProposalMarkdown markdown={text} />
      )}
    </div>
  );
}
