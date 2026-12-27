import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { Button } from './button';

describe('Button as a disabled link-button: the link role', () => {
  it('a disabled <a href> keeps role link, loses its href and is inert', () => {
    render(
      // The Button supplies the link's children.
      // eslint-disable-next-line jsx-a11y/anchor-has-content
      <Button nativeButton={false} render={<a href="/target" />} disabled>
        Go
      </Button>,
    );
    const link = screen.getByRole('link', { name: 'Go' });
    expect(link.tagName).toBe('A');
    expect(link).not.toHaveAttribute('href');
    expect(link).toHaveAttribute('aria-disabled', 'true');
    expect(link).toHaveAttribute('tabindex', '-1');
  });

  it.each(['span', 'div'] as const)('a disabled <%s> does not get role link', (tag) => {
    const Tag = tag;
    render(
      <Button nativeButton={false} render={<Tag />} disabled>
        Go
      </Button>,
    );
    expect(screen.queryByRole('link')).toBeNull();
    const element = document.querySelector<HTMLElement>('[data-slot="button"]');
    expect(element?.tagName).toBe(tag.toUpperCase());
    expect(element).not.toHaveAttribute('role');
    expect(element).toHaveAttribute('aria-disabled', 'true');
  });

  it('a disabled component that renders an anchor keeps role link', () => {
    function Anchor(props: React.ComponentProps<'a'>) {
      // eslint-disable-next-line jsx-a11y/anchor-has-content
      return <a {...props} />;
    }
    render(
      <Button nativeButton={false} render={<Anchor href="/target" />} disabled>
        Go
      </Button>,
    );
    expect(screen.getByRole('link', { name: 'Go' })).not.toHaveAttribute('href');
  });

  it('a disabled function-form render of a plain anchor loses its href and stays inert', () => {
    render(
      <Button
        nativeButton={false}
        // eslint-disable-next-line jsx-a11y/anchor-has-content
        render={(props) => <a href="/target" {...props} />}
        disabled
      >
        Go
      </Button>,
    );
    const link = screen.getByRole('link', { name: 'Go' });
    expect(link).not.toHaveAttribute('href');
    expect(link).not.toHaveAttribute('disabled');
    expect(link).toHaveAttribute('aria-disabled', 'true');
    expect(link).toHaveAttribute('tabindex', '-1');
  });

  it('a disabled function-form render of a custom component passes it `disabled`', () => {
    function Custom({ disabled, ...props }: React.ComponentProps<'a'> & { disabled?: boolean }) {
      // A router Link-like component: it computes its own href unless disabled.
      // eslint-disable-next-line jsx-a11y/anchor-has-content
      return <a {...props} {...(disabled ? {} : { href: '/computed' })} />;
    }
    render(
      <Button nativeButton={false} render={(props) => <Custom {...props} />} disabled>
        Go
      </Button>,
    );
    expect(screen.getByRole('link', { name: 'Go' })).not.toHaveAttribute('href');
  });
});
