import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import {
  addressRefusal,
  joinLine,
  pairingRefusal,
  runnerRefusal,
  serverRefusal,
  serverStateLabel,
} from './runner-copy';

const refusal = (status: number, code: string, extra: Record<string, unknown> = {}) =>
  new ApiError({
    kind: status === 412 ? 'version_conflict' : status === 403 ? 'forbidden' : 'conflict',
    status,
    problem: { type: 'about:blank', title: 'Refused', status, code, ...extra },
  });

describe('runnerRefusal', () => {
  it('says what to do for a runner nobody configured', () => {
    expect(runnerRefusal(refusal(409, 'conflict', { reason: 'runner_unconfigured' }), 'x')).toMatch(
      /No runner is ready.*Enable a runner and make it the default/,
    );
  });

  it('explains a changed identity', () => {
    expect(
      runnerRefusal(refusal(409, 'conflict', { reason: 'runner_identity_changed' }), 'x'),
    ).toMatch(/another backend while a sandbox still runs on it/);
  });

  it('asks for the acknowledgement', () => {
    expect(
      runnerRefusal(refusal(409, 'conflict', { reason: 'acknowledgement_required' }), 'x'),
    ).toMatch(/Acknowledge that threads of different people share this backend/);
  });

  it('names a runner a person may not use', () => {
    expect(runnerRefusal(refusal(403, 'forbidden', { reason: 'runner_not_allowed' }), 'x')).toBe(
      'This person may not start threads on that runner.',
    );
  });

  it('reads the code when there is no reason', () => {
    expect(runnerRefusal(refusal(409, 'acknowledgement_required'), 'x')).toMatch(/Acknowledge/);
  });

  it('asks to try again after a version conflict, 412 or 409', () => {
    expect(runnerRefusal(refusal(412, 'version_conflict'), 'x')).toBe(
      'This runner changed; try again',
    );
    expect(
      runnerRefusal(
        new ApiError({
          kind: 'version_conflict',
          status: 409,
          problem: { type: 'about:blank', title: 'Changed', status: 409, code: 'version_conflict' },
        }),
        'x',
      ),
    ).toBe('This runner changed; try again');
  });

  it('uses the server detail, then the error message', () => {
    expect(
      runnerRefusal(refusal(409, 'conflict', { detail: 'A runner with that name exists.' }), 'x'),
    ).toBe('A runner with that name exists.');
    expect(runnerRefusal(new Error('boom'), 'Could not change the runner.')).toBe('boom');
    expect(
      runnerRefusal(
        new ApiError({ kind: 'network', status: 0, message: 'network' }),
        'Could not change the runner.',
      ),
    ).toBe('Could not change the runner.');
  });

  it('says to drain first, in the words of the server when it counts the threads', () => {
    expect(
      runnerRefusal(
        refusal(409, 'conflict', {
          reason: 'runner_in_use',
          detail: 'Drain it first: 2 threads are running',
        }),
        'x',
      ),
    ).toBe('Drain it first: 2 threads are running');
    expect(runnerRefusal(refusal(409, 'conflict', { reason: 'runner_in_use' }), 'x')).toBe(
      'Drain it first: threads are running on it.',
    );
  });

  it('explains the managed runner, an unpaired runner and a runner that is not enabled', () => {
    expect(runnerRefusal(refusal(409, 'conflict', { reason: 'runner_managed' }), 'x')).toMatch(
      /managed local runner.*has its own switch/,
    );
    expect(runnerRefusal(refusal(409, 'conflict', { reason: 'runner_retired' }), 'x')).toMatch(
      /was unpaired.*cannot be changed/,
    );
    expect(runnerRefusal(refusal(409, 'conflict', { reason: 'runner_not_enabled' }), 'x')).toMatch(
      /Only an enabled runner can drain/,
    );
  });
});

