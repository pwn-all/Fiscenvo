# Operations: availability, backups, monitoring and incidents

This guide is for whoever runs Fiscenvo in production. It covers the product side of business
continuity (ISO 22301) and security monitoring (ISO/IEC 27001 Annex A 8.15, 8.16): how to run several
instances, back up and restore, what to monitor and how to respond to incidents. Certification
itself belongs to the operating organisation; this document gives it the technical procedures and
evidence.

## What is stateful

Application instances keep nothing that matters in memory. Everything shared lives in PostgreSQL:

| State | Where | Notes |
| ----- | ----- | ----- |
| Business data, keys sealed to members | regular tables | Encrypted with per-company keys (see [SECURITY-MODEL.md](SECURITY-MODEL.md)). |
| Sessions, OAuth codes and tokens, WebAuthn challenges | regular tables | Any instance can serve any request; no sticky sessions. |
| Rate-limit counters, request-signature replay cache | `rate_limits`, `seen_signatures` (UNLOGGED) | One write per guarded request (about 0.4 ms on a local database). |
| Security-alert outbox | `audit_log.alert_pending` | Each alert is claimed by one instance (`FOR UPDATE SKIP LOCKED`). |
| Hourly housekeeping, bank automation, bank-feed syncs, outreach and messenger workers | `job_leases` | One instance runs each job; a second request for the same company is skipped. A lease expires after 10 minutes (so a dead instance never blocks the job) and is released only by the acquisition that holds it; bank-feed syncs stop after 8 minutes and resume next time. |
| Recurring invoices, payment reminders | row locks and unique rows | A run date is claimed under `FOR UPDATE SKIP LOCKED` and committed with its draft invoice; a reminder stage is recorded once per invoice. |

The only per-process resource is the Argon2id concurrency limit, which is meant to follow each
machine's CPU count.

