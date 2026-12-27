import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { Markdown } from './markdown';

// Copied from comments/mentions.rs #[cfg(test)]. Rendering keeps repeated mentions;
// link labels are deliberately excluded along with their destinations (plan D1).
const mentionVectors: [string, string[]][] = [
  ['hi @maya and @Jo.Lee, then @maya again', ['maya', 'Jo.Lee', 'maya']],
  ['@maya', ['maya']],
  ['(@a1) [@b2] "@c3"', ['a1', 'b2', 'c3']],
  ['@Maya @maya @MAYA', ['Maya', 'maya', 'MAYA']],
  ['thanks @maya.', ['maya']],
  ['thanks @maya-', ['maya']],
  ['@maya, @jo!', ['maya', 'jo']],
  ['@a.b_c-d', ['a.b_c-d']],
  ['write to maya@wrapt.example', []],
  ['a@b', []],
  ['@@maya', []],
  ['@', []],
  ['@-bad @.bad @_bad', []],
  ['@maya@wrapt.example', []],
  ['use `@maya` here', []],
  ['use ``@maya`` here', []],
  ['`x` @maya `y`', ['maya']],
  ['a ` @maya', ['maya']],
  ['``a ` @maya', ['maya']],
  ['```\n@maya\n```', []],
  ['```\n@maya\n```\n@jo', ['jo']],
  ['~~~rust\n@maya\n~~~', []],
  ['````\n```\n@maya\n```\n````', []],
  ['```\n@maya', []],
  ['```\n@maya\n~~~\n@jo\n```', []],
  ['    ```\n@maya', ['maya']],
  ['   ```\n@maya\n   ```\n@jo', ['jo']],
  ['see https://wrapt.example/@maya now', []],
  ['see http://wrapt.example/x?u=@maya', []],
  ['see www.wrapt.example/@maya', []],
  ['<https://wrapt.example/@maya>', []],
  ['[link](https://wrapt.example/@maya)', []],
  ['[link](/people/@maya)', []],
  ['<maya@wrapt.example>', []],
  ['see https://wrapt.example/a then @jo', ['jo']],
  ['[@maya](https://wrapt.example) @jo', ['jo']],
  ['[a](/x) @jo', ['jo']],
  ['\\@maya', []],
  ['\\@maya @jo', ['jo']],
  [`@${'a'.repeat(40)}`, []],
  [`@${'a'.repeat(39)}`, ['a'.repeat(39)]],
  ['héllo @maya wörld @jo', ['maya', 'jo']],
  ['é@maya', []],
  ['日本@maya', []],
  ['`', []],
  ['<', []],
  ['](', []],
  ['[x](', []],
  ['@maya_ @maya.-_ @mayaé @maya日本 +@jo /@jo %@jo .@jo -@jo _@jo', ['maya', 'maya']],
  [`@${'a'.repeat(39)}...`, ['a'.repeat(39)]],
  ['ftp://wrapt.example/?user=@maya mailto:maya@wrapt.example?cc=@jo', []],
  ['\u0345@maya @jo\u0345 @maya🙂 (\u0345) @tom', ['maya', 'tom']],
];

