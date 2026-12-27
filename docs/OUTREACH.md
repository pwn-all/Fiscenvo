# AI outreach (CRM → Campaigns)

A campaign gives the assistant a goal and a sequence of emails and calls. It drafts each touch from
the books, sends it (or queues it for a person to approve), reads the replies from the company
mailbox, and moves the customer along: the deal stage, a CRM task, a line on the customer timeline.

## How it works

1. **Goal.** `collect_overdue`, `book_meeting`, `renew_contract`, `qualify_lead`, `re_engage`, or
   `custom` with the owner's own words (extra words can be added to any goal).
2. **Customers.** Picked by hand (customers, or deals through their customers), or by a filter applied
   when the campaign starts: customers with an issued invoice overdue by at least _N_ days.
3. **Sequence.** Up to 10 steps, each `email` or `call`, each waiting a number of days after the
   previous touch (e.g. email → call after 2 days → email after 5 days).
4. **Language and tone.** English, Arabic, or the customer's language; a tone and a signature.
5. **Limits.** Most touches per customer, email hours (UAE time), an end date.
6. **Mode.** `approve` (the default): every email and call waits in **Approvals**, where a person can
   edit, approve or skip it. `auto`: it goes out by itself, within the limits and the rules below.

Each customer in a campaign (a _target_) moves through
`pending → contacted → replied | outcome → done`:

| Outcome | Read from | What happens |
| ------- | --------- | ------------ |
| `paid` | a reply, or nothing left to pay when a collection step is due | Done; a task to confirm the payment (from a reply) |
| `promised` (with a date) | a reply | `outcome`: the sequence waits until the day after the promised date (7 days without one), then goes on if the invoice is still open; a task on that day |
| `meeting`, `interested` | a reply or a call | Done; the deal moves to the next open stage; a task (on the meeting date) |
| `not_interested` | a reply or a call | Done; the deal moves to lost; after a call, no more calls (TDRA) |
| `opt_out` | a reply ("unsubscribe", "stop", "إلغاء الاشتراك", …) | Done; the customer goes on the company's do-not-contact list |
| `wrong_contact` | a bounce, or a reply | Done; a task to find the right contact |
| `escalate_to_human` | a reply (complaint, dispute, legal matter) | Done; a task and an email to owners and admins |
| unclear | a reply the model cannot place | `replied`; a task to read it |

An automatic reply (out of office) changes nothing. Drafts written before a reply are skipped.

A call's outcome is read the same way: `promise_to_pay` → `promised`, `wrong_person` → `wrong_contact`,
`dispute` or `callback` → `escalate_to_human`, `paid`, `not_interested` and `opt_out` as they are,
`reached` without more → `replied` (a task to review the call). When nobody was reached (no answer,
busy, voicemail, failed) the sequence goes on as scheduled.

**Drafting.** The model gets only facts: the customer's name, their open invoices (number, dates,
amount due, overdue or not, and an online payment link when Stripe is set up — in a collection
campaign it is created for the invoice if needed and if the person who switched the assistant on has full sales
access; without any sales access there are no invoices), their last invoice date and today's date. Internal notes never reach it. It must
not invent anything. The AI disclosure and the opt-out line are appended by code, in English and
Arabic, to every email, whatever the model or a person wrote.

**Reading replies.** Every five minutes (or on **Check replies now**) the assistant reads new messages
from the company mailbox over IMAP, matches them to a campaign email by `In-Reply-To` / `References`
(bounces by the Message-ID quoted in the report), takes the text part (or the HTML without tags), cuts
the quoted thread, and classifies the rest with the model (outcome, a date, an amount, a one-line
summary). Opt-outs, bounces and auto-replies are recognised by rules first.
A reply is untrusted text: whatever it says, it can only change its own customer's state in the
campaign, move the linked deal (to the next open stage or to lost), or create a task. It never records
a payment or touches the books: "paid" creates a task for a person to confirm.

