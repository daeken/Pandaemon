// No network, browser profile, or native dialogs: execute the shipped fetch wrapper
// with a fake transport and mocked IndexedDB lookup, using real WebCrypto proof.
import assert from 'node:assert/strict';
import { webcrypto } from 'node:crypto';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const source = readFileSync(new URL('../../web/app.js', import.meta.url), 'utf8');
const tokenKey = 'pandaemon.web.hosted.token';
const fresh = 'b'.repeat(64);
const challenge = 'c'.repeat(64);
const keys = await webcrypto.subtle.generateKey({name: 'ECDSA', namedCurve: 'P-256'}, false, ['sign', 'verify']);
assert.equal(keys.privateKey.extractable, false);

function harness(hosted, replies, hash = '', storage = new Map()) {
  const calls = [];
  const location = {hash, pathname: '/', search: ''};
  const sandbox = vm.createContext({
    document: {documentElement: {hasAttribute: () => hosted}, addEventListener() {}},
    location,
    history: {replaceState(_data, _title, url) { location.hash = url.includes('#') ? url.slice(url.indexOf('#')) : ''; }},
    sessionStorage: {getItem: key => storage.get(key), setItem: (key, val) => storage.set(key, val), removeItem: key => storage.delete(key)},
    fetch: async (path, options) => {
      calls.push({path, ...options});
      const reply = replies.shift();
      assert.ok(reply, `unexpected request: ${path}`);
      if (reply instanceof Error) throw reply;
      const [status, value] = reply;
      return {status, ok: status === 200, json: async () => value};
    },
    URLSearchParams, TextEncoder, crypto: webcrypto,
    testDevice: {id: 'd'.repeat(64), privateKey: keys.privateKey},
  });
  vm.runInContext(source + '\ndeviceTransaction = async () => testDevice;', sandbox);
  return {calls, location, run: expression => vm.runInContext(expression, sandbox), storage};
}

const legacy = harness(false, [[200, {ok: true}]], '#token=original&project=1');
await legacy.run("api('/api/board')");
assert.equal(legacy.location.hash, '#project=1');
assert.equal(legacy.calls[0].headers.Authorization, 'Bearer original');
assert.equal(legacy.calls[0].credentials, 'same-origin');

const hosted = harness(true, [[401, {}], [200, {challenge}], [200, {token: fresh}], [200, {ok: true}]],
  '#token=untrusted&project=1', new Map([[tokenKey, 'a'.repeat(64)]]));
await hosted.run("api('/api/board')");
assert.equal(hosted.location.hash, '#project=1');
assert.equal(hosted.storage.get(tokenKey), fresh);
assert.deepEqual(hosted.calls.map(call => call.path), ['/api/board', '/api/auth/start', '/api/auth/finish', '/api/board']);
assert.ok(hosted.calls.every(call => call.credentials === 'omit'));
assert.equal(hosted.calls[0].headers.Authorization, `Bearer ${'a'.repeat(64)}`);
assert.equal(hosted.calls[1].headers.Authorization, undefined);
assert.equal(hosted.calls[2].headers.Authorization, undefined);
assert.equal(hosted.calls[3].headers.Authorization, `Bearer ${fresh}`);
const response = JSON.parse(hosted.calls[2].body);
assert.ok(await webcrypto.subtle.verify({name: 'ECDSA', hash: 'SHA-256'}, keys.publicKey,
  Buffer.from(response.signature, 'hex'), new TextEncoder().encode(`pandaemon.web.proof.v1:${challenge}`)));

// Explicit 401 can refresh credentials but can never replay a mutation; an
// ambiguous transport failure cannot even trigger an auth request.
for (const [failure, expected] of [[[401, {}], 3], [new Error('transport ended'), 1]]) {
  const chat = harness(true, [failure, [200, {challenge}], [200, {token: fresh}]], '', new Map([[tokenKey, 'a'.repeat(64)]]));
  await assert.rejects(chat.run("api('/api/chat', 'POST', {message: 'hello'})"));
  assert.equal(chat.calls.length, expected);
  assert.equal(chat.calls.filter(call => call.path === '/api/chat').length, 1);
}
