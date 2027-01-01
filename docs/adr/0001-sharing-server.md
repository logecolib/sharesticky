# ADR 0001: The sharing server

- **Status:** Proposed. The product choices under *Open decisions* need an owner's answer.
- **Date:** 2027-01-01 (revised the same day: VPS + Rust instead of Workers)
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

1. The server issues a nonce (`POST /v1/devices/challenge`). It's single use,
   valid for 5 minutes, and bound to the account that asked.
2. The app signs the UTF-8 text `sharesticky-device-v1\n<account_id>\n<nonce>`
   with the device's Ed25519 iroh key. The account id is the lowercase
   hyphenated UUID. The app already holds the seed, so this needs no sidecar
   round trip.
3. The app sends `POST /v1/devices {endpoint_id, name, nonce, signature}`. The
   endpoint id is iroh's 64-hex public key, and the signature is 128 hex
   characters. The server verifies the signature against the endpoint id,
   which *is* the public key, and records `(account, endpoint_id)`. Any
   answer, right or wrong, uses up the challenge.
4. An endpoint belongs to at most one account. Linking it from another account
   is refused until the first account removes it.

The server never sees a private key. A peer that connects over iroh is already
authenticated as that endpoint id by QUIC/TLS. Checking that id against the
server's device list closes the loop: who may sync a note becomes "the devices of
its member accounts". The share code stops being a capability, and the code path
is retired once invitations ship.

Removing a device revokes it. Peers stop accepting it when they next refresh
membership, which they do at startup, on reconnect, and when the server says
something changed.

### 3. Hosting: one VPS behind Cloudflare's free tier, built to grow

The sharing server is light: desktops check in periodically, the records are small,
and note content never passes through it. The component that needs bandwidth is
the **iroh relay**. When two desks can't connect directly (corporate firewalls are
common between coworkers), their encrypted traffic goes through a relay. Today
the app uses n0's public relays, which are for development and rate-limited. We
run our own, so a VPS is the right home for the server.

| Piece | Where |
| --- | --- |
| DNS, TLS, CDN, DDoS protection | Cloudflare free plan |
| Website | Cloudflare Pages (free), or static files from the VPS |
| Bot check on sign-in requests | Cloudflare Turnstile (free) |
| Receiving mail (info@ and others) | Our own mail server (bogota1, Virtualmin), the domain's MX `mail.sharesticky.com` |
| Sending mail | SMTP2GO, on the root domain (decision 4) |
| API | Rust (axum + tokio) on the VPS, behind Caddy for TLS |
| Database | PostgreSQL on the VPS |
| iroh relay | `iroh-relay` on the same VPS to start, on its own subdomain with Cloudflare's proxy **off** (it carries its own traffic) |
| Backups | Nightly `pg_dump` to Cloudflare R2 (free tier) plus provider snapshots |

- **First deployment: a home server.** Until there are paying users, the
  server runs in an Ubuntu VM under Hyper-V on an always-on home machine with
  two fixed IPs from two ISPs.
  - The API is published through a Cloudflare Tunnel, which opens no inbound
    port and hides the home IPs.
  - The relay is exposed directly on both IPs (`relay1.`, `relay2.`), and the
    app is given both, so either ISP can fail.
  - The VM sits on its own network segment, with automatic start and a UPS, and
    backups go off-site nightly.
  - The same setup script builds a VPS later, so moving means: run the script,
    restore the latest backup, and repoint DNS.
  - We move before outside users depend on it, or when relay traffic strains the
    home upload.
- **Later provider:** Hetzner or Vultr; see *Open decisions*. Start with 2 vCPU / 4 GB
  on shared CPU. This workload needs reliability, bandwidth and backups, not
  fast cores.
- **Deployment:** the API ships as one static Rust binary run by systemd, or in
  containers.
- **Path to scale, none of it a rewrite:**
  1. A bigger VPS.
  2. Managed Postgres, with two or more API instances behind a load balancer.
     The API keeps all its state in Postgres.
  3. Relays in more regions, near users. The app is told which relays to use.
- The app polls for changes at startup, on reconnect, on explicit refresh, and
  on a slow timer. Push waits until polling is measured to be too slow.
