import { describe, expect, it } from 'vitest';
import type { components } from '../generated/schema';

type Schemas = components['schemas'];

// The connect and reconnect bodies carry provider settings. `tsc` compiles this file,
// so a `config` typed `Record<string, never>` fails the build here.
describe('integrations connection config', () => {
  it('accepts arbitrary non-secret properties', () => {
    const connect: Schemas['ConnectBody'] = {
      provider: 'github',
      scope_kind: 'org',
      config: { installation_id: '9001' },
    };
    const acme: Schemas['ConnectBody'] = {
      provider: 'acme',
      scope_kind: 'org',
      config: { base_url: 'https://acme.example', product_id: 'prod-example' },
    };
    const reconnect: Schemas['ReconnectBody'] = { config: { installation_id: '9002' } };
    expect([connect.config, acme.config, reconnect.config]).toHaveLength(3);
  });

  it('types the catalog config_schema as a JSON object', () => {
    const schema: Schemas['Descriptor']['config_schema'] = {
      type: 'object',
      properties: { installation_id: { type: 'string' } },
    };
    expect(Object.keys(schema)).toHaveLength(2);
  });

  it('types the connection config and the environment flag', () => {
    const config: Schemas['Connection']['config'] = { installation_id: '9001' };
    const flag: Schemas['Connection']['configured_by_environment'] = false;
    expect([Object.keys(config), flag]).toHaveLength(2);
  });
});
