import { describe, expect, it } from 'vitest';
import { oauthReturnSearch } from '@/shell/routes/search-params';
import { z } from 'zod';
import { connectedToast } from './oauth-return';

describe('connectedToast', () => {
  it('says the connection was made when email is not mentioned', () => {
    expect(connectedToast('Google', undefined)).toEqual({ title: 'Google connected' });
  });

  it('says email is enabled, and what that lets Wrapt do', () => {
    const toast = connectedToast('Google', 'enabled');
    expect(toast.title).toBe('Email enabled');
    expect(toast.description).toMatch(/cannot read your mail/);
  });

  it('says email was declined while the connection stands', () => {
    const toast = connectedToast('Google', 'declined');
    expect(toast.title).toBe('Google connected');
    expect(toast.description).toMatch(/Email was not enabled/);
  });
});

describe('the OAuth return search schema', () => {
  const schema = z.object(oauthReturnSearch);

  it('accepts email=enabled and email=declined', () => {
    expect(schema.parse({ oauth: 'connected', email: 'enabled' }).email).toBe('enabled');
    expect(schema.parse({ oauth: 'connected', email: 'declined' }).email).toBe('declined');
  });

  it('drops any other email value instead of failing the route', () => {
    expect(schema.parse({ oauth: 'connected', email: 'maybe' }).email).toBeUndefined();
  });
});
