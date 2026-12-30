# Operations: availability, backups, monitoring and incidents

This guide is for whoever runs Fiscenvo in production. It covers the product side of business
continuity (ISO 22301) and security monitoring (ISO/IEC 27001 Annex A 8.15, 8.16): how to run several
instances, back up and restore, what to monitor and how to respond to incidents. Certification
itself belongs to the operating organisation; this document gives it the technical procedures and
evidence.

**Server mode and local mode.** With `DATABASE_URL` set (Docker, Compose, your own PostgreSQL) Fiscenvo runs
as a server, as everything below describes, and logs `server mode` at start-up. Without `DATABASE_URL` at
all, for example when someone double-clicks the downloaded program, it runs in [local mode](#local-mode) on
that one computer, with its own database.

## What is stateful

Application instances keep nothing in memory that others need. Everything shared lives in PostgreSQL:

| State | Where | Notes |
| ----- | ----- | ----- |
| Business data, keys sealed to members | regular tables | Encrypted with per-company keys (see [SECURITY-MODEL.md](SECURITY-MODEL.md)). |
| Sessions, OAuth codes and tokens, WebAuthn challenges | regular tables | Any instance can serve any request; no sticky sessions. |
| Rate-limit counters, request-signature replay cache | `rate_limits`, `seen_signatures` (UNLOGGED) | One write per guarded request (about 0.4 ms on a local database). |
| Writes in progress and answers of the last 24 hours, for repeated requests | `idempotency_keys` | Two small writes per change, plus the encrypted answer (at most 1 MiB). A running write says every 10 seconds that it lives, so a dead instance is noticed ([SECURITY-MODEL.md](SECURITY-MODEL.md#answers-kept-for-repeated-requests)). |
| Security-alert outbox | `audit_log.alert_pending`, `job_leases` | One instance at a time sends the pending alerts, each counted and marked done once its letters were handled: one that stops in between leaves the alert to the next, which may send it a second time. |
| Webhook outbox | `webhook_endpoints.busy_until`, `webhook_deliveries` | An endpoint is claimed by one instance (`FOR UPDATE SKIP LOCKED`, a two-minute lease) for its next deliveries. |
| Letters waiting to be sent again | memory of the instance that sent them | The exception: a restart within the hour drops them ([Letters refused for now](#letters-refused-for-now)). |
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

**`PLUGIN_KEY` and e-invoice status webhooks.** An owner may also let the server apply Flick's or A-Cube's status
webhooks at once (`einvoice_grants`, made the same way; [E-INVOICING.md](E-INVOICING.md), "Status webhooks"). Without
`PLUGIN_KEY` the switch is unavailable and statuses come from the automation run's checks; replacing the key revokes
these grants too, and their webhook addresses: the owner turns it on again and gives the provider the new address.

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
| `FTA_VENDOR_REGISTRATION`, `FTA_VENDOR_NAME` | The number the FTA gives the software vendor at certification and the vendor's company name, written into every VAT return file ([TAX-FILING.md](TAX-FILING.md#return-files)); the vendor's, the same for every company. Empty until certification. |
| `SMTP_URL`, `MAIL_FROM` | The instance mailer for sign-in, verification and security mail; companies already set their own server in Settings → Email. |
| `CLAMD_URL`, `CLAMD_FAIL_OPEN` | The hosting's malware scanner (a ClamAV daemon, `tcp://host:3310` or `unix:/run/clamav/clamd.ctl`) for every file from outside, and whether files are taken unscanned while it does not answer (default: refused, `503 scanner_unavailable`); a company-set address would let any admin point the server at internal hosts ([SECURITY-MODEL.md](SECURITY-MODEL.md#other-controls)). |

## First setup

Right after a company is created (and its recovery key shown), the wizard's last step, **Set up services**,
offers the panel settings above together with the bank, moving from another app, importing customers and
team invites. Each one is set up in place, with the same component as in Settings, or skipped; nothing is
required, and a company that skips a service keeps using the server's default for it, as above. Skipped
and unfinished steps stay in the notification bell under **Finish setting up** until an owner or admin hides
it; the checklist itself (`companies.setup`, step names and states only, not sealed) is described in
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
- Size PostgreSQL's `max_connections`: each instance opens up to 20 connections (and one more while it updates the
  schema at start).
- `GET /api/health` asks the database, for at most 2 seconds, and answers `503` while it does not answer, so the load
  balancer sends nobody to an instance that cannot work. Let it take an instance out after a few failures in a row, not
  after one, and do not restart instances because of it: they work again by themselves once the database answers.
- An instance stops on SIGTERM (`docker stop`, `systemctl stop`), SIGINT and, unless it was started with `nohup`, SIGHUP:
  it takes no new connections, finishes the requests under way, lets the background work end after its current piece
  and exits with 0. What is not finished after 8 seconds is rolled back, so leave it at least the 10 seconds that
  Docker allows by default. A full backup or restore under way is interrupted: a restore leaves the company empty, and
  either is started again.

### Limits of waiting

No request waits for ever, and one company cannot take all connections of an instance:

| What | Limit | Then |
| ---- | ----- | ---- |
| A transaction waits for its turn (at most 8 of the 20 connections, 4 of them for one company, belong to transactions that need a second connection; 2 more to full backups and restores) | 30 seconds, holding nothing | `503 busy` |
| A request waits for a free connection, or for the database to accept one | 5 seconds | `503 busy` |
| A connection is asked whether it lives, before each use and after it | 1 second (a last question after it, asked right after an answer, has no limit of its own: a connection that falls silent at that very moment keeps its place until its TCP connection ends) | It is closed and replaced |
| A statement waits for a record another request is changing (`lock_timeout`) | 10 seconds | `409 busy` |
| A transaction says nothing (`idle_in_transaction_session_timeout`): its server hangs | 60 seconds; 10 minutes for closing books, filing, key rotation, backup and restore; 1 hour for the delivery of security alerts | PostgreSQL ends it and frees its records |
| A server is gone without closing its connections (PostgreSQL's TCP keepalives) | 60 seconds | PostgreSQL ends its sessions |
| The work of a request | 5 minutes; 30 minutes for automatic work, the assistant and MCP, imports, moving from another app, backup parts, tax filings and archives, audit files, sending email and key rotation | Stopped and rolled back, its connection freed: `503 request_interrupted` for a write (look whether it was saved), `503 busy` for a read |
| A round of background work | 1 hour; 6 hours for a full backup or restore | Ended, tried again at the next round (a backup is started again) |

The Linux of an application server repeats unanswered packets for about 15 minutes before it gives up a connection. To
notice a database host that is gone within about 25 seconds, `docker-compose.yml` sets `net.ipv4.tcp_retries2` to 6 in
the app's container. Set the same on other installations (`sysctl -w net.ipv4.tcp_retries2=6`, or the container's
`--sysctl`); without it the limits above still end every request.

`lock_timeout` and `idle_in_transaction_session_timeout` can be set in the database address, for example
`DATABASE_URL=postgres://…/fiscenvo?options=-c%20lock_timeout%3D20s`. A connection pooler between the app and
PostgreSQL must pass the `options` start-up parameter on.

## Backups and point-in-time recovery

The database of `docker-compose.yml` is backed up with a dump ([how, and how to go back to
it](GETTING-STARTED.md#update-and-go-back)). For recovery to any point in time, run a PostgreSQL of your own with pgBackRest
(or WAL-G) and continuous WAL archiving:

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
  and it leaves out credentials of connected services, members, public and portal links, a VAT group's registration and
  the audit log. After a restore, enter the credentials again, invite the members and choose **Resume automatic work** in
  the notice at the top of the app: until then the restored company issues and sends nothing by itself.
- The full backup needs temporary disk space for the backup's size on the instance that runs the job
  (`TMPDIR`, by default `/tmp`), and stores the parts in PostgreSQL (`backup_chunks`) until they are
  downloaded or an hour has passed. Size the database volume for the largest company backup that may be
  waiting, and keep `/tmp` on a disk with room for it. A restore runs in one transaction. Each job has its own folder
  there (`fiscenvo-backup-…`, the files inside encrypted), deleted with the job. What a server that stopped in the middle
  leaves is deleted when an instance on that disk starts and every hour after: a folder in use is locked by its process
  and never touched, one on a disk where files cannot be locked goes after a day without changes. Only folders with the
  exact name the app gives them and its lock file inside are deleted, never one you put there.
- The audit log is never purged by the application. Keep it in backups for at least as long as tax
  records (5 years for VAT, 15 years for VAT records related to real estate, Executive Regulation
  Art. 71(2); 7 years for Corporate Tax).

## Recovery objectives

Suggested targets; set your own in the business continuity plan.

| Scenario | Recovery | RPO | RTO |
| -------- | -------- | --- | --- |
| One instance fails | The load balancer drops it; the database frees what it held (at most 60 seconds) | 0 | Seconds, a minute for a company it was writing for |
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
  revoked; `ai.no_credit`: no credit or quota left), and a supplier's bank details changed
  (`supplier.bank_details_changed`: supplier payments now go to another account). An AI refusal is recorded once per
  change, not on every failed call, and shows in Settings → AI until the key passes a check or is replaced.

The list is `ALERTS` in `backend/src/alerts.rs`. Each user also sees their recent security events in
Settings → Security. Without SMTP the events are still recorded and shown, but no email is sent.

### Letters refused for now

One letter, connecting and the whole dialogue included, takes at most 60 seconds, through the instance's server or a
company's. What the app sends in the background (invitations, password resets, address confirmations, alerts and
notices) goes again after 1, 5, 15 and 40 minutes when the mail server asks to repeat it later (a `4xx`, such as
greylisting or a sign-in that cannot be checked right now) or cannot be reached. A refusal for good (`5xx`), a TLS or sign-in error is logged and not repeated, and
neither is a letter whose text was handed over without a reply: it may have arrived. The letters that wait are held in
memory only, because their links are secrets that are not written to the database: a restart within the hour drops them
(the log names the place in the code each came from). Invite the person or ask for the link again.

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
| `rust/hard-coded-cryptographic-value` | `backend/tests`, `#[cfg(test)]` modules | Fixed passwords and keys in test fixtures. `backend/tests` and the browser tests (`web/e2e`) are excluded from scanning (`.github/codeql/codeql-config.yml`). |
| `rust/hard-coded-cryptographic-value` | HKDF calls in `crypto.rs`, `team.rs`, `consolidation.rs`, `messengers.rs`, `outreach.rs` | The constant is the HKDF salt or `info` label (domain separation, RFC 5869), not a secret. The input key is a random 256-bit key or an Argon2id output with a per-user random salt. |
| `rust/hard-coded-cryptographic-value` | `messengers.rs` (`"telegram"`, `"whatsapp"`) | The platform name goes into the AEAD associated data and the chat-hash input as a domain label; the key is the operator's random `MESSENGER_KEY`. |
| `rust/hard-coded-cryptographic-value` | `auth.rs`, `verify_password` | A dummy salt for unknown accounts, so sign-in spends the same Argon2id time and does not reveal which emails exist. It protects nothing. |
| `rust/cleartext-logging` | `migrate.rs`, `MigrateConfig::from_env` | The start-up panic names the two environment variables that must be set together; it never prints their values. |
| `rust/weak-sensitive-data-hashing` | `crypto.rs`, `sha256` | The hashed value is a 256-bit key derived from the password with Argon2id, not the password; passwords are only ever hashed with Argon2id. |
| `rust/unsafe-deserialization` | `integrations.rs` (OAuth, MCP), `messengers.rs` (webhooks, after the signature or secret check) | JSON parsed into `serde_json::Value`: memory-safe, with no object or gadget deserialization. The body size is limited and every field is validated after parsing. |
| `rust/unsafe-deserialization` | `expenses.rs` (`ExpenseData::asked`), `sales.rs` (`schedule_in`) | A purchase or a schedule parsed into its typed struct: numbers, texts and lists, no code runs. The body size is limited, and both are validated before anything is stored. |
| `rust/cleartext-logging` | `#[cfg(test)]` modules | Messages of assertions about the figures of a fixture. |

New findings are triaged the same way: fix real issues; dismiss a false positive only with a written
reason on the alert, and add the pattern here.

## Local mode

The downloads of a release ([RELEASES.md](RELEASES.md#downloads)) are one program file per operating system
that runs Fiscenvo on the user's own computer. It starts in local mode when `DATABASE_URL` is not set at all
(`local mode: …` in the log). Local mode is in builds with the cargo feature `desktop` (the release
downloads); a build without it stops and asks for `DATABASE_URL`. To build one yourself: `npm run build` in
`web/`, then `cargo build --release --features desktop` in `backend/` (the build downloads the pinned
PostgreSQL archive once, or takes it from `~/.theseus/postgresql/`).

| | Local mode |
| --- | --- |
| Data folder | macOS `~/Library/Application Support/Fiscenvo`, Windows `%APPDATA%\Fiscenvo`, Linux `$XDG_DATA_HOME/fiscenvo` or `~/.local/share/fiscenvo`. Private to the user (0700 on Unix; on Windows the user profile's permissions). |
| `config.json` | The web and database ports, the database password, the four instance keys (`MESSENGER_KEY`, `WEBHOOK_KEY`, `AGENT_KEY`, `PLUGIN_KEY`, 32 random bytes each, made on first run) and who may open the install. 0600 on Unix. A damaged file stops the start-up rather than being replaced: new keys would lock the database and revoke every grant. |
| PostgreSQL | PostgreSQL 18 inside the program ([postgresql_embedded](https://github.com/theseus-rs/postgresql-embedded), version and SHA-256 pinned in `backend/.cargo/config.toml` and `backend/postgresql.sha256`), unpacked to `postgresql/<version>` on first run, data in `pgdata/`. It listens on 127.0.0.1 only, with a random password, no Unix socket and `fsync` on. It stops (fast shutdown) when Fiscenvo stops: Ctrl+C, the window closed, logging out or shutting down. A database server left running by a run that was killed is reused by the next start. |
| Web app | Inside the program, unpacked to `web-<hash>/` once per build. `WEB_DIR` still points it elsewhere. |
| Address | `http://localhost:<port>` on 127.0.0.1. The port (20000–29999) is chosen on first run and kept, because a browser keeps its device key per address; if another program has taken it, a new one is chosen and saved. The default browser opens at start-up. |
| One run per data folder | A lock file. Starting the program again while it runs only opens the browser at the running one. |
| Other settings | Environment variables work as on a server (AI gateways, `SMTP_URL`, data residency, `SESSION_*`…). Local mode sets `DATABASE_URL`, `BIND_ADDR`, `PUBLIC_URL`, `TRUST_PROXY` and the four keys itself. |
| Start-up errors | Logged; when started in a terminal window the window stays open until Enter, so the message can be read. |

Fiscenvo refuses to run its database as root on Linux and macOS (PostgreSQL does): start it as your normal
user.

### Signing in on http://localhost

The device-bound session (WebCrypto), passkeys and `SameSite=Strict` need a secure context, and every
current browser treats `http://localhost` as one. Cookies differ:

| On `http://localhost` | Chrome, Edge | Firefox | Safari |
| --- | --- | --- | --- |
| Device key (WebCrypto, IndexedDB) | Yes | Yes | Yes |
| `Secure` and `__Host-` cookie | Yes (since 89) | Yes (since 75) | **No**: dropped ([WebKit 232088](https://bugs.webkit.org/show_bug.cgi?id=232088), [218980](https://bugs.webkit.org/show_bug.cgi?id=218980)) |
| Passkeys, relying party `localhost` | Yes | Yes | Yes |

So in local mode on plain `http://localhost`, and only there, the session cookie is `einv_sid` with
`HttpOnly; SameSite=Strict; Path=/` but without `Secure` and the `__Host-` prefix. Nothing else changes: the
traffic never leaves the computer, and the cookie alone is still useless without the browser's
non-extractable device key and a valid request signature. Servers, and local mode at an https address, keep
`__Host-einv_sid; Secure` (`Config::secure_cookie`). Open `http://localhost:<port>`, not `127.0.0.1`: passkeys
belong to the name `localhost`. Checked with Chromium; Firefox and Safari follow their documented behaviour
above and were not run here.

### Who can open it

**Settings → Preferences → Who can open Fiscenvo.** Only the install's first account (the person who installed
it) changes it, with its password; the change is audited as `install.access_changed` (the choice only) and
Fiscenvo restarts itself with the new setting.

| Choice | Listens on | Address | How other devices get in |
| --- | --- | --- | --- |
| This computer only (default) | 127.0.0.1 | `http://localhost:<port>` | They do not |
| Other devices on my network | All interfaces | `https://<computer>.local:<port>`, or `https://<LAN address>:<port>` | The install's own certificate authority (below) |
| The internet, at my own domain | 127.0.0.1 | `https://<your domain>` | Your tunnel or reverse proxy on this computer (Cloudflare Tunnel, Caddy, Tailscale Funnel…) forwarding to `http://localhost:<port>` and setting `X-Forwarded-For`; Fiscenvo trusts it as a server behind a proxy (`TRUST_PROXY`) |

- Anything beyond this computer is https. Plain http on a network would show passwords and session cookies
  to anyone on it and break secure cookies, passkeys and the device key, so it is not offered; the domain
  must be a name (not an IP address).
- Before switching the panel warns what exposure means: anyone who reaches the address can try to sign in;
  every account needs its password and a second factor; keep the computer's system and Fiscenvo up to date;
  backups are the owner's responsibility.
- The welcome screen (before the first account) asks the same question, but opening beyond this computer
  waits until the account exists, so nobody else can create the install's first account in between.
- **Sign-up is by invitation.** A local install keeps one business's books, so after its first account nobody
  creates an account there without an invitation to one of its companies: `POST /api/auth/register` takes the
  invitation's token (`invitation`, sent by the sign-up page from the invitation link) and refuses anything else
  with `403 invitation_required`, also when the token is another address's. Two sign-ups at once on a fresh
  install make one first account: the other is refused the same way. The owner invites people from
  **Team** and hands them the link when the install cannot email.
- **Recovery without email.** An install with no `SMTP_URL` cannot email the second proof that account recovery
  and a first factor for an older account ask for. In local mode Fiscenvo shows that 6-digit code where only
  someone at this computer sees it: in its own window (the console it runs in) and in `sign-in-code.txt` in the
  data folder. It never goes over the network, and it is valid for 10 minutes and 5 attempts like an emailed
  one. Being at the computer is the second proof, as it already is for the data folder. So an owner who lost
  their password or authenticator opens `http://localhost:<port>/recover` on this computer, uses the company
  recovery key, and types the code from the window. Only a request from this computer itself asks for one
  (from loopback, to `localhost`, `127.0.0.1` or `[::1]`, with no proxy headers such as `X-Forwarded-For`,
  `Forwarded` or `CF-Connecting-IP`): an HTTP tunnel (cloudflared, ngrok http) sends your public name or those
  headers and gets `email_code_unavailable`. A raw TCP relay (ngrok tcp, `ssh -R`, socat) cannot be told from a
  browser here, which is why the code, not the address, is the proof. With internet access, set `SMTP_URL`
  (or switch back to this computer only by setting `"access": "local"` in `config.json` while Fiscenvo is
  closed) first.
- Passkeys belong to an address. Changing it needs the authenticator app on the owner's account; everyone
  adds their passkeys again at the new address (password and authenticator app work everywhere).

### Other devices on the network: the install's own certificate authority

- On first use Fiscenvo makes a certificate authority (CA) for this install (ECDSA P-256, 10 years) in `lan/`
  of the data folder; its key `lan/ca.key` (0600) never leaves the folder. The server certificate (397 days)
  names `<computer>.local` and the computer's private network address. It is made again when
  the name or address changes, and 30 days before it ends.
- **The CA is name-constrained**: it can only vouch for `<computer>.local` (and names under it) and private
  IPv4 ranges (10/8, 172.16/12, 192.168/16, 169.254/16, 100.64/10). Never the bare `<computer>`: a constraint
  covers every name under it, so a computer called `dev` or `ae` would get a CA valid for `*.dev` or `*.ae`. Someone who copied its key still could not
  use it for any other website on the devices that trust it (tested against rustls/webpki; browsers and
  operating systems enforce name constraints too). Renaming the computer makes a new CA, which devices
  trust again; remove the old one from them.
- **Trusting it.** On the computer itself: download it in the panel and follow the steps for macOS, Windows
  or Firefox. On every other device: scan the QR code in the panel or open `http://<LAN address>:<port + 1>/`.
  That plain http page (devices do not trust the CA yet) offers the certificate, its SHA-256 fingerprint and
  steps for iPhone and iPad, Android, macOS, Windows, Firefox (its own list) and Linux. **Compare the
  fingerprint with the one in the panel before trusting it**: the page itself travels unprotected. It holds
  nothing secret. Fiscenvo does not add the CA to trust stores itself: every system asks its own
  confirmation, Linux needs root, and a web request should not change what a computer trusts.
- **Passkeys** work at `https://<computer>.local:<port>` on devices that trust the CA and find `.local` names
  (relying party `<computer>.local`), not at the IP address (an IP address cannot hold passkeys). Where they do
  not work, the password and authenticator app do (MFA is mandatory anyway). This is the expected behaviour of
  Chrome, Safari and Firefox; it has not yet been tried on real devices.
- The system may ask whether Fiscenvo may accept connections: allow private networks only.
- Limits: one network address (the one the system uses towards the internet; a VPN can change it), and
  devices that cannot find `.local` names use the IP address. At most 64 TLS handshakes run at once (each
  within 10 seconds); further connections wait in the system's queue, so a device flooding the port with idle
  connections cannot use up Fiscenvo's file handles (256 by default on macOS), which the database needs too.
- Before network access is on, only the install's first account gets the CA (`GET /api/local/ca.crt`): it
  names the computer. The certificate page needs the port above
  Fiscenvo's to be free; otherwise download the certificate in the panel.

### Backups in local mode

The data folder is the whole install, and backing it up is the user's job:

1. **The data folder.** Stop Fiscenvo, then copy the whole folder, including `config.json` (without it the
   database cannot be opened) and `lan/`. Keep the copy on another disk, encrypted: it holds the instance
   keys and the database (business data in it is encrypted with company keys, metadata is not). To restore,
   stop Fiscenvo and put the folder back.
2. **The in-app backup** of each company (Settings → Import / Export): portable to any Fiscenvo of the
   same or a newer version, including a server or another operating system (the database folder itself only works on the same system and
   processor type).
3. **The recovery key** of each company, on paper ([below](#recovery-key-custody)).

The panel shows the data folder's path to the install's owner with this reminder.

**Upgrades.** Copy the data folder first (above): an older program does not start on data that a newer one has upgraded,
so the copy is the only way back. Then replace the program file and start it; the migrations run at start-up. A new PostgreSQL minor
version replaces the old one in `postgresql/`. PostgreSQL stays on major version 18: a move to a new major version needs
`pg_upgrade` and will be announced with its own steps.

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
