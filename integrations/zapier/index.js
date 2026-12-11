'use strict';

const { version: platformVersion } = require('zapier-platform-core');
const { version } = require('./package.json');
const { api } = require('./lib');
const triggers = require('./triggers');
const creates = require('./creates');
const searches = require('./searches');

const authentication = {
  type: 'custom',
  fields: [
    {
      key: 'server',
      label: 'Server URL',
      required: true,
      helpText: 'Your Fiscenvo address, e.g. https://books.example.ae',
    },
    {
      key: 'company_id',
      label: 'Company ID',
      required: true,
      helpText: 'The id in the app address: /c/<company id>/…',
    },
    {
      key: 'token',
      label: 'API token',
      required: true,
      type: 'password',
      helpText:
        'Settings → Integrations → API tokens, **full** scope, made by an owner or admin. Full scope lets this connection ' +
        'do anything your role allows (issue, email, delete): keep it for Zapier only and revoke it when you stop.',
    },
  ],
  // A cheap authenticated read: the company itself (404 when the token was not granted this company).
  test: async (z, bundle) => {
    const c = (await z.request({ url: api(z, bundle) })).data;
    return { id: c.id, role: c.role, name: (c.profile && (c.profile.trade_name || c.profile.legal_name)) || c.id };
  },
  connectionLabel: '{{bundle.inputData.name}}',
};

const addToken = (request, z, bundle) => {
  if (bundle.authData && bundle.authData.token) {
    request.headers.Authorization = `Bearer ${bundle.authData.token}`;
  }
  return request;
};

// Fiscenvo errors are `{ error, message, fields? }` (docs/API.md "Errors").
const explainErrors = (response, z) => {
  if (response.skipThrowForStatus) return response;
  if (response.status === 401) {
    throw new z.errors.ExpiredAuthError('The Fiscenvo API token is invalid, expired or revoked.');
  }
  if (response.status >= 400) {
    const body = response.data || {};
    const fields = body.fields
      ? `: ${Object.entries(body.fields)
          .map(([k, v]) => `${k} ${v}`)
          .join(', ')}`
      : '';
    throw new z.errors.Error(
      `${body.message || `HTTP ${response.status}`}${fields}`,
      body.error || 'http_error',
      response.status,
    );
  }
  return response;
};

const byKey = (list) => Object.fromEntries(list.map((x) => [x.key, x]));

module.exports = {
  version,
  platformVersion,
  authentication,
  beforeRequest: [addToken],
  afterResponse: [explainErrors],
  triggers: byKey(triggers),
  creates: byKey(creates),
  searches: byKey(searches),
};
