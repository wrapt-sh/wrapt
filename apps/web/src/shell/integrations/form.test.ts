import { describe, expect, it } from 'vitest';
import {
  connectBody,
  fieldsFor,
  initialValues,
  isOAuth,
  reconnectBody,
  validate,
  type FormEntry,
} from './form';

const github: FormEntry = {
  id: 'github',
  auth_mode: 'app_installation',
  config_schema: {
    type: 'object',
    properties: {
      installation_id: {
        anyOf: [
          { type: 'string', minLength: 1 },
          { type: 'integer', minimum: 1 },
        ],
      },
    },
    required: ['installation_id'],
    additionalProperties: false,
  },
  secret_names: ['webhook_secret'],
  required_secrets: [],
};

const granola: FormEntry = {
  id: 'granola',
  auth_mode: 'api_key',
  config_schema: {
    type: 'object',
    properties: {
      folder_id: { type: 'string', pattern: '^[Ff][Oo][Ll]_[A-Za-z0-9]{14}$' },
      backfill_days: { type: 'integer', minimum: 1, maximum: 3650, default: 90 },
      reconcile_lookback_days: { type: 'integer', minimum: 1, maximum: 90, default: 30 },
    },
    required: ['folder_id'],
    additionalProperties: false,
  },
  secret_names: ['api_key'],
  required_secrets: ['api_key'],
};

const acme: FormEntry = {
  id: 'acme',
  auth_mode: 'service_token',
  config_schema: {
    type: 'object',
    properties: {
      base_url: { type: 'string', minLength: 1, maxLength: 300 },
      product_id: { type: 'string', minLength: 1, maxLength: 100 },
      environment_id: { type: 'string', maxLength: 100 },
    },
    required: ['base_url'],
    'x-required-for': { product_id: ['org'] },
    additionalProperties: false,
  },
  secret_names: ['token'],
  required_secrets: ['token'],
};

const google: FormEntry = {
  id: 'google',
  auth_mode: 'oauth2',
  config_schema: { type: 'object', properties: {} },
  secret_names: [],
  required_secrets: [],
};

const FOLDER = 'fol_abcdefghij1234';

describe('fieldsFor', () => {
  it('builds GitHub fields: a numeric installation id and an optional secret', () => {
    const fields = fieldsFor(github);
    expect(
      fields.map((f) => [f.key, f.kind, f.label, f.required, f.numeric, f.integerOnly]),
    ).toEqual([
      ['installation_id', 'config', 'Installation id', true, true, false],
      ['webhook_secret', 'secret', 'Webhook secret', false, false, false],
    ]);
  });

  it('builds Granola fields in schema order with defaults as placeholders', () => {
    const fields = fieldsFor(granola);
    expect(fields.map((f) => f.key)).toEqual([
      'folder_id',
      'backfill_days',
      'reconcile_lookback_days',
      'api_key',
    ]);
    expect(fields.map((f) => f.label)).toEqual([
      'Folder id',
      'Backfill days',
      'Reconcile lookback days',
      'API key',
    ]);
    expect(fields.map((f) => f.required)).toEqual([true, false, false, true]);
    expect(fields.map((f) => f.placeholder)).toEqual(['', '90', '30', '']);
    expect(fields[1]).toMatchObject({
      numeric: true,
      integerOnly: true,
      minimum: 1,
      maximum: 3650,
    });
    expect(fields[0]?.pattern).toBe('^[Ff][Oo][Ll]_[A-Za-z0-9]{14}$');
  });

  it('builds Acme fields', () => {
    const fields = fieldsFor(acme);
    expect(fields.map((f) => [f.key, f.label, f.required])).toEqual([
      ['base_url', 'Base URL', true],
      ['product_id', 'Product id', false],
      ['environment_id', 'Environment id', false],
      ['token', 'Token', true],
    ]);
    expect(fields[0]).toMatchObject({ minLength: 1, maxLength: 300 });
  });

  it('marks Acme product_id required for the org scope only', () => {
    const required = (scope?: 'org' | 'user') =>
      fieldsFor(acme, scope).find((f) => f.key === 'product_id')?.required;
    expect(required('org')).toBe(true);
    expect(required('user')).toBe(false);
    expect(required()).toBe(false);
    const values = {
      base_url: 'https://acme.example',
      product_id: '',
      environment_id: '',
      token: 't',
    };
    expect(validate(fieldsFor(acme, 'org'), values, 'connect')).toEqual({
      key: 'product_id',
      message: 'Product id is required.',
    });
    expect(validate(fieldsFor(acme, 'user'), values, 'connect')).toBeNull();
  });

  it('builds no fields for an OAuth descriptor', () => {
    expect(fieldsFor(google)).toEqual([]);
    expect(isOAuth(google)).toBe(true);
    expect(isOAuth(granola)).toBe(false);
  });
});

describe('initialValues', () => {
  it('uses the current config as strings and never prefills secrets', () => {
    const fields = fieldsFor(granola);
    expect(initialValues(fields)).toEqual({
      folder_id: '',
      backfill_days: '',
      reconcile_lookback_days: '',
      api_key: '',
    });
    expect(initialValues(fields, { config: { folder_id: FOLDER, backfill_days: 120 } })).toEqual({
      folder_id: FOLDER,
      backfill_days: '120',
      reconcile_lookback_days: '',
      api_key: '',
    });
  });
});