describe('pairing refusals (OV4b)', () => {
  const words = (status: number, reason: string, code = 'conflict') =>
    runnerRefusal(refusal(status, code, { reason }), 'x');

  it('says the code is wrong or expired, without saying which', () => {
    expect(words(422, 'pairing_code_invalid', 'validation_failed')).toBe(
      'That code is wrong or has expired. Check the code the machine shows now.',
    );
  });

  it('asks to wait after too many tries, from the code alone', () => {
    expect(runnerRefusal(refusal(429, 'rate_limited'), 'x')).toBe(
      'Too many tries. Wait a minute and try again.',
    );
  });

  it('words an unreachable machine and a server without an address', () => {
    expect(words(502, 'machine_unreachable', 'bad_gateway')).toMatch(
      /could not reach that machine/,
    );
    expect(words(503, 'pairing_unavailable', 'unavailable')).toMatch(
      /\[threads\.pairing\] core_url/,
    );
  });

  it('words the confirmation refusals', () => {
    expect(words(409, 'fingerprint_mismatch')).toMatch(/fingerprint changed/);
    expect(words(409, 'pairing_not_pending')).toMatch(/already confirmed or ended/);
    expect(words(409, 'runner_unconfirmed')).toMatch(/Confirm the machine’s fingerprint first/);
  });

  it('words the kinds a paired machine cannot serve', () => {
    expect(words(422, 'paired_host_refused', 'validation_failed')).toMatch(/own host/);
    expect(words(422, 'paired_kind_refused', 'validation_failed')).toMatch(/only Docker or Lima/);
  });

  it('reads a changed backend as another Docker daemon when pairing', () => {
    const error = refusal(409, 'conflict', { reason: 'runner_identity_changed' });
    expect(pairingRefusal(error, 'x')).toMatch(/another Docker daemon/);
    expect(runnerRefusal(error, 'x')).toMatch(/another backend/);
    expect(
      pairingRefusal(refusal(422, 'conflict', { reason: 'pairing_code_invalid' }), 'x'),
    ).toMatch(/wrong or has expired/);
  });
});

describe('server refusals (cloud runners)', () => {
  const words = (status: number, reason: string, extra: Record<string, unknown> = {}) =>
    serverRefusal(
      refusal(status, status === 409 ? 'conflict' : 'validation_failed', { reason, ...extra }),
      'x',
    );

  it('says a cloud that is not set up cannot create servers, in the words of the server when it has them', () => {
    expect(words(503, 'cloud_unavailable')).toMatch(/not set up/);
    expect(
      words(503, 'cloud_unavailable', {
        detail: 'Not set up on this server: the server’s operator adds a DigitalOcean app.',
      }),
    ).toBe('Not set up on this server: the server’s operator adds a DigitalOcean app.');
  });

  it('says Wrapt needs an address of its own, with no promise of more', () => {
    expect(words(409, 'stable_address_needed')).toBe(
      'Needs Wrapt on a server with its own address.',
    );
  });

  it('asks for an account when there is none, and refuses another person’s account', () => {
    expect(words(409, 'cloud_connection_missing')).toMatch(/Choose a DigitalOcean account/);
    expect(words(403, 'cloud_connection_not_yours')).toMatch(/belongs to someone else/);
  });

  it('asks to connect the account again, as the mockup does', () => {
    expect(words(409, 'cloud_reauth_needed')).toBe(
      'DigitalOcean no longer accepts this account. It needs to be connected again. Nothing was created.',
    );
  });

  it('shows the provider’s own message when it refuses, and says nothing was created without one', () => {
    expect(
      words(422, 'cloud_refused', {
        detail: 'DigitalOcean does not offer this size in this region.',
      }),
    ).toBe('DigitalOcean does not offer this size in this region.');
    expect(words(422, 'cloud_refused')).toMatch(/Nothing was created/);
  });

  it('asks to try again after too many requests and after an unreachable provider', () => {
    expect(words(429, 'cloud_rate_limited')).toBe(
      'DigitalOcean says there were too many requests. Try again in a minute. Nothing was created.',
    );
    expect(words(502, 'cloud_unreachable')).toMatch(
      /could not reach DigitalOcean.*Nothing was created/,
    );
  });

  it('says what blocks a server that still holds work, and a wrong state', () => {
    expect(words(409, 'server_in_use')).toMatch(/still held on this server/);
    expect(words(409, 'server_in_use', { detail: '2 threads still hold work here' })).toBe(
      '2 threads still hold work here',
    );
    expect(words(409, 'server_state')).toMatch(/Reload and try again/);
  });

  it('words a name in use and an invalid name as the mockup does', () => {
    expect(serverRefusal(refusal(409, 'conflict'), 'x')).toBe(
      'A runner with that name exists. Choose another name.',
    );
    expect(
      serverRefusal(
        refusal(422, 'validation_failed', {
          errors: [{ pointer: '/name', code: 'invalid_value', message: 'Use lowercase' }],
        }),
        'x',
      ),
    ).toBe('Use lowercase letters, digits and dashes, starting with a letter (up to 40).');
  });

  it('falls back to the runner words and then to the fallback', () => {
    expect(words(429, 'rate_limited')).toBe('Too many tries. Wait a minute and try again.');
    expect(serverRefusal(new Error('boom'), 'Could not create the server.')).toBe('boom');
  });
});

