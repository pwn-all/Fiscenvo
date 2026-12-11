'use strict';

const crypto = require('node:crypto');

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
// Zapier may run a hook a little after it arrived; a replay of a genuine delivery only re-reads the record.
const TOLERANCE_SECS = 3600;

/** `https://server/api/companies/<id><path>`; refuses plain http (the token travels in a header). */
const api = (z, bundle, path = '') => {
  let server = String(bundle.authData.server || '').trim();
  // Trailing slashes off in one linear pass: /\/+$/ is polynomial on a long run of them (CodeQL js/polynomial-redos).
  let end = server.length;
  while (end > 0 && server[end - 1] === '/') end--;
  server = server.slice(0, end);
  const company = String(bundle.authData.company_id || '').trim();
  if (!/^https:\/\/[^/]+/i.test(server)) {
    throw new z.errors.Error('The server URL must start with https://', 'invalid_server', 400);
  }
  if (!UUID.test(company)) {
    throw new z.errors.Error('The company ID is not valid (Settings → Company shows it)', 'invalid_company', 400);
  }
  return `${server}/api/companies/${company}${path}`;
};

/** Checks `Fiscenvo-Signature: t=<unix>,v1=<hex HMAC-SHA256(secret, "<t>.<body>")>` (docs/WEBHOOKS.md). */
const verify = (secret, header, raw, now = Date.now() / 1000) => {
  // No secret (a subscription without one) must not become the HMAC key "undefined".
  if (typeof secret !== 'string' || !secret) return false;
  const parts = Object.fromEntries(
    String(header || '')
      .split(',')
      .map((p) => p.split('=')),
  );
  const expected = crypto.createHmac('sha256', String(secret)).update(`${parts.t}.${raw}`).digest('hex');
  const got = Buffer.from(String(parts.v1 || ''));
  return (
    got.length === expected.length &&
    crypto.timingSafeEqual(got, Buffer.from(expected)) &&
    Math.abs(now - Number(parts.t)) <= TOLERANCE_SECS
  );
};

/** A header from Zapier's raw request, whatever its case or `Http-` prefix. */
const header = (headers, name) => {
  const hit = Object.entries(headers || {}).find(([k]) => k.toLowerCase().replace(/^http-/, '') === name);
  return hit && hit[1];
};

/** `YYYY-MM-DD` from a Zapier date or datetime. */
const day = (v) => (v ? String(v).slice(0, 10) : undefined);

module.exports = { api, verify, header, day };