describe('Markdown @SHL-FR-26 @SHL-FR-32', () => {
  it('renders CommonMark and GFM with plain code and Copy', async () => {
    const user = userEvent.setup();
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    const { container } = render(
      <Markdown
        markdown={
          '## Update\n\nA **bold** and *emphasised* ~~old~~ `value`.\n\n- First\n- Second\n\n> Quoted\n\n```ts\nconst x = 1;\n```\n\nhttps://wrapt.example\n\n| Name | State |\n| --- | --- |\n| Task | Ready |\n\n- [x] Done\n- [ ] Open'
        }
      />,
    );
    expect(screen.getByRole('heading', { name: 'Update' })).toBeInTheDocument();
    expect(container.querySelector('strong')).toHaveTextContent('bold');
    expect(container.querySelector('em')).toHaveTextContent('emphasised');
    expect(container.querySelector('del')).toHaveTextContent('old');
    expect(container.querySelector('blockquote')).toHaveTextContent('Quoted');
    expect(container.querySelectorAll('li')).toHaveLength(4);
    expect(container.querySelector('pre > code')).toHaveTextContent('const x = 1;');
    expect(screen.getByRole('table').parentElement).toHaveClass('overflow-x-auto');
    expect(screen.getAllByRole('checkbox')).toHaveLength(2);
    await user.click(screen.getByRole('button', { name: 'Copy' }));
    expect(copy).toHaveBeenCalledWith('const x = 1;\n');
    copy.mockRestore();
  });

  it('handles clipboard rejection without an unhandled error', async () => {
    const user = userEvent.setup();
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockRejectedValue(new Error('Denied'));
    render(<Markdown markdown={'```\nhello\n```'} />);
    await user.click(screen.getByRole('button', { name: 'Copy' }));
    expect(copy).toHaveBeenCalledOnce();
    copy.mockRestore();
  });

  it('renders refs and mentions through callbacks, trimming only the ref', () => {
    const ref = vi.fn((value: string, label: string | undefined) => <b>{label ?? value}</b>);
    const mention = vi.fn((handle: string) => <mark>@{handle}</mark>);
    render(
      <Markdown
        markdown="[[T-205]] [[ T-205 |the task]] @maya"
        renderRef={ref}
        renderMention={mention}
      />,
    );
    expect(ref.mock.calls).toEqual([
      ['T-205', undefined],
      ['T-205', 'the task'],
    ]);
    expect(mention.mock.calls).toEqual([['maya']]);
    expect(screen.getByText('the task')).toBeInTheDocument();
  });

  it('keeps literal syntax without callbacks and leaves empty refs as text', () => {
    const { container } = render(
      <Markdown markdown="[[T-205|the task]] @maya [[]] [[  ]] [[ |empty]]" className="custom" />,
    );
    expect(container.firstChild).toHaveClass('custom');
    expect(container).toHaveTextContent('[[T-205|the task]] @maya [[]] [[ ]] [[ |empty]]');
  });

  it('skips refs in code, links, image alt text, definitions and HTML', () => {
    const ref = vi.fn();
    render(
      <Markdown
        markdown={
          '`[[T-1]]`\n\n```\n[[T-1]]\n```\n\n[[[T-1]]](https://wrapt.example/[[T-1]]) [linked][id]\n\n![alt [[T-1]]](https://wrapt.example/a.png)\n\n[id]: /[[T-1]]\n\n<!-- [[T-1]] -->'
        }
        renderRef={ref}
      />,
    );
    expect(ref).not.toHaveBeenCalled();
  });

  it.each(mentionVectors)('server mention vector: %j', (markdown, handles) => {
    const mention = vi.fn((handle: string) => <mark>{handle}</mark>);
    render(<Markdown markdown={markdown} renderMention={mention} />);
    expect(mention.mock.calls.map(([handle]) => handle)).toEqual(handles);
  });

  it.each([
    '<script>alert(1)</script>',
    '<img src=x onerror="alert(1)">',
    '<iframe src="https://wrapt.example"></iframe>',
    '[x](javascript:alert(1))',
    '[x](data:text/html,alert)',
    '[x](vbscript:alert)',
    '[x](JaVaScRiPt:alert)',
    '<!-- <img src=x onerror=alert(1)> -->',
  ])('keeps untrusted Markdown inert: %s', (markdown) => {
    const { container } = render(<Markdown markdown={markdown} />);
    expect(container.querySelector('script, iframe, img')).toBeNull();
    for (const element of container.querySelectorAll('*')) {
      expect(element.getAttributeNames().some((name) => /^on/i.test(name))).toBe(false);
      expect(element.getAttribute('href') ?? '').not.toMatch(/^(javascript|vbscript|data):/i);
    }
  });

  it('secures external links and allows mailto, fragments and root-relative paths', () => {
    render(
      <Markdown
        markdown={
          '[External](https://wrapt.example/a?q=1) [Mail](mailto:maya@wrapt.example) [Section](#section) [Task](/r/T-1) [Blocked](ftp://wrapt.example) [Network](//wrapt.example/a)'
        }
      />,
    );
    const external = screen.getByRole('link', { name: 'External' });
    expect(external).toHaveAttribute('rel', 'noopener noreferrer nofollow');
    expect(external).toHaveAttribute('target', '_blank');
    expect(external).toHaveAttribute('title', 'https://wrapt.example/a?q=1');
    expect(screen.getByRole('link', { name: 'Mail' })).toHaveAttribute(
      'href',
      'mailto:maya@wrapt.example',
    );
    expect(screen.getByRole('link', { name: 'Section' })).toHaveAttribute('href', '#section');
    expect(screen.getByRole('link', { name: 'Task' })).toHaveAttribute('href', '/r/T-1');
    expect(screen.getByText('Blocked')).not.toHaveAttribute('href');
    expect(screen.getByText('Network')).not.toHaveAttribute('href');
  });

  it('loads an http image only after consent and shows its alt text', async () => {
    const user = userEvent.setup();
    render(<Markdown markdown="![A project sketch](https://images.wrapt.example/sketch.png)" />);
    expect(screen.queryByRole('img')).not.toBeInTheDocument();
    expect(screen.getByText('A project sketch')).toBeInTheDocument();
    await user.click(
      screen.getByRole('button', { name: 'Image from images.wrapt.example · Load' }),
    );
    expect(screen.getByRole('img', { name: 'A project sketch' })).toHaveAttribute(
      'src',
      'https://images.wrapt.example/sketch.png',
    );
  });

  it.each(['data:image/png;base64,AA', 'javascript:alert', '/private.png'])(
    'never loads an unsupported image source: %s',
    (src) => {
      render(<Markdown markdown={`![Sketch](${src})`} />);
      expect(screen.queryByRole('img')).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: /Load/ })).not.toBeInTheDocument();
      expect(screen.getByText('Sketch')).toBeInTheDocument();
    },
  );

  it('requires new consent when an image URL changes', async () => {
    const user = userEvent.setup();
    const view = render(<Markdown markdown="![Sketch](https://wrapt.example/one.png)" />);
    await user.click(screen.getByRole('button', { name: /Load/ }));
    view.rerender(<Markdown markdown="![Sketch](https://wrapt.example/two.png)" />);
    expect(screen.queryByRole('img')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Load/ })).toBeInTheDocument();
  });

  it.each([
    '![Sketch](https://wrapt.example/one.png)',
    '- ![Sketch](https://wrapt.example/one.png)',
  ])('retains image consent when its parent rerenders the same URL: %s', async (markdown) => {
    const user = userEvent.setup();
    const view = render(<Markdown markdown={markdown} />);
    await user.click(screen.getByRole('button', { name: /Load/ }));
    view.rerender(<Markdown markdown={markdown} />);
    expect(screen.getByRole('img', { name: 'Sketch' })).toBeInTheDocument();
  });
});