**`PLUGIN_KEY` and online payments.** Besides payment plugins' background grants, `PLUGIN_KEY` lets the
public pay page of **Stripe** open a company with no member signed in (`stripe_grants`: a token whose
secret is wrapped under HKDF(`PLUGIN_KEY`, token id), made when an owner or admin saves Stripe in Settings →
Payments). With it, each customer click opens a fresh Stripe Checkout Session and expires the invoice's
earlier open ones, so a declined card never blocks the next attempt ([API.md](API.md#online-payments-stripe)).
Without it, Stripe falls back to Payment Links limited to one completed session. Keep `PLUGIN_KEY` (64 hex
characters, `openssl rand -hex 32`) out of database backups, like the other instance keys: whoever holds
both can open the companies that granted it. Replacing it revokes every grant at start-up (plugins and
Stripe); Stripe pay links then answer 404 until an owner or admin saves Settings → Payments again, which
makes a new grant (links created before keep their address).

The two UNLOGGED tables skip the write-ahead log because they are written on almost every request.
After a database crash or a failover to a replica they start empty. That only reopens a rate-limit
window and the 5-minute window in which a captured request could be replayed, and a replay still
needs the victim's session cookie and a signature from their browser's device key.

## Set in the panel vs set on the server

Owners and admins configure the outside services a company uses in **Settings → Services**. The
environment variables of the same services stay as the instance-wide default: a company that sets
nothing uses them, so existing deployments keep working unchanged. Secrets entered in the panel are
write-only (never returned, logged, audited or exported) and every change is audited with identifiers
only.

| Setting | Panel (per company, owners and admins) | Server environment (instance default) | How the panel copy is protected |
| --- | --- | --- | --- |
| Phone calls: Twilio account SID, auth token, caller numbers, calling hours, longest call | Settings → Services → Phone calls | `TWILIO_*`, `CALL_HOURS`, `CALL_MAX_MINUTES` (also the cap for calls on the operator's account) | Sealed with the company key; each call carries its own copy for Twilio's callbacks, under a per-call key Twilio sends as HTTP Basic credentials, never in a request line or access log ([CALLS.md](CALLS.md#operator-account-or-per-company)). If the company's Twilio account uses Webhooks configuration Rules, they must not match `PUBLIC_URL/api/calls/` (Rules drop URL credentials) |
| Telegram bot, WhatsApp Cloud API number | Settings → Services → Telegram and WhatsApp bots | `TELEGRAM_*`, `WHATSAPP_*` | Wrapped under `MESSENGER_KEY`, like link secrets ([MESSENGERS.md](MESSENGERS.md#a-companys-own-bot)) |
| OAuth apps for moving from Zoho Books, QuickBooks Online, Xero | Settings → Services → Apps for moving | `ZOHO_*`, `QBO_*`, `XERO_*` | Sealed with the company key ([MIGRATION.md](MIGRATION.md#server-setup-operator)) |
| Bank bridge URL and token | Settings → Services → Bank bridge | `BANK_BRIDGE_URL`, `BANK_BRIDGE_TOKEN` | Sealed with the company key; public https addresses only ([BANK-CONNECTORS.md](BANK-CONNECTORS.md#setup)) |
| Exchange-rate provider for conversions outside VAT and its API key (tax documents always use the Central Bank of the UAE) | Settings → Services → Exchange rates | `FX_PROVIDER` (`cbuae` when unset; or `ecb`, `openexchangerates`, `exchangerate_api`, `fixer`, `currencylayer`), `FX_API_KEY` (for a keyed `FX_PROVIDER` only) | Sealed with the company key; write-only, tried before it is saved ([FX-RATES.md](FX-RATES.md#settings)) |
| Company SMTP server, AI provider keys, ASP endpoint, payment providers | Settings → Email, AI assistant, E-invoicing, Payments | `SMTP_URL`/`MAIL_FROM` is the instance mailer only | Sealed with the company key |

These stay on the server, because putting them in the database (or in a company's hands) would defeat
their purpose:

| Setting | Why it stays in the environment |
| --- | --- |
| `MESSENGER_KEY`, `WEBHOOK_KEY`, `AGENT_KEY`, `PLUGIN_KEY` | Wrapping keys: they protect secrets stored in the database. Stored next to them, a database dump alone would open what they protect. |
| `DATABASE_URL`, `BIND_ADDR`, `PUBLIC_URL`, `WEB_DIR` | Needed before any company exists or the database is reachable; `PUBLIC_URL` is also part of every webhook signature and OAuth redirect. |
| `COOKIE_SECURE`, `TRUST_PROXY`, `SESSION_*`, `ARGON2_*` | Security settings of every sign-in on the instance, not of one company. |
| `DATA_RESIDENCY`, `RESIDENCY_ALLOWED_HOSTS` | The operator's compliance policy: it limits what every company's settings may reach (each host entered in the panel is checked against it). |
| `PLUGINS`, `PLUGIN_TRUSTED_KEYS`, `PLUGIN_REVOKED` | The operator's trust policy for code that runs on the server. |
| `AI_*_URL`, `STRIPE_API_URL`, `TWILIO_API_URL`, `TELEGRAM_API_URL`, `WHATSAPP_API_URL`, `FX_API_URL` | Gateway and test overrides of fixed provider hosts; a company-set URL would let any admin point the server at internal services. |
| `ALLOW_*` switches | Development switches that relax transport and network checks for the whole instance. |
| `LOG_FORMAT`, `RUST_LOG` | Process logging. |
| `SMTP_URL`, `MAIL_FROM` | The instance mailer for sign-in, verification and security mail; companies already set their own server in Settings → Email. |

## First setup

Right after a company is created (and its recovery key shown), the wizard's last step, **Set up services**,
offers the panel settings above together with the bank, moving from another app, importing customers and
team invites. Each one is set up in place, with the same component as in Settings, or skipped; nothing is
required, and a company that skips a service keeps using the server's default for it, as above. Skipped
and unfinished steps stay on the dashboard under **Finish setting up** until an owner or admin hides the
card; the checklist itself (`companies.setup`, step names and states only, not sealed) is described in
[API.md](API.md#first-setup-checklist). Members below admin never see it.

## High-availability topology

```mermaid
flowchart LR
    U[Users] --> LB[TLS load balancer<br/>health check /api/health]
    LB --> A1[Fiscenvo instance 1]
    LB --> A2[Fiscenvo instance 2]
    A1 & A2 --> PGW[Database endpoint<br/>VIP or managed DNS]
    PGW --> P[(PostgreSQL primary<br/>UAE region, zone A)]
    P -- streaming replication --> R[(Replica<br/>UAE region, zone B)]
    P -- WAL archive --> B[(Encrypted backup repository<br/>second UAE location)]
```

- Run two or more instances in different zones, behind a TLS-terminating load balancer. Set
  `TRUST_PROXY=true` and `COOKIE_SECURE=true`. The load balancer health check is `GET /api/health`.
- Run PostgreSQL with a streaming replica in another zone of a UAE region (a UAE cloud region or
  UAE data centres). Use automatic failover (a managed PostgreSQL service, or Patroni). Instances
  connect through one stable endpoint (a virtual IP or managed DNS name) that follows the primary.
- Keep the database, replica and backups inside the UAE if your contracts or the ASP accreditation
  require local data residency.
- Encrypt the database volumes and the backup repository at rest (cloud KMS or LUKS). Business data is
  already encrypted by the application; disk encryption also covers metadata such as email addresses,
  document numbers and dates.
- Size the connection pool: each instance opens up to 20 connections.

## Backups and point-in-time recovery

Use pgBackRest (or WAL-G) with continuous WAL archiving:

```ini
# /etc/pgbackrest/pgbackrest.conf (example)
[global]
repo1-type=s3
repo1-s3-endpoint=<object storage in a second UAE location>
repo1-s3-bucket=fiscenvo-backups
repo1-cipher-type=aes-256-cbc
repo1-cipher-pass=<from your secret store>
repo1-retention-full=5
repo1-retention-diff=14
archive-async=y

[fiscenvo]
pg1-path=/var/lib/postgresql/18/main
```

```text
# postgresql.conf
archive_mode = on
archive_command = 'pgbackrest --stanza=fiscenvo archive-push %p'
archive_timeout = 60
```

- Schedule a full backup weekly and a differential backup daily. The retention above keeps about five
  weeks of point-in-time recovery; keep monthly full backups for as long as your policy requires.
- Backup files contain business data only as ciphertext. Restoring them is useless without a
  member's password or the company recovery key, which is why recovery keys need custody (below).
- The in-app full backup (Settings → Import / Export, [BACKUP.md](BACKUP.md)) is a portable copy of one company:
  every module and file as AES-256 zip parts under a password the user chooses, checked by SHA-256 and an
  HMAC on restore. It is not a replacement for database backups: it is made by a member when they choose,
  and it leaves out credentials of connected services, members and the audit log. After a restore, enter
  the credentials again and invite the members.
- The full backup needs temporary disk space for the backup's size on the instance that runs the job
  (`TMPDIR`, by default `/tmp`), and stores the parts in PostgreSQL (`backup_chunks`) until they are
  downloaded or an hour has passed. Size the database volume for the largest company backup that may be
  waiting, and keep `/tmp` on a disk with room for it. A restore runs in one transaction.
- The audit log is never purged by the application. Keep it in backups for at least as long as tax
  records (5 years for VAT, 15 years for VAT records related to real estate, Executive Regulation
  Art. 71(2); 7 years for Corporate Tax).

## Recovery objectives

Suggested targets; set your own in the business continuity plan.

| Scenario | Recovery | RPO | RTO |
| -------- | -------- | --- | --- |
| One instance fails | The load balancer drops it | 0 | Seconds |
| Database primary fails | Automatic failover to the replica | Seconds (asynchronous replication) | 5 minutes |
| Zone lost | Instances and replica in the other zone | Seconds | 15 minutes |
| Region or provider lost | Restore from the backup repository in the second location | 1 minute (`archive_timeout`) | 4 hours |
| Data deleted or corrupted by mistake | Point-in-time restore to a new cluster, then copy back | To the chosen second | 4 hours |

## Restore drill

Run it every quarter and after major upgrades, and keep the record as evidence.

1. Provision an isolated PostgreSQL server (no route to production, no production SMTP).
2. Restore to a point in time: `pgbackrest --stanza=fiscenvo --type=time "--target=<timestamp>" restore`,
   then start PostgreSQL and wait for recovery to finish.
3. Start one Fiscenvo instance against it with `SMTP_URL` unset, so no reminders or alerts are sent.
4. Check `GET /api/health`, then sign in with a dedicated drill account and open its drill company:
   the data must decrypt, which proves keys and data were restored consistently.
5. Compare row counts of `invoices`, `expenses` and `audit_log` with the production figures at the
   target time.
6. Record the time from start to step 4 (actual RTO) and the newest restored audit entry (actual RPO).
   Destroy the restored copy.

## Monitoring and alerting

### Logs

Set `LOG_FORMAT=json` to get one JSON object per line on standard output and ship it to your SIEM.
Every audit event is also logged on the target `security` with these fields:

| Field | Content |
| ----- | ------- |
| `timestamp`, `level`, `target` | Standard fields; `target` is `security` |
| `action` | Audit action, for example `user.login_failed`, `member.revoked` |
| `user`, `company` | UUIDs, when known |
| `ip` | Client address (from `X-Forwarded-For` behind a trusted proxy) |
| `outcome` | `success`, or `failure` for refused or suspicious events |

No secrets or business data are logged. Alert emails are logged as `action=security.alert_sent`
with the alert name and outcome.

### What to watch

| Signal | Why |
| ------ | --- |
| `outcome=failure` rate, especially `user.login_failed`, `user.recover_failed`, `user.passkey_failed` | Password guessing, credential stuffing |
| `session.revoked_suspicious`, `oauth.refresh_reused` | Stolen cookies or tokens |
| `member.revoked`, `company.key_rotated`, `company.recovery_key_replaced`, `token.created` | Changes to who can read company data |
| `security.alert_sent` with `outcome=failure` | Alerts are not reaching people (SMTP problem) |
| HTTP 5xx and 429 rates; `/api/health` from outside | Outages and abuse |
| Replication lag, WAL archive failures, backup job status, disk space | Continuity |
| TLS certificate expiry | Availability |

### Email alerts

Security events are emailed (English and Arabic) through the instance SMTP server, at most once per
event type and recipient every 15 minutes and 20 per recipient per hour:

- to the user: sign-in from a new device or network, 5 failed sign-ins within 15 minutes, password
  changed or reset, authenticator app on or off, passkey added or removed, account recovered,
  suspicious session ended, connected-app token reused, API token created;
- to the company's owners and admins: member invited, joined or revoked, company key rotated,
  recovery key replaced, and the AI provider refusing the company key (`ai.key_rejected`: expired or
  revoked; `ai.no_credit`: no credit or quota left). An AI refusal is recorded once per change, not on
  every failed call, and shows in Settings → AI until the key passes a check or is replaced.

The list is `ALERTS` in `backend/src/alerts.rs`. Each user also sees their recent security events in
Settings → Security. Without SMTP the events are still recorded and shown, but no email is sent. An
alert whose email fails is logged and not retried.

### Dependency and code scanning

The `Security` workflow runs on every push, pull request and weekly: `cargo audit` (RustSec) and
`npm audit --audit-level=high` fail the build on known vulnerabilities, and CodeQL scans the Rust
and TypeScript code. Dependabot proposes updates for Cargo, npm, GitHub Actions and container images.

Reviewed advisories that do not fail the build:

| Advisory | Crate | Decision |
| -------- | ----- | -------- |
| RUSTSEC-2026-0206 (unmaintained) | `rustybuzz` | Accepted: it shapes Arabic text in PDFs generated from our own embedded font, never from untrusted fonts. Replace when the PDF writer moves to a maintained shaper. |
| RUSTSEC-2026-0192 (unmaintained) | `ttf-parser` | Accepted for the same reason (dependency of `rustybuzz`). |

CodeQL findings reviewed and dismissed on GitHub, each with this reason:

| Rule | Where | Why it is not a vulnerability |
| ---- | ----- | ----------------------------- |
| `rust/hard-coded-cryptographic-value` | `backend/tests`, `#[cfg(test)]` modules | Fixed passwords and keys in test fixtures. `backend/tests` is excluded from scanning (`.github/codeql/codeql-config.yml`). |
| `rust/hard-coded-cryptographic-value` | HKDF calls in `crypto.rs`, `team.rs`, `consolidation.rs`, `messengers.rs`, `outreach.rs` | The constant is the HKDF salt or `info` label (domain separation, RFC 5869), not a secret. The input key is a random 256-bit key or an Argon2id output with a per-user random salt. |
| `rust/hard-coded-cryptographic-value` | `messengers.rs` (`"telegram"`, `"whatsapp"`) | The platform name goes into the AEAD associated data and the chat-hash input as a domain label; the key is the operator's random `MESSENGER_KEY`. |
| `rust/hard-coded-cryptographic-value` | `auth.rs`, `verify_password` | A dummy salt for unknown accounts, so sign-in spends the same Argon2id time and does not reveal which emails exist. It protects nothing. |
| `rust/cleartext-logging` | `migrate.rs`, `MigrateConfig::from_env` | The start-up panic names the two environment variables that must be set together; it never prints their values. |
| `rust/weak-sensitive-data-hashing` | `crypto.rs`, `sha256` | The hashed value is a 256-bit key derived from the password with Argon2id, not the password; passwords are only ever hashed with Argon2id. |
| `rust/unsafe-deserialization` | `integrations.rs` (OAuth, MCP), `messengers.rs` (webhooks, after the signature or secret check) | JSON parsed into `serde_json::Value`: memory-safe, with no object or gadget deserialization. The body size is limited and every field is validated after parsing. |

New findings are triaged the same way: fix real issues; dismiss a false positive only with a written
reason on the alert, and add the pattern here.

## Incident response

1. **Detect** through SIEM rules, alert emails, user reports or [SECURITY.md](../SECURITY.md) reports.
2. **Contain**, depending on what is affected:
   - a user account: the user ends sessions and changes the password (Settings → Security); an admin
     removes the member, which rotates the company key;
   - an API or AI connection: revoke the token in Settings → Integrations;
   - a leaked recovery key: replace it (Team → Recovery key);
   - an attacker on the network: block addresses at the load balancer;
   - a compromised server: take it out of the load balancer, rebuild it from a clean image and
     rotate the database password and SMTP and other credentials. Company keys are not stored on the
     server, but data opened during the compromise must be treated as exposed; owners can rotate the
     company key (Team → Rotate key).
3. **Eradicate and recover** with a clean deployment, then a point-in-time restore if data was changed.
4. **Notify** affected customers and authorities as required by law (for example the UAE Personal Data
   Protection Law), and your ASP if e-invoicing was affected.
5. **Review** within two weeks: root cause, timeline from the audit log, and corrective actions.

## Recovery-key custody

The company recovery key is the only way back to a company's data if every owner loses their
password. Nobody, including the operator, can recover data without it.

- Print it when it is shown (it is shown once) and keep two copies in separate locked places,
  for example a safe in the office and one at the company's bank or lawyer.
- Use dual control: opening the envelope needs two named people, and each use is recorded.
- Never store it in email, chat or a shared drive.
- Replace it (Team → Recovery key) when a person who had access leaves, and check once a year that
  the printed copy is readable and the custody record is current.
