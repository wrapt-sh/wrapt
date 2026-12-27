import { MarkdownText } from '@/shell/comments/MarkdownText';

/** Keep agent-authored HTML visible as text; MarkdownText otherwise drops HTML tokens.
 * Code spans/fences and Markdown autolinks retain their source, and images still require consent.
 */
export function ProposalMarkdown({ markdown }: { markdown: string }) {
  const visible = markdown.replace(
    /(`+)[\s\S]*?\1|<(?=\/?[A-Za-z][A-Za-z0-9-]*(?:\s|>|\/)|[!?])/g,
    (token: string, code: string | undefined) => (code ? token : '&lt;'),
  );
  return <MarkdownText markdown={visible} />;
}
