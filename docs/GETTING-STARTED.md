# Getting started

Two ways to run Fiscenvo: the desktop download on your own computer, or Docker Compose on a server. Then the
company wizard, and for a server the steps to put it in production.

- [Download and run](#download-and-run): Windows, macOS or Linux, no Docker
- [Docker Compose](#docker-compose): a server or a computer with Docker, or [build from source](#build-from-source)
- [First setup](#first-setup): the company wizard and its services
- [Deployment](#deployment): HTTPS, the reverse proxy, hosting and backups
- [Configuration](#configuration): the server's environment variables

## Download and run

Fiscenvo runs on your own computer without Docker or a server: download the file for your system
from the [releases](https://github.com/pwn-all/Fiscenvo/releases) (Windows 10 or 11, macOS 15 or later on Apple silicon or
Intel, Linux x86_64 or ARM64; [what each needs](RELEASES.md#downloads)), unpack it and double-click `fiscenvo`. It brings
its own PostgreSQL and opens in your browser at `http://localhost:<port>`; close the window or press Ctrl+C to stop it. The
current release, `1.1.2-beta`, is a beta.

- The programs are not code-signed by Apple or Microsoft yet: on macOS choose **Open Anyway** in System
  Settings → Privacy & Security, on Windows **More info → Run anyway**. Check the download against the signed
  checksums first ([how](RELEASES.md#downloads)).
- Only this computer can open it, until you choose otherwise in Settings → Preferences → **Who can open
  Fiscenvo**: other devices on your network (https with the install's own certificate) or the internet at your
  own domain (behind your https tunnel or proxy).
- Your data stays in your user's app-data folder. **Backups are yours to make**: copy that folder while
  Fiscenvo is stopped and download a backup of each company (Settings → Import / Export)
  ([details](OPERATIONS.md#local-mode)).

## Docker Compose

Requires Docker with Compose.

```bash
mkdir fiscenvo && cd fiscenvo && curl -fsSLO https://raw.githubusercontent.com/pwn-all/Fiscenvo/main/docker-compose.yml
echo "POSTGRES_PASSWORD=$(openssl rand -hex 24)" > .env
docker compose up -d
```

This pulls PostgreSQL 18 and `ghcr.io/pwn-all/fiscenvo:latest`, the signed release image for linux/amd64 and
linux/arm64 ([check its signature](RELEASES.md#the-container-image)). The image is published from release
v1.0.1-beta on; before that, [build from source](#build-from-source). Then open **http://localhost:8080**, create
your account and follow the company wizard.

> [!WARNING]
> At the end of the wizard you get a **recovery key**. Store it offline. Company data is encrypted
> with keys that only members hold. If every owner loses their password **and** the recovery key,
> the data cannot be recovered by anyone, including the server operator.

- The app listens on `127.0.0.1:8080` only; the database is reachable from the app container only.
- `.env` holds the database password (keep it; the database volume needs it) and any variable of
  [Configuration](#configuration) but `DATABASE_URL`, `BIND_ADDR` and `WEB_DIR`, which `docker-compose.yml` and the image
  set; [`.env.example`](../.env.example) lists them with comments.
- Stop with `docker compose down`; the data stays in the `pgdata` volume.
- `latest` moves to each new release ([how to update](#update-and-go-back)). To stay on one, set
  `FISCENVO_IMAGE=ghcr.io/pwn-all/fiscenvo:1.1.2-beta` (or its `@sha256:` digest) in `.env`; a release image loaded with
  `docker load` works the same way ([RELEASES.md](RELEASES.md)).

### Update and go back

Read the notes of the [release](https://github.com/pwn-all/Fiscenvo/releases) first: they say what to do before and after.
The new version upgrades the database when it starts, and an older one does not start on it after that. So make a dump
before every update, and keep `.env` with it:

```bash
docker compose stop app
docker compose exec -T db pg_dump -U fiscenvo -Fc fiscenvo > before.dump &&
  docker compose exec -T db pg_restore -f /dev/null < before.dump && echo "The dump is good"
```

Update only when it says that the dump is good. Changes of your own belong in a `docker-compose.override.yml`, which
Compose reads too: the first line here replaces `docker-compose.yml`. If `.env` names a version in `FISCENVO_IMAGE`, change
it before the `pull`.

```bash
curl -fsSLO https://raw.githubusercontent.com/pwn-all/Fiscenvo/main/docker-compose.yml
docker compose pull
docker compose up -d
```

To go back, restore the dump into an **empty** database; what was entered after it is lost. Restored over the upgraded
database, it leaves one that the old version does not start on or that the next update stops at.

```bash
docker compose stop app
docker compose exec -T db pg_restore -f /dev/null < before.dump &&
  docker compose exec -T db dropdb -U fiscenvo fiscenvo &&
  docker compose exec -T db createdb -U fiscenvo fiscenvo &&
  docker compose exec -T db pg_restore -U fiscenvo -d fiscenvo -e < before.dump && echo "The dump is restored"
```

Then set the version you had in `.env`, for example `FISCENVO_IMAGE=ghcr.io/pwn-all/fiscenvo:1.0.1-beta`, and run
`docker compose up -d`.

### Build from source

Requires Docker with Compose and Git. The result is a community build ([RELEASES.md](RELEASES.md)).

```bash
git clone https://github.com/pwn-all/Fiscenvo.git && cd Fiscenvo
echo "POSTGRES_PASSWORD=$(openssl rand -hex 24)" > .env
docker compose up -d --build
```

The first run builds the web app and the server from source; give Docker at least 14 GB of memory: the compiler takes
12.2 GB at its peak (measured on 29 December 2026). Version 1.0.1-beta took 18 minutes from an empty build cache on 3 CPU
cores. The image is about 290 MB. To update, make the dump as [above](#update-and-go-back), then `git pull` and
`docker compose up -d --build`.

## First setup

After the recovery key, the wizard's last step, **Set up services**, lists what a company can connect:
email (SMTP), the e-invoicing provider (ASP), corrections by adjusting entries only, the AI assistant, online
payments (Stripe or a payment plugin), phone calls (Twilio), messenger bots, the bank, exchange rates, moving from
another accounting app, importing customers, UAE PASS signatures and team invites. Set each one up right there or skip it. Skipped and unfinished steps stay in the
notification bell under **Finish setting up** until you hide it, and every service stays in Settings.
Only owners and admins see this checklist.

What each service needs, and what stays on the server, is in
[OPERATIONS.md](OPERATIONS.md#set-in-the-panel-vs-set-on-the-server).

## Deployment

1. Put a TLS reverse proxy in front (Caddy, nginx, Traefik). WebCrypto and `Secure` cookies require
   HTTPS everywhere except `localhost`. Caddy example:
   ```
   books.example.ae {
       reverse_proxy 127.0.0.1:8080
   }
   ```
2. Set `PUBLIC_URL` to your https address (unset, it is `http://localhost:8080`, and links in emails point there)
   and `TRUST_PROXY=true`, and keep `COOKIE_SECURE=true`. In this mode the server refuses to start on a plaintext link
   to another machine: `PUBLIC_URL` must be https, and PostgreSQL must use TLS (`sslmode=require` or `verify-full`)
   unless it runs on the same machine. Docker Compose sets up the TLS to PostgreSQL for you.
3. Host the server, the database and the backups in a UAE region, and encrypt their disks at rest (LUKS
   or the cloud provider's KMS). Business data is encrypted with company keys, but users' emails and
   names, document numbers, statuses and dates are plaintext metadata. To keep processing in the UAE
   too, set `DATA_RESIDENCY=ae` ([details](SECURITY-MODEL.md#data-residency)).
4. Back up the database: a [dump](#update-and-go-back), or continuous archiving
   ([OPERATIONS.md](OPERATIONS.md#backups-and-point-in-time-recovery)). A copy of the volume is good only while the
   database is stopped. Backups contain only ciphertext for business data.
5. For high availability, run two or more instances behind the proxy. Rate limits, replay protection and
   background jobs are shared through PostgreSQL. Topology, backups with point-in-time recovery, restore
   drills and monitoring are in [OPERATIONS.md](OPERATIONS.md).

## Configuration

Owners and admins set each company's own Twilio account and calling rules, Telegram and WhatsApp bots,
migration OAuth apps and bank bridge in **Settings → Services**; the variables below marked *default* are
the instance-wide fallback for companies that set nothing. Keys, transport, residency and trust policy
stay on the server ([why](OPERATIONS.md#set-in-the-panel-vs-set-on-the-server)).

| Variable | Default | Description |
| -------- | ------- | ----------- |
| `DATABASE_URL` | – (required) | PostgreSQL connection string. Migrations run at start-up. In production it must use TLS (`?sslmode=require` or `verify-full`) unless PostgreSQL is on this machine. |
| `BIND_ADDR` | `0.0.0.0:8080` | Listen address. |
| `WEB_DIR` | `../web/build` | Built PWA served at `/`. |
| `COOKIE_SECURE` | `true` | `Secure` + `__Host-` session cookie. Disable only for plain-http development. |
| `TRUST_PROXY` | `false` | Take the client IP from the last `X-Forwarded-For` hop. |
| `SESSION_IP_BINDING` | `subnet` | `strict` (same IP), `subnet` (same /24 or /48) or `off`. |
| `SESSION_TTL_HOURS` | `12` | Absolute session lifetime. |
| `SESSION_IDLE_MINUTES` | `60` | Idle timeout. |
| `ARGON2_MEMORY_KIB` / `ARGON2_ITERATIONS` / `ARGON2_PARALLELISM` | `65536` / `3` / `1` | Argon2id cost for new passwords. |
| `ALLOW_INSECURE_ASP` | `false` | Allow `http://` and private-network ASP endpoints (development only). |
| `PUBLIC_URL` | `http://localhost:8080` | Base URL used in email links. |
| `SMTP_URL` | – (email off) | `smtp://user:pass@host:587?tls=required` or `smtps://…:465`. Enables invitations, password reset and reminders by email. In production a plaintext URL to a network host stops the server at start-up (a loopback relay is allowed). Companies can also set their own server in the app. |
| `ALLOW_PRIVATE_SMTP` | `false` | Allow company SMTP servers on private networks (on-premises mail servers). |
| `ALLOW_INSECURE_SMTP` | `false` | Allow plaintext company SMTP to loopback addresses (development and tests only). |
| `MAIL_FROM` | `Fiscenvo <no-reply@localhost>` | Sender address. |
| `AI_ANTHROPIC_URL` / `AI_OPENAI_URL` / `AI_XAI_URL` / `AI_GOOGLE_URL` / `AI_QWEN_URL` / `AI_DEEPSEEK_URL` | official APIs | Override only for an API gateway, or for Qwen set the region where the key was created (`https://<region>.maas.qwencloudapi.com/compatible-mode`); API keys are configured per company in the app. |
| `STRIPE_API_URL` | `https://api.stripe.com` | Override only for testing; the Stripe key is configured per company in the app. |
| `DATA_RESIDENCY` | `off` | `ae`: company data is only sent to the hosts in `RESIDENCY_ALLOWED_HOSTS`; other providers are blocked and switched off in the app. |
| `RESIDENCY_ALLOWED_HOSTS` | – | Comma-separated in-country host names, e.g. an AI gateway, your ASP and your SMTP server. |
| `TELEGRAM_BOT_TOKEN` / `TELEGRAM_BOT_USERNAME` / `TELEGRAM_WEBHOOK_SECRET` | – (off) | Default: a Telegram bot for the assistant ([setup](MESSENGERS.md#telegram)); companies can add their own. |
| `WHATSAPP_ACCESS_TOKEN` / `WHATSAPP_PHONE_NUMBER_ID` / `WHATSAPP_APP_SECRET` / `WHATSAPP_VERIFY_TOKEN` / `WHATSAPP_NUMBER` | – (off) | Default: a WhatsApp Cloud API number for the assistant ([setup](MESSENGERS.md#whatsapp-meta-whatsapp-cloud-api)); companies can add their own. |
| `MESSENGER_KEY` | – | 32 bytes in hex (`openssl rand -hex 32`), required with Telegram or WhatsApp, the operator's or a company's own: encrypts linked chats' secrets and companies' bot credentials. Keep it in a secret store. |
| `WEBHOOK_KEY` / `ALLOW_PRIVATE_WEBHOOKS` | – (off) / `false` | 32 bytes in hex that encrypt webhook signing secrets and addresses; allow http and private addresses for a local n8n ([details](WEBHOOKS.md)). |
| `ZOHO_CLIENT_ID` / `ZOHO_CLIENT_SECRET`, `QBO_CLIENT_ID` / `QBO_CLIENT_SECRET`, `XERO_CLIENT_ID` / `XERO_CLIENT_SECRET` | – (off) | Default OAuth apps for moving from those apps; redirect URI `${PUBLIC_URL}/migrate/callback` ([details](MIGRATION.md)); companies can register their own. |
| `AGENT_KEY` | – (off) | 32 bytes in hex for the autonomous assistant of AI campaigns ([trade-off](OUTREACH.md)). |
| `PLUGINS` / `PLUGIN_TRUSTED_KEYS` / `PLUGIN_REVOKED` / `PLUGIN_KEY` | `any` / – / – / – (no background work) | Which plugins may install (`off`, `verified`, `any`), extra trusted publisher keys, revoked keys or packages, and 32 bytes in hex for plugins' background work ([details](PLUGINS.md#configuration)). |
| `TWILIO_ACCOUNT_SID` / `TWILIO_AUTH_TOKEN` / `TWILIO_FROM_NUMBER` | – (off) | Default Twilio account for phone calls by the AI (several caller numbers comma-separated); `CALL_HOURS` (default `9-18`, UAE time) and `CALL_MAX_MINUTES` (default `10`, also the cap on this account) limit them ([details](CALLS.md)). Companies can set their own account and rules. |
| `BANK_BRIDGE_URL` / `BANK_BRIDGE_TOKEN` | – (off) | Default bank bridge for live bank feeds ([protocol](BANK-CONNECTORS.md)); companies can set their own. |
| `FX_PROVIDER` / `FX_API_KEY` | `cbuae` / – | Default exchange-rate provider for conversions outside VAT (`cbuae`, `ecb`, `openexchangerates`, `exchangerate_api`, `fixer`, `currencylayer`) and the key of a keyed one ([details](FX-RATES.md)); tax documents always use the Central Bank of the UAE. Companies can choose their own. |
| `RUST_LOG` | `info` | Log filter. |
| `LOG_FORMAT` | text | `json`: one JSON object per line for a SIEM; security events use the `security` target. |
