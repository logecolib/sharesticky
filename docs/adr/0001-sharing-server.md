# ADR 0001: The sharing server

- **Status:** Proposed. The product choices under *Open decisions* need an owner's answer.
- **Date:** 2027-01-01
- **Context issue:** #45. This comes before step 4 of [the sharing plan](../sharing-plan.md).

## Context

Sharing targets a destination email rather than a pasted code (decided 2026-12-24).
That needs accounts and a small server. The server handles **sharing and permissions
only**: who is who, which devices belong to them, who may sync which note, and
invitations. Note content keeps moving peer-to-peer over the iroh sidecar, and
personal notes never need an account.

Pieces already in place that this builds on:

- **Identity.** Each device has a long-lived iroh identity: an Ed25519 key whose
  public half is its endpoint id. The seed lives in the OS keychain.
- **Routing.** Notes are routed per member in Rust (`sync::routing`), and the
  sync hub keeps shared notes current with no window open (`sync::hub`).
- **Local membership.** Membership is saved locally (`note_members`) and restored
  at startup. Today it comes from the share code; after this work the server is
  the source of truth and the local table is its cache.

## Decisions

### 1. Sign-in: email one-time codes, built in-house

An account is an email address you have proven you can read. Signing in:

1. The app sends the email address. The server emails a 6-digit code and always
   answers the same way, whether or not the address has an account.
2. The user types the code into the app. The server checks it and returns a
   session token. The app stores the token in the OS keychain, as it does the
   database key.

**Why a code rather than a link.** This is a desktop app. A magic link opens a
browser, which then has to hand control back to the app. That needs a custom URL
scheme and is fragile, and a link opened on a phone can't sign in the PC at all.
A code works anywhere.

**Why in-house rather than a managed provider.** We already have to send
transactional email (invitations), and an email-only login has no passwords,
social logins or MFA to manage. What's left is small: generate, hash, expire and
rate-limit codes, and issue tokens. A managed provider would add a vendor, a
per-user cost and a second account identity to keep in step with ours, to solve a
problem we don't have. We'd revisit this if passwords, SSO or enterprise login
ever become requirements.

**Rules:**

- Codes are 6 digits, valid for 10 minutes, and single use.
- Only a hash of each code is stored.
- 5 wrong tries end that code.
- Requests are rate-limited per email address and per IP address.
- A session token is 256 random bits, stored hashed. It lasts 90 days since last
  use, and the user can revoke it from the app.

**Account recovery** is simply signing in again, since the email is the
credential. If the user loses access to the mailbox, they lose the account.
That's stated plainly; their notes are unaffected, because notes live on their
devices.

**Changing email** means proving the new address with a code. Invitations sent to
the old address are cancelled (the plan's rule: never hand trust to the next
holder of an address).

### 2. Devices prove their iroh identity to an account

A session says who the *person* is. Routing needs to know which *devices* are
theirs, because sync runs device to device. A device is added to the account by
signing a challenge:

1. The server issues a nonce.
2. The app signs `"sharesticky-device-v1" ‖ account_id ‖ nonce` with the device's
   Ed25519 iroh key. The app already holds the seed, so this needs no sidecar
   round trip.
3. The server verifies the signature against the endpoint id, which *is* the
   public key, and records `(account, endpoint_id)`.

The server never sees a private key. A peer that connects over iroh is already
authenticated as that endpoint id by QUIC/TLS. Checking that id against the
server's device list closes the loop: who may sync a note becomes "the devices of
its member accounts". The share code stops being a capability, and the code path
is retired once invitations ship.

Removing a device revokes it. Peers stop accepting it when they next refresh
membership, which they do at startup, on reconnect, and when the server says
something changed.

### 3. Hosting: Cloudflare Workers + D1, as the plan proposes

- The server is one TypeScript API on Workers, with D1 (SQLite) holding directory
  metadata. Nothing runs when idle, the data fits SQLite, and there's no server
  to patch.
