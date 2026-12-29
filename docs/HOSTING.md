# Hosted service in the UAE

This guide is for the vendor's operations team. It describes how the vendor runs Fiscenvo as a hosted
service (software as a service) with the data stored and processed in the UAE, and which facts the FTA
application form for tax accounting software asks about the hosting. Together with the official
releases ([RELEASES.md](RELEASES.md)), the hosted service is the accredited product.

The procedures for high availability, backups, restore drills, monitoring and incidents are in
[OPERATIONS.md](OPERATIONS.md); this guide does not repeat them, it adds what the hosted service needs
on top. Values in `<angle brackets>` are the vendor's to fill in. Keep secrets in the provider's secret
store, never in files or in this repository.

## The rules

1. **Only official releases run.** Deploy the image of a signed release, verified as described in
   [RELEASES.md](RELEASES.md#verifying-a-release-users-and-auditors). Never build on a server and never
   patch a running instance. The app must show **Official build** in Settings → Preferences → About.
2. **Everything stays in the UAE:** application servers, PostgreSQL and its replica, backups, logs and
   the mail relay. Outbound calls are limited to in-country hosts with `DATA_RESIDENCY=ae`.
3. **Every change is recorded:** which release was deployed, when, by whom, and the image ID (see
   [Evidence](#evidence-for-the-fta-and-auditors)).

## Where to host

Choose a provider with a data centre in the UAE and state the location in the contract and on the FTA
form. Options, in alphabetical order (check that the services you need, such as managed PostgreSQL, key
management and object storage, are offered in the region you choose):

| Provider | UAE locations |
| -------- | ------------- |
| Alibaba Cloud | Middle East 1 (Dubai), `me-east-1` |
| Amazon Web Services | Middle East (UAE), `me-central-1` |
| Microsoft Azure | UAE North (Dubai); UAE Central (Abu Dhabi), mainly its paired region, access on request |
| Oracle Cloud Infrastructure | UAE East (Dubai), `me-dubai-1`; UAE Central (Abu Dhabi), `me-abudhabi-1` |
| Local cloud and colocation providers | for example Core42, du, e&, Equinix (Dubai), Khazna Data Centers, Moro Hub |

For backups, use a second location in the UAE: another region or zone of the same provider (for example
the two Azure or Oracle regions), or a second provider in the UAE.

## Architecture

The topology is the one in [OPERATIONS.md → High-availability topology](OPERATIONS.md#high-availability-topology):

- a TLS load balancer with the health check `GET /api/health` (`503` while the database does not answer);
- two or more application containers in different zones, from the release image, each with
  `net.ipv4.tcp_retries2=6` and at least 10 seconds between SIGTERM and the kill
  ([OPERATIONS.md → Limits of waiting](OPERATIONS.md#limits-of-waiting));
- PostgreSQL 18 (the version in `docker-compose.yml`), a primary and a streaming replica in another
  zone, reachable only from the application network, through one endpoint that follows the primary;
- an encrypted backup repository in a second UAE location;
- an in-country SMTP relay, and log storage or a SIEM in the UAE.

A small deployment can start on one virtual machine with `docker-compose.yml` (which already runs
PostgreSQL with TLS); it then has no redundancy and the RTO of a restore.

## The application image

1. Download the release, verify it ([RELEASES.md](RELEASES.md#verifying-a-release-users-and-auditors)),
   then `gunzip -c fiscenvo-v<version>-image.tar.gz | docker load`.
2. Push the image to a private registry in the same UAE region and deploy it by digest
   (`<registry>/fiscenvo@sha256:…`), so every instance runs the same bytes.
3. With Compose on one machine, set `FISCENVO_IMAGE=fiscenvo:v<version>` in `.env`; Compose then uses the
   loaded image instead of pulling one.

The image runs as a non-root user on a distroless base (no shell, no package manager) and listens on
port 8080. Upgrades: stop the old instances, note the point-in-time recovery position, then start the
new release image; the first new instance runs the database migrations. An older program does not start on a
database that a newer one has upgraded, and one still running is not guaranteed to work with it, so do not mix
versions, and roll back by restoring to the noted position.

## PostgreSQL

- **Encryption in transit:** TLS only. Use `sslmode=verify-full` with the provider's or your own CA
  (`DATABASE_URL=postgres://fiscenvo:<password>@<db host>/fiscenvo?sslmode=verify-full&sslrootcert=<ca file>`).
  In production the server refuses to start without TLS to a database on another machine.
- **Encryption at rest:** encrypted volumes or the managed service's storage encryption with a key in
  the provider's key management service in the same region. Business data is already encrypted with
  per-company keys; disk encryption also covers the metadata (emails, names, document numbers, dates).
- **Access:** no public endpoint; the application role owns only the application database; operators
  reach the database through a bastion with their own named accounts, and that access is logged.

## Backups kept in the UAE

Follow [OPERATIONS.md → Backups and point-in-time recovery](OPERATIONS.md#backups-and-point-in-time-recovery)
(pgBackRest or WAL-G with continuous WAL archiving, or the managed service's point-in-time recovery):

- the backup repository is in a second UAE location, encrypted, and not reachable from the internet;
- keep the full backups long enough to cover the restore window you promise customers; the tax
  records themselves stay in the live database for as long as the customer's account exists (the app
  purges drafts and never-booked records a user moved to the trash, after 30 days, rejected job applicants
  after the company's retention period and assistant chats after 90 days, never issued documents or the audit
  log), and customers export their data when they leave (Settings → Import / Export);
- run the restore drill every quarter and keep its record;
- the backups contain only ciphertext for business data; the company keys are held by the customers'
  members, never by the vendor (see [OPERATIONS.md → Recovery-key custody](OPERATIONS.md#recovery-key-custody)).

## Configuration

Set these on every instance (secrets from the secret store):

| Variable | Value for the hosted service |
| -------- | ---------------------------- |
| `PUBLIC_URL` | `https://<service domain>` |
| `COOKIE_SECURE` / `TRUST_PROXY` | `true` / `true` (behind the load balancer) |
| `DATABASE_URL` | as above, `sslmode=verify-full` |
| `SMTP_URL`, `MAIL_FROM` | the in-country relay, `smtps://…:465` or `smtp://…:587?tls=required` |
| `DATA_RESIDENCY` | `ae` |
| `RESIDENCY_ALLOWED_HOSTS` | the exact in-country host names the service may call: the mail relay, the ASP endpoints your customers use, an in-country AI gateway if you offer AI |
| `PLUGINS` | `verified` and no extra `PLUGIN_TRUSTED_KEYS`: only plugins signed by the vendor run |
| `LOG_FORMAT` | `json` |
| `DBSC` | `off` (the default): device-bound sessions stay off until verified with a real Chrome's refreshes ([SECURITY-MODEL.md → Session protection](SECURITY-MODEL.md#session-protection-cookie-theft)) |
| Messengers, phone calls, bank bridge, outreach | leave their variables empty unless their hosts are in the UAE and allowed |

With `DATA_RESIDENCY=ae`, every outbound call to a host that is not in `RESIDENCY_ALLOWED_HOSTS` fails
before a connection opens, and the app switches the blocked features off with an explanation
([SECURITY-MODEL.md → Data residency](SECURITY-MODEL.md#data-residency)). `GET /api/health` shows the
mode and which built-in services are allowed; check it after each deployment.

## Monitoring

Use [OPERATIONS.md → Monitoring and alerting](OPERATIONS.md#monitoring-and-alerting), with the logs
shipped to a SIEM in the UAE. In addition, the external health probe checks the build: alert when
`build.official` in `GET /api/health` is not `true`, or when `build.binary_sha256` differs from the
deployment record.

## Incidents

Follow [OPERATIONS.md → Incident response](OPERATIONS.md#incident-response). For the hosted service:

- the on-call engineer opens an incident record with the time, the affected customers and the actions;
- customers are told through `<status page or email>` within `<hours>` of a confirmed incident that
  affects their data or the service;
- personal data breaches are reported as the UAE Personal Data Protection Law requires; incidents that
  affect e-invoicing are reported to the ASP;
- a fix for the software is released through the release workflow and deployed like any release;
  there are no hot patches.

## Support

| Item | Vendor's answer |
| ---- | --------------- |
| Support channels | `<email, phone, in-app>`; security reports as in [SECURITY.md](../SECURITY.md) |
| Hours | `<24×7, or business hours in UAE time (UTC+4)>` |
| Languages | English and Arabic (`<share of Arabic speakers>`) |
| Team | `<in-house or outsourced, with the firm's name>` |
| Response targets | `<by severity>` |

## Upgrades and customer communication

- Each release has notes on its GitHub release page; the version and build show in the app.
- `<How customers are told before an upgrade, for example email to company owners a week before a
  release that changes tax logic, and the maintenance window.>`
- After an upgrade, check the new version and **Official build** in Settings → Preferences → About and
  in `GET /api/health`, and record the deployment.

## Answers for the FTA application form

| Form item | Answer |
| --------- | ------ |
| Name of the tax accounting software | Fiscenvo |
| Version number | The release in production, for example `v0.1.0` (Settings → Preferences → About) |
| Location of data centre(s) | `<provider>, <region>, <emirate>, UAE`; backups `<second location>, UAE` |
| Support centre(s), availability, Arabic speakers, in-house or outsourced | from [Support](#support) |
| Software for the FTA's test (SaaS) | A test company on the hosted service and an account with the accountant role, sent to the FTA through a secure channel |
| Backup and restore; archival | Yes: database backups with point-in-time recovery kept in the UAE and quarterly restore drills ([OPERATIONS.md](OPERATIONS.md)); per-company export and import in Settings → Import / Export |
| Processing logic restricted to the vendor | Yes: the hosted service runs only official signed releases; a modified copy is a community build, says so in the app, and cannot match the signed checksums ([RELEASES.md](RELEASES.md)) |
| Communications plan for version upgrades | [Upgrades and customer communication](#upgrades-and-customer-communication) |

## Evidence for the FTA and auditors

Keep, for as long as the tax records they relate to (at least 5 years for VAT, 7 years for Corporate
Tax):

- **Deployment record**, one line per deployment: date and time, release tag, the server program's line
  (`fiscenvo-v<version>-server-linux-x86_64`) of `SHA256SUMS`, image digest, who deployed, change reference.
- **Restore drill records** (OPERATIONS.md).
- **Monitoring and incident records.**
- **The provider's attestation of the data centre location** (contract or compliance report).