describe('validate', () => {
  const fields = fieldsFor(granola);
  const ok = { folder_id: FOLDER, backfill_days: '', reconcile_lookback_days: '', api_key: 'k' };

  it('accepts a complete connect', () => {
    expect(validate(fields, ok, 'connect')).toBeNull();
  });

  it('reports missing required config and secrets, config first', () => {
    expect(validate(fields, { ...ok, folder_id: ' ', api_key: '' }, 'connect')).toEqual({
      key: 'folder_id',
      message: 'Folder id is required.',
    });
    expect(validate(fields, { ...ok, api_key: '' }, 'connect')).toEqual({
      key: 'api_key',
      message: 'API key is required.',
    });
  });

  it('checks integer bounds and whole numbers', () => {
    const message = 'Backfill days must be a whole number between 1 and 3650.';
    for (const bad of ['0', '3651', '1.5', 'abc']) {
      expect(validate(fields, { ...ok, backfill_days: bad }, 'connect')).toEqual({
        key: 'backfill_days',
        message,
      });
    }
    expect(validate(fields, { ...ok, backfill_days: '3650' }, 'connect')).toBeNull();
  });

  it('checks the pattern', () => {
    expect(validate(fields, { ...ok, folder_id: 'nope' }, 'connect')).toEqual({
      key: 'folder_id',
      message: 'Folder id is not valid.',
    });
  });

  it('checks string lengths', () => {
    const t = fieldsFor(acme);
    const v = { base_url: 'x'.repeat(301), product_id: 'p', environment_id: '', token: 't' };
    expect(validate(t, v, 'connect')?.key).toBe('base_url');
  });

  it('accepts GitHub installation ids as digits or text', () => {
    const f = fieldsFor(github);
    expect(validate(f, { installation_id: '123', webhook_secret: '' }, 'connect')).toBeNull();
    expect(validate(f, { installation_id: '', webhook_secret: '' }, 'connect')).toEqual({
      key: 'installation_id',
      message: 'Installation id is required.',
    });
  });

  it('on reconnect never requires secrets and skips config that is not sent', () => {
    const current = { config: { folder_id: FOLDER } };
    const untouched = {
      folder_id: FOLDER,
      backfill_days: '',
      reconcile_lookback_days: '',
      api_key: '',
    };
    expect(validate(fields, untouched, 'reconnect', current)).toBeNull();
    // An invalid, unchanged value is not validated because it is not sent.
    const stale = { config: { folder_id: 'legacy' } };
    expect(validate(fields, { ...untouched, folder_id: 'legacy' }, 'reconnect', stale)).toBeNull();
  });

  it('on reconnect validates the whole config once a value changed', () => {
    const current = { config: { folder_id: FOLDER } };
    expect(
      validate(
        fields,
        { folder_id: '', backfill_days: '', reconcile_lookback_days: '', api_key: '' },
        'reconnect',
        current,
      ),
    ).toEqual({ key: 'folder_id', message: 'Folder id is required.' });
    expect(
      validate(
        fields,
        { folder_id: FOLDER, backfill_days: '0', reconcile_lookback_days: '', api_key: '' },
        'reconnect',
        current,
      ),
    ).toMatchObject({ key: 'backfill_days' });
  });
});

describe('connectBody', () => {
  it('sends integers as numbers, drops empty values and trims secrets', () => {
    const fields = fieldsFor(granola);
    expect(
      connectBody(granola, 'org', fields, {
        folder_id: ` ${FOLDER} `,
        backfill_days: '120',
        reconcile_lookback_days: '',
        api_key: '  secret  ',
      }),
    ).toEqual({
      provider: 'granola',
      scope_kind: 'org',
      config: { folder_id: FOLDER, backfill_days: 120 },
      secrets: { api_key: 'secret' },
    });
  });

  it('sends anyOf string/integer fields as strings and omits an empty optional secret', () => {
    expect(
      connectBody(github, 'org', fieldsFor(github), {
        installation_id: '4242',
        webhook_secret: '',
      }),
    ).toEqual({
      provider: 'github',
      scope_kind: 'org',
      config: { installation_id: '4242' },
      secrets: {},
    });
  });

  it('sends only provider and scope for OAuth', () => {
    expect(connectBody(google, 'user', [], {})).toEqual({ provider: 'google', scope_kind: 'user' });
  });
});

describe('reconnectBody', () => {
  const fields = fieldsFor(granola);
  const current = { config: { folder_id: FOLDER } };

  it('omits config when nothing changed and secrets when empty', () => {
    expect(
      reconnectBody(
        fields,
        { folder_id: FOLDER, backfill_days: '', reconcile_lookback_days: '', api_key: '' },
        current,
      ),
    ).toEqual({});
  });

  it('sends only the secrets when only a secret was typed', () => {
    expect(
      reconnectBody(
        fields,
        { folder_id: FOLDER, backfill_days: '', reconcile_lookback_days: '', api_key: ' new ' },
        current,
      ),
    ).toEqual({ secrets: { api_key: 'new' } });
  });

  it('sends the whole config, keeping prefilled optional values, when one value changed', () => {
    const now = { config: { folder_id: FOLDER, backfill_days: 120, reconcile_lookback_days: 45 } };
    const values = initialValues(fields, now);
    expect(reconnectBody(fields, values, now)).toEqual({});
    expect(reconnectBody(fields, { ...values, folder_id: 'fol_zyxwvutsrq9876' }, now)).toEqual({
      config: { folder_id: 'fol_zyxwvutsrq9876', backfill_days: 120, reconcile_lookback_days: 45 },
    });
  });

  it('returns an empty body for OAuth', () => {
    expect(reconnectBody([], {}, {})).toEqual({});
  });
});