- The app polls for changes at startup, on reconnect, on explicit refresh, and
  on a slow timer. Persistent push (Durable Objects / WebSockets) waits until we
  measure that polling is too slow.
- Yjs updates never touch this API.
- **Cost:** at this scale (a handful of users) it should fit inside the free or
  entry tiers of Workers, D1 and the email provider. Confirm current pricing
  before launch and measure cost per active device, as the plan requires.

### 4. Email: one sending provider behind a small interface

Sign-in codes and invitations go through an `EmailSender` interface. The provider
is an open decision, below. The server's tests use a fake sender that records
messages.

- **Sign-in email** carries the code and nothing else.
- **Invitation email** carries the sender's display name and email, and an
  install or open link.
- **No email ever carries note text, previews or desktop ids.**

### 5. What the server stores, and what it never stores

| Record | Fields (minimum) |
| --- | --- |
| Account | id, current verified email, display name, created |
| Email history | account id, past address (hashed), changed at |
| Session | token hash, account id, device id (optional), last used, revoked |
| Device | account id, iroh endpoint id, name, added, revoked |
| Contact rule | recipient account, sender account, ask / always accept / block |
| Shared note | sticky id, owner account, membership revision |
| Membership | sticky id, account id, role, added, removed |
| Invitation | id, sticky id, sender, recipient email or account, status, expiry, retry key |
| Email outbox | message id, kind, recipient, attempts, status |

**Never stored:**

- note text, titles, previews or Yjs state;
- Windows desktop ids, window geometry or colours;
- device private keys;
- personal (unshared) notes in any form;
- IP addresses beyond short-lived rate-limit counters.

### 6. Retention

| Data | Kept for |
| --- | --- |
| Sign-in codes | until used or 10 minutes |
| Sessions | 90 days since last use, or until revoked |
| Invitations | expire after 14 days; deleted 30 days after any final state |
| Email outbox | deleted 30 days after sending |
| Email history | 90 days, then deleted (long enough to cancel old-address invitations and investigate takeover) |
| Removed memberships and revoked devices | 30 days, then deleted |
| Deleted account | everything removed within 30 days |

A scheduled Worker (Cron Trigger) does the deleting, and the cleanup has its own tests.

### 7. Tests and coverage from the first commit

- The code lives in `server/` with its own `package.json`, tested with Vitest on
  Cloudflare's Workers pool. Tests run inside the real Workers runtime, against a
  local D1, with the email sender faked.
- Code follows the app's rule: test first, behaviour named in plain language,
  one assertion per idea.
- A new CI job, **Server (tests + coverage)**, runs on every PR and gates line
  coverage at **90%**. It starts high because everything is new. The app's Rust
  gate stays at 65%.
- Migrations are plain SQL files, applied in tests the same way as in production.
- Secrets (email API key, token pepper) live in Worker secrets, never in the repo.

## Consequences

- **Costs:** a server to run, and a sign-in to build and keep secure. The parts
  that need care are code guessing, enumeration and token theft. The rules above
  are the minimum; the server's first PR includes tests for each one.
- **Gains:** sharing by email as the product needs, per-device authorization that
  doesn't depend on anyone keeping a code secret, and a clean place to hang
  invitations, blocks and revocation.
- **Unchanged:** note content still never leaves the participants' devices, and
  personal use stays fully offline and accountless.

## Open decisions (owner)

1. **Email provider.**
   - Recommended: **Resend** or **Postmark**. They're quick to set up and known
     for good delivery of transactional mail.
   - **Amazon SES** is cheapest at volume, but needs an AWS account and some
     sandbox paperwork.
   - This changes only the `EmailSender` adapter.
2. **Cloudflare account and domain.** Whose account the Worker and D1 live in,
   and the sending domain (for example `mail.<your domain>`). It needs SPF/DKIM
   records.
3. **Retention periods** above. They're defaults and could be shorter; nothing
   depends on the exact numbers.
4. **In-house email codes vs a managed sign-in provider.** This record recommends
   in-house. Choosing managed (e.g. Clerk, Auth0, Supabase Auth) changes decision
   1 only.