- Yjs updates never touch this API.

**Why Rust:** one language across the app, the sidecar and the server. The
device-signature check (decision 2) uses the same Ed25519 types the app already
has, and shared request/response types can live in a small crate both sides use.

### 4. Email: send through a transactional provider; never self-host sending

Sign-in only works if the code lands in the inbox. A new VPS address has no
sending reputation, and Gmail and Outlook are strict with unknown senders. Some
providers also block outbound mail on new accounts until support unblocks it.
Sending therefore goes through a transactional provider, under our own domain.

- **Provider: SMTP2GO**, decided 2027-01-01 and set up on its free plan: about
  200 emails a day and 1,000 a month. The quota is shared with the
  info@sharesticky.com mailbox, which sends through SMTP2GO too.
  - Moving to a paid plan, or to another provider, changes only the adapter.
  - Watch usage once invitations go out.
- **Domain:** sending is on the **root domain**, and `sharesticky.com` is verified
  in SMTP2GO, with SPF, DKIM and DMARC passing. The app sends from
  `ShareSticky <noreply@sharesticky.com>`.
  - `mail.sharesticky.com` is our receiving mail server, not a sending subdomain.
  - Changes to MX, SPF, DKIM or DMARC are made deliberately, outside app work.
- **Adapter:** the server sends through an `EmailSender` trait.
  - The adapter is SMTP2GO's HTTP API, with the key in the
    `X-Smtp2go-Api-Key` header.
  - A 200 that reports failed recipients counts as a failure.
  - The key and email bodies are never logged.
  - Tests use a fake, and a local stand-in for SMTP2GO.
- **Receiving** is our own mail server (bogota1), which hosts
  info@sharesticky.com. We don't use Cloudflare Email Routing.
- **The server VMs' own system mail** (cron, alerts, unattended upgrades) goes
  through SMTP2GO's SMTP relay via msmtp, with its own SMTP user. No local mail
  server runs on those VMs.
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

- The server is a Rust crate in `server/`, separate from the app. Like the
  sidecar, it has its own `Cargo.lock` and none of the Windows dependencies.
  Types both sides need go in a small shared crate.
- **Test first.** Behaviour is named in plain language, as in the app.
  Handlers are tested through the HTTP layer against a real Postgres: `sqlx::test`
  gives each test a fresh database with migrations applied. Email is a fake
  `EmailSender`, and the clock is injected so expiry rules are testable.
- A new CI job, **Server (tests + coverage)**, runs on `ubuntu-latest` with a
  Postgres service container. It runs `cargo test`, `clippy -D warnings`, and
  `cargo llvm-cov` with a **90% line gate** from the first commit. The app's
  gate stays at 65%.
- Migrations are plain SQL files (`sqlx migrate`), applied in tests the same way
  as in production.
- Secrets (email API key, token pepper, database URL) live in the server's
  environment, never in the repo.

## Consequences

- **Costs:** a VPS to run and keep patched, backups to check, and a sign-in to build and keep secure. The parts
  that need care are code guessing, enumeration and token theft. The rules above
  are the minimum; the server's first PR includes tests for each one.
- **Gains:** sharing by email as the product needs, per-device authorization that
  doesn't depend on anyone keeping a code secret, and a clean place to hang
  invitations, blocks and revocation.
- **Unchanged:** note content still never leaves the participants' devices, and
  personal use stays fully offline and accountless.

## Open decisions (owner)

1. **VPS provider: Hetzner or Vultr.**
   - Hetzner is usually cheaper. It raised cloud prices in 2026, and some of its
     cheapest plans were listed as unavailable late in the year.
   - Vultr has more regions, which helps place relays near users.
   - Either works; compare current plans for 2 vCPU / 4 GB.
2. ~~Email provider~~: decided, SMTP2GO (decision 4).
3. **Hostnames:** the domain is `sharesticky.com`. Still open are the API and
   relay hostnames (for example `api.` and `relay1.`/`relay2.`).
4. **Retention periods** above. They're defaults; nothing depends on the exact
   numbers.
5. **In-house email codes vs a managed sign-in provider.** This record
   recommends in-house; a managed provider would change decision 1 only.
