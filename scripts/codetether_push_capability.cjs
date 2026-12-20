#!/usr/bin/env node
// Inspect or enable push only for CodeTether's iOS bundle. Never prints credentials.
const { spawnSync } = require('node:child_process');
const crypto = require('node:crypto');

async function main() {
  if (process.argv.slice(2).some(arg => arg !== '--enable')) throw Error('Use --enable or no arguments');
  const result = spawnSync('vault', ['kv', 'get', '-format=json',
    'secret/codetether/ios-api-key'], { encoding: 'utf8', timeout: 15000 });
  if (result.status !== 0) throw Error('CodeTether Apple API credential unavailable; details suppressed');
  const key = JSON.parse(result.stdout).data.data;
  const filename = Object.keys(key).find(name => /^AuthKey_[A-Z0-9]+\.p8$/.test(name));
  if (!filename || !key.issuer_id) throw Error('Missing Apple API credential metadata');
  const encode = value => Buffer.from(JSON.stringify(value)).toString('base64url');
  const now = Math.floor(Date.now() / 1000);
  const input = encode({ alg: 'ES256', kid: filename.slice(8, -3), typ: 'JWT' }) + '.' +
    encode({ iss: key.issuer_id, iat: now, exp: now + 180, aud: 'appstoreconnect-v1' });
  const token = input + '.' + crypto.sign('sha256', Buffer.from(input), {
    key: key[filename], dsaEncoding: 'ieee-p1363',
  }).toString('base64url');
  async function api(route, body) {
    const response = await fetch('https://api.appstoreconnect.apple.com/v1/' + route, {
      method: body ? 'POST' : 'GET',
      headers: { Authorization: 'Bearer ' + token, 'Content-Type': 'application/json' },
      ...(body ? { body: JSON.stringify(body) } : {}), signal: AbortSignal.timeout(15000),
    });
    if (!response.ok) throw Error('Apple API HTTP ' + response.status + '; inspect before retrying a write');
    return response.json();
  }
  const bundles = await api('bundleIds?filter%5Bidentifier%5D=run.codetether.ios');
  if (bundles.data.length !== 1) throw Error('Expected exactly one registered CodeTether bundle');
  const bundle = bundles.data[0];
  const route = 'bundleIds/' + bundle.id + '/bundleIdCapabilities';
  let capabilities = await api(route);
  const enabled = () => capabilities.data.some(item => item.attributes.capabilityType === 'PUSH_NOTIFICATIONS');
  if (!enabled() && process.argv.includes('--enable')) {
    await api('bundleIdCapabilities', { data: { type: 'bundleIdCapabilities',
      attributes: { capabilityType: 'PUSH_NOTIFICATIONS' },
      relationships: { bundleId: { data: { type: 'bundleIds', id: bundle.id } } },
    } });
    capabilities = await api(route);
    if (!enabled()) throw Error('Push capability was not confirmed by read-back');
  }
  console.log(JSON.stringify({ bundleId: bundle.attributes.identifier, pushEnabled: enabled(),
    apnsProviderCredentialCreated: false, provisioningProfileRegenerated: false }));
}
main().catch(error => { console.error(error.message); process.exitCode = 1; });
