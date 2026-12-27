import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { Button } from './button';
import { Input } from './input';
import { Tabs, TabsList, TabsPanel, TabsTab } from './tabs';

// Base UI parts accept `className` as a string or a function of their state; the wrappers must
// apply a function's result, merged after their own classes.
describe('className callbacks', () => {
  it('Button applies the result and passes the state', () => {
    render(
      <Button disabled className={(state) => (state.disabled ? 'x-disabled' : 'x-enabled')}>
        Save
      </Button>,
    );
    const button = screen.getByRole('button', { name: 'Save' });
    expect(button).toHaveClass('x-disabled', 'inline-flex');
  });

  it('Button as a link resolves the callback too', () => {
    render(
      // The Button supplies the link's children.
      // eslint-disable-next-line jsx-a11y/anchor-has-content
      <Button nativeButton={false} render={<a href="#x" />} className={() => 'x-link'}>
        Go
      </Button>,
    );
    expect(screen.getByRole('link', { name: 'Go' })).toHaveClass('x-link', 'inline-flex');
  });

  it('Button resolves a style callback on the native path and on the link path', () => {
    render(
      <>
        <Button style={() => ({ opacity: 0.5 })}>Native</Button>
        {/* The Button supplies the link's children. */}
        {/* eslint-disable-next-line jsx-a11y/anchor-has-content */}
        <Button nativeButton={false} render={<a href="#x" />} style={() => ({ opacity: 0.5 })}>
          Link
        </Button>
      </>,
    );
    expect(screen.getByRole('button', { name: 'Native' })).toHaveStyle({ opacity: '0.5' });
    expect(screen.getByRole('link', { name: 'Link' })).toHaveStyle({ opacity: '0.5' });
  });

  it('Input applies the result and still lets it override a base class', () => {
    render(<Input aria-label="Name" className={() => 'x-input w-1/2'} />);
    const input = screen.getByRole('textbox', { name: 'Name' });
    expect(input).toHaveClass('x-input', 'w-1/2', 'h-control');
    expect(input).not.toHaveClass('w-full');
  });

  it('Tabs parts apply the result', () => {
    render(
      <Tabs defaultValue="a" className={() => 'x-root'}>
        <TabsList className={() => 'x-list'}>
          <TabsTab value="a" className={() => 'x-tab'}>
            A
          </TabsTab>
        </TabsList>
        <TabsPanel value="a" className={() => 'x-panel'}>
          Panel
        </TabsPanel>
      </Tabs>,
    );
    expect(screen.getByRole('tab', { name: 'A' })).toHaveClass('x-tab', 'inline-flex');
    expect(screen.getByRole('tablist')).toHaveClass('x-list');
    expect(screen.getByRole('tabpanel')).toHaveClass('x-panel');
    expect(document.querySelector('[data-slot="tabs"]')).toHaveClass('x-root', 'flex');
  });
});