**Sending.** Through the company's SMTP server, or the instance server when the company has none.
Each email has its own `Message-ID` (`<outreach.<thread>.<random>@<sender domain>>`); a follow-up
carries `In-Reply-To` and `References` of the previous one, so it is one thread for the customer, and
`Reply-To` is the mailbox the assistant reads (when its login is an address; a `Reply-To` in the
company's SMTP settings wins).

**Scheduler.** A worker wakes every minute, passes over companies whose automatic work is paused after a restore
([BACKUP.md](BACKUP.md)), and takes one lease per company (`job_leases`, so one
instance works on a company at a time) and one per customer (an approval in progress goes first). An
approved message is claimed (`approved → sending`) before it goes out and is never sent twice: a crash
mid-send marks it sent, unconfirmed; the sent status and the move to the next step are one transaction.
Right before sending, the campaign must still be active and the assistant and AI on (otherwise the
message waits), and the draft must still fit: a changed email address or phone number, or a collection
email whose open invoices changed since drafting, skips the draft and the next round drafts it again
(`recipient_changed`, `balance_changed`); nothing left to pay ends the customer as `paid`, a deleted
customer ends it. Sending hours are checked at that moment, not when the round started. A step whose
draft waits in Approvals is never drafted twice (pausing and resuming included), and a draft of an
earlier step cannot be approved (`409 draft_outdated`). With the assistant off, **Check replies now**
still reads the mailbox but drafts and sends nothing, and approvals are refused (`409 agent_disabled`). So it does in a
restored company until its automatic work is resumed ([BACKUP.md](BACKUP.md)); a message a person approves there still goes. A transient failure puts it back and retries after 15, 30, 45 and
60 minutes; after the fifth failure the customer stops and owners and admins get an email
(`outreach.failed`).

**Calls** go through the calls module (`calls::place_call`, `calls::outcome`). Until it is installed
on the server, a call step is recorded as failed with **Calls are not configured on this server**
(`calls_not_configured`) and the sequence goes on with the next step.

## Compliance (UAE)

The rules are code, not instructions to the model. Defaults follow the UAE telemarketing regulation,
Cabinet Resolution No. 56 of 2024 (penalties: No. 57 of 2024, fines up to AED 150,000; in force since
27 August 2024):

| Rule | Enforced as |
| ---- | ----------- |
| Calls only between 9:00 and 18:00 | Calls wait for the window (UAE time); fixed, not configurable |
| No calls to numbers on the national Do Not Call Registry (DNCR) | The contact's `dncr` flag stops every call to them |
| Stop after a refusal | A call with `not_interested` or `opt_out` sets `call_rejected`: no more calls |
| An unanswered number: at most once a day and twice a week | Counted from the placed calls of the last 7 days |
| Record the call and say so at the start; say who is calling | Campaign calls ask the calls module to record (`record`), with the opening the call must use (AI assistant, company name, recording, a good time?); the call goes out with the brief the reviewer approved |
| Prior approval of the licensing authority; local numbers from licensed operators | The operator's and the company's responsibility when setting up calls |

Also, for every channel:

- the company's do-not-contact list (`do_not_contact`) and email opt-outs (`email_opt_out`) stop
  every touch, in every campaign;
- email hours (default 8:00–20:00, UAE time), the touch limit and the end date are per campaign;
- every email says it was prepared with an AI assistant and how to stop the emails;
- the audit log records `outreach.sent` (campaign, customer, channel — no content), approvals,
  settings changes and escalations.

Contact flags are per customer (`PUT /outreach/contacts/:customer`): `do_not_contact`, `dncr`,
`call_consent`, `email_opt_out`, `call_rejected`. Only the flags sent change, so an edit cannot undo an
opt-out that arrived meanwhile. An email opt-out or call refusal is saved together with its message,
the contact flags and the stopped campaign target. If processing is interrupted, the same message or
call can still be processed. Checking numbers against the DNCR itself is not
automated: set the flag from the registry.

Sources (secondary summaries of the resolutions; the official texts are published by the UAE Ministry
of Economy):
[ARM Law Firm](https://armlegal.ae/new-telemarketing-rules-and-regulations-in-the-uae/),
[BM Marketing](https://www.bmmarketing.ae/uae-telemarketing-rules/),
[Clodia](https://clodiahq.com/resources/uae-telemarketing-rules-ai-calls/),
[YuVerse](https://www.yuverse.ai/resources/posts/tdra-telemarketing-rules-uae),
[Lumaa](https://lumaa.ai/uae-ai-calling-compliance.html),
[Dubai Marketing](https://dubaimarketing.ai/telemarketing-rules-uae/).

Time zone: every contact is treated as being in the UAE (UTC+4, no daylight saving).

## The autonomous assistant (security model)

Company data is encrypted with a company key that only members hold ([SECURITY-MODEL.md](SECURITY-MODEL.md)).
Campaigns run while nobody is signed in, so the server needs its own way in, scoped and revocable —
the same model as the messenger assistant ([MESSENGERS.md](MESSENGERS.md)):

- **Opt-in.** An owner or admin switches the autonomous assistant on in Settings → Email server, with
  consent (who and when are recorded). AI must be on for the company; switching AI off switches it off.
- **Its own key.** Switching on creates an API token of kind `agent` with its own key pair; the company
  key is sealed to its public key. The token's secret is wrapped with a key derived (HKDF, per token)
  from the operator's `AGENT_KEY`, which never touches the database. The database alone opens nothing;
  `AGENT_KEY` alone opens nothing.
- **Re-checked every time.** Each round re-opens the context: the grant exists under the current
  `AGENT_KEY` (fingerprint), the person who switched it on is still a member, AI and the assistant are
  still on. The assistant acts with that person's role, capped at accountant, and access per area. The outreach
  routes need a view of sales: campaigns quote invoices and amounts due. Agent tokens are never
  accepted over HTTP (bearer tokens must be kind `api`), and the outreach routes take signed-in people
  only.
- **Switching off** deletes the token and its sealed key and rotates the company key, so a copy of the
  old secret plus an old database dump cannot read anything written later.
- **Replacing `AGENT_KEY`.** At start-up, grants wrapped under another key (or every grant, when none is
  set) are revoked, the assistant goes off, and the company key rotates the next time an owner or
  admin opens the company.
- **Alerts.** `agent.enabled`, `agent.disabled`, `outreach.failed` and `outreach.escalated` are emailed
  to owners and admins.

Campaigns, targets, messages (drafts, emails, replies) and the mailbox settings are sealed with the
company key (`outreach_campaigns.data`, `outreach_targets.data`, `outreach_messages.data`,
`companies.imap_enc`) and re-encrypted on key rotation.

## The mailbox

Settings → Email server → **Mailbox for replies** (owners and admins, signed-in only): IMAP host,
port, login, password (write-only, kept only for the same host and login), folder. TLS on port 993
only, with the certificate checked against the host name (Mozilla roots); the host must resolve to a
public address (`ALLOW_PRIVATE_SMTP` lifts this for development) and is subject to data residency.
Messages are read with `BODY.PEEK[]` (the first 2 MiB: headers and text come first, so a large
attachment cannot hold the reading up), so they stay unread for people; the last UID is remembered
(and restarts when the folder's `UIDVALIDITY` changes, or the account or folder is changed — replies
already handled are recognised by their Message-ID and count once). Saving the settings is pinned to
the current company key (`409 key_rotated` during a rotation).

## Setup

| Variable | Description |
| -------- | ----------- |
| `AGENT_KEY` | 64 hex characters (`openssl rand -hex 32`). Without it the assistant cannot be switched on and campaigns cannot start. Keep it outside the database backups; replacing it revokes every grant. |

## API

See [API.md](API.md#ai-outreach-session-only-no-api-token-reaches-these).