describe('server state labels (cloud runners)', () => {
  const pair = (state: 'pending' | 'confirmed') => ({ fingerprint: 'SHA256:x', state });

  it('labels the life of a server as the mockup does', () => {
    expect(serverStateLabel('requested')).toBe('Creating');
    expect(serverStateLabel('creating')).toBe('Creating');
    expect(serverStateLabel('running', pair('confirmed'))).toBe('Running');
    expect(serverStateLabel('running', pair('pending'))).toBe('Running');
    expect(serverStateLabel('running')).toBe('Not paired');
    expect(serverStateLabel('running', null)).toBe('Not paired');
    expect(serverStateLabel('gone')).toBe('Deleted outside Wrapt');
    expect(serverStateLabel('failed')).toBe('Not created');
    expect(serverStateLabel('destroying')).toBe('Destroying');
    expect(serverStateLabel('destroyed')).toBe('Destroyed');
  });

  it('tells a person to delete a released server at its provider', () => {
    expect(serverStateLabel('released', null, 'aws')).toBe('Delete the stack in AWS');
    expect(serverStateLabel('released', null, 'digitalocean')).toBe(
      'Delete the droplet in DigitalOcean',
    );
  });
});

describe('joinLine', () => {
  it('says what Wrapt is doing for each state, with the address it dials', () => {
    const at = '198.51.100.20:8097';
    expect(joinLine('waiting', at)).toBe('Connecting to 198.51.100.20:8097…');
    expect(joinLine('unreachable', at)).toBe(
      'Wrapt cannot reach 198.51.100.20:8097 yet. The server may still be installing the runner; Wrapt keeps trying until the link expires.',
    );
    expect(joinLine('refused', at)).toBe(
      'Something else answered at 198.51.100.20:8097. Check the address.',
    );
    expect(joinLine('expired', at)).toBe(
      'The link expired before the server paired. Destroy it and create a new one.',
    );
  });

  it('says the connection is made once the server has joined', () => {
    expect(joinLine('joined', '198.51.100.20:8097')).toMatch(/Connected/);
  });
});

describe('addressRefusal', () => {
  const fallback = 'Could not use that address.';

  it('shows the server’s sentence for a used or expired token', () => {
    const detail = 'This server’s one-time token was used or has expired. Create the server again.';
    expect(addressRefusal(refusal(409, 'conflict', { detail }), fallback)).toBe(detail);
  });

  it('shows the server’s sentence for a server whose address Wrapt reads itself', () => {
    const detail = 'Wrapt reads this server’s address itself.';
    expect(addressRefusal(refusal(409, 'conflict', { detail }), fallback)).toBe(detail);
  });

  it('shows the message of the address field for a refused address', () => {
    const message = 'Use the server’s host name or IP address, with a port when it is not 8097.';
    expect(
      addressRefusal(
        refusal(422, 'validation_failed', {
          detail: 'Invalid request',
          errors: [{ pointer: '/address', code: 'invalid_value', message }],
        }),
        fallback,
      ),
    ).toBe(message);
  });

  it('says the server is gone for a 404, and uses the fallback when nothing is said', () => {
    const missing = new ApiError({
      kind: 'not_found',
      status: 404,
      problem: { type: 'about:blank', title: 'Not found', status: 404, code: 'not_found' },
    });
    expect(addressRefusal(missing, fallback)).toMatch(/Create the server again/);
    // No problem document: the fallback. A problem with a title and no detail shows its title,
    // as every refusal of this module does (`errorDetail`).
    expect(addressRefusal(new ApiError({ kind: 'conflict', status: 409 }), fallback)).toBe(
      fallback,
    );
    expect(addressRefusal(refusal(409, 'conflict'), fallback)).toBe('Refused');
  });
});
