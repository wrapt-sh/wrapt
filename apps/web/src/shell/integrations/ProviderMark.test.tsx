import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ProviderMark } from './ProviderMark';

const tile = (container: HTMLElement) => {
  const el = container.firstElementChild;
  if (!el) throw new Error('no tile');
  return el;
};

describe('ProviderMark', () => {
  it('shows the entry mark on the provider tone', () => {
    const { container } = render(<ProviderMark id="github" name="GitHub" mark="GH" />);
    expect(tile(container).textContent).toBe('GH');
    expect(tile(container).className).toContain('bg-provider-github');
  });

  it('falls back to the first two letters of the name', () => {
    const { container } = render(<ProviderMark id="acme" name="Acme" />);
    expect(tile(container).textContent).toBe('Ac');
    expect(tile(container).className).toContain('bg-primary');
  });

  it('draws the product glyph for the logo `app`', () => {
    const { container } = render(<ProviderMark id="product" name="Product" logo="app" />);
    expect(tile(container).querySelector('svg')).not.toBeNull();
    expect(tile(container).textContent).toBe('');
  });

  it('draws an image for an https logo and ignores an unsafe one', () => {
    const shown = render(
      <ProviderMark id="acme" name="Acme" logo="https://acme.example/logo.png" />,
    );
    expect(tile(shown.container).querySelector('img')?.getAttribute('src')).toBe(
      'https://acme.example/logo.png',
    );
    const ignored = render(<ProviderMark id="acme" name="Acme" logo="javascript:alert(1)" />);
    expect(tile(ignored.container).querySelector('img')).toBeNull();
    expect(tile(ignored.container).textContent).toBe('Ac');
  });
});
