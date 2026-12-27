import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { CompanyTitle } from './CompanyTitle';

const setup = (props: Partial<Parameters<typeof CompanyTitle>[0]> = {}) => {
  const onSave = vi.fn();
  render(<CompanyTitle name="Kestrel Robotics" disabled={false} onSave={onSave} {...props} />);
  return { onSave, user: userEvent.setup() };
};

describe('CompanyTitle', () => {
  it('shows the name as a heading and uses the large size on the page', () => {
    setup({ large: true });
    const heading = screen.getByRole('heading', { name: 'Kestrel Robotics' });
    expect(heading).toHaveClass('text-[26px]');
  });

  it('keeps the compact size in the peek', () => {
    setup();
    expect(screen.getByRole('heading', { name: 'Kestrel Robotics' })).toHaveClass('text-[19px]');
  });

  it('opens a field on click, saves the trimmed name on Enter', async () => {
    const { onSave, user } = setup();
    await user.click(screen.getByRole('button', { name: 'Kestrel Robotics' }));
    const field = screen.getByRole('textbox', { name: 'Company name' });
    expect(field).toHaveValue('Kestrel Robotics');
    await user.clear(field);
    await user.type(field, '  Kestrel Aerospace {Enter}');
    expect(onSave).toHaveBeenCalledOnce();
    expect(onSave).toHaveBeenCalledWith('Kestrel Aerospace');
    expect(screen.queryByRole('textbox', { name: 'Company name' })).toBeNull();
  });

  it('saves when the field loses the focus', async () => {
    const { onSave, user } = setup();
    await user.click(screen.getByRole('button', { name: 'Kestrel Robotics' }));
    await user.type(screen.getByRole('textbox', { name: 'Company name' }), ' Group');
    await user.tab();
    expect(onSave).toHaveBeenCalledOnce();
    expect(onSave).toHaveBeenCalledWith('Kestrel Robotics Group');
  });

  it('drops the edit on Escape, and does not save an unchanged or empty name', async () => {
    const { onSave, user } = setup();
    await user.click(screen.getByRole('button', { name: 'Kestrel Robotics' }));
    await user.type(screen.getByRole('textbox', { name: 'Company name' }), ' X{Escape}');
    expect(screen.queryByRole('textbox', { name: 'Company name' })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Kestrel Robotics' }));
    await user.type(screen.getByRole('textbox', { name: 'Company name' }), '{Enter}');
    await user.click(screen.getByRole('button', { name: 'Kestrel Robotics' }));
    await user.clear(screen.getByRole('textbox', { name: 'Company name' }));
    await user.type(screen.getByRole('textbox', { name: 'Company name' }), '   {Enter}');
    expect(onSave).not.toHaveBeenCalled();
  });

  it('does not overwrite a remote rename when the field is left unchanged', async () => {
    const onSave = vi.fn();
    const user = userEvent.setup();
    const { rerender } = render(
      <CompanyTitle name="Kestrel Robotics" disabled={false} onSave={onSave} />,
    );
    await user.click(screen.getByRole('button', { name: 'Kestrel Robotics' }));
    rerender(<CompanyTitle name="Kestrel Aerospace" disabled={false} onSave={onSave} />);
    await user.tab();
    expect(onSave).not.toHaveBeenCalled();
    expect(screen.queryByRole('textbox', { name: 'Company name' })).toBeNull();
  });

  it('keeps the focus where the user moved it on blur, and returns it to the heading on Enter', async () => {
    const { user } = setup();
    await user.click(screen.getByRole('button', { name: 'Kestrel Robotics' }));
    await user.type(screen.getByRole('textbox', { name: 'Company name' }), ' X');
    await user.click(document.body);
    await new Promise((resolve) => requestAnimationFrame(resolve));
    expect(screen.getByRole('heading', { name: /Kestrel Robotics/ })).not.toHaveFocus();
    await user.click(screen.getByRole('button', { name: /Kestrel Robotics/ }));
    await user.type(screen.getByRole('textbox', { name: 'Company name' }), '{Enter}');
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /Kestrel Robotics/ })).toHaveFocus();
    });
  });

  it('cannot be edited while writes are disabled', async () => {
    const { onSave, user } = setup({ disabled: true });
    const button = screen.getByRole('button', { name: 'Kestrel Robotics' });
    expect(button).toBeDisabled();
    await user.click(button);
    expect(screen.queryByRole('textbox', { name: 'Company name' })).toBeNull();
    expect(onSave).not.toHaveBeenCalled();
  });
});
