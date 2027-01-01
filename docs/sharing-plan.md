# Sharesticky sharing plan

Design proposal against `main` at `cff17c8` (Phase 3b live sharing, plus the
portable test bundle). This plan describes the next changes. It does not claim
that the proposed directory or delivery service exists.

## Decision (2026-12-24)

Sharing targets a **destination email**, not a pasted code. That needs accounts
and a server, and the server is used **only for sharing and permissions**:
directory, invitations and membership. Note content keeps syncing peer-to-peer
over the existing iroh sidecar, and personal notes never need an account. The
bar is that sharing a sticky onto two coworkers' desktops is that simple. This
supersedes the brief's earlier "LAN first, then cloud relay" vision.

## Product decisions

People share one editable sticky across multiple desktops. All accepted participants
can edit it. Invite one or several people by email, including people who have never
installed Sharesticky. Personal editing works without an account or network.
Recipients control their own desktop. A sender cannot choose where a window appears,
bring it to the foreground, or reopen it by editing.

Keep the existing live editor. The first visible change should be better receipt
and placement, usable with today's codes before we deploy any backend.

## What to keep and what to change

| Existing path | Reuse | Change |
| --- | --- | --- |
| [StickyToolbar](../src/sticky/StickyToolbar.tsx) and [ManagerWindow](../src/manager/ManagerWindow.tsx) | Share action, Receive entry point, manager refresh and desktop list | Replace manual endpoint exchange with invitations. Keep codes for isolated regression testing during transition. The old ShareDialog is a placeholder. |
| [sticky-doc](../src/lib/sticky-doc.ts), [StickyWindow](../src/sticky/StickyWindow.tsx), [repo](../src-tauri/src/storage/repo.rs) | TipTap, Y.Doc, default fragment, lazy seeding, atomic save of opaque yjs_state, content projection and timestamp | Preserve existing documents and IDs. Avoid a second CRDT, server-side editor or content-only save path. |
| [sync-protocol](../src/lib/sync-protocol.ts) and [tests](../src/lib/sync-protocol.test.ts) | State-vector handshake, incremental updates, convergence and echo suppression | Trigger catch-up on authorized session establishment and reconnection. Test three independent peers. |
| [sharing commands](../src-tauri/src/commands/sharing.rs), [inbound events](../src-tauri/src/lib.rs), [bridge](../src/lib/tauri-bridge.ts) | Sticky materialization, note envelope and IPC | Return whether the row was created. Preserve authenticated peer identity through routing. Replace global broadcast with per-note authorization. |
| [Transport](../src-tauri/src/platform/transport.rs) and [sidecar](../net-sidecar/src/main.rs) | Per-peer sends, transport fakes, NDJSON, Iroh/QUIC, existing keychain-backed endpoint identity | Handle competing sessions and disconnect cleanup. Bind devices to verified accounts. |
| [Desktop policy](../src/lib/desktop-visibility.ts), [desktop commands](../src-tauri/src/commands/desktop.rs), [window commands](../src-tauri/src/commands/sticky.rs) | Desktop naming, assignment, movement, filtering, explicit travel and restoration | Separate receiving from deliberate activation. Verify physical placement before reporting success. |

## First slice — receive on this desktop, then offer Move

**Recommended default** — one click on Accept places the note on the recipient's
current virtual desktop. Show a short, prominent action in the received sticky
and a persistent way to move it from the manager. No mandatory extra dialog.

    Diego wants to share a sticky             diego@example.com
    Open on [This desktop · Work ▾]           [Decline] [Accept]
    □ Always accept from Diego                [Block]

    Shared by Diego · On Work                 [Move to…]

The optional picker uses the existing list of local desktop names and IDs.
“This desktop” resolves when the recipient accepts. A named choice stays fixed
even if the user changes desktops while the request is in flight. For trusted
automatic receipt use the desktop active at delivery, with the same Move action.
Never interrupt typing or switch the recipient's desktop. Do not show a sender
name as verified in the legacy code flow.

1. Extract the receive logic from ManagerWindow. Both the code path and accepted
   invitations enter the same local placement path. Use the existing sticky ID
   as the shared identifier. The local doc_id is generated independently.
2. Make first creation and initial local assignment one repository operation.
   Today accept_shared_sticky returns an existing row on repeat, but the manager
   then unconditionally retags it and open_sticky_window focuses an existing window.
   A duplicate, retry or second device notification must preserve the local
   assignment, pinning, visibility, geometry and document. A conflicting private
   row must never be converted to a shared note by ID alone.
3. For a new note, show without activation, wait for Windows registration and
   reuse moveStickyToDesktop for a named destination. openStickyWindow currently
   passes geometry and pinning only. Updating desktop_id alone cannot move a window.
   Reserve travel and focus for an explicit user action. Keep normal taskbar buttons.
4. **Move to…** replaces the assignment in one operation. Do not simulate toggling
   off the last desktop in StickyWindow, which currently deletes the sticky.
   Keep the existing multi-desktop and all-desktops controls available separately.
5. On failure, reconcile the stored assignment with the actual window location.
   If a desktop disappeared, tell the user and offer the current desktop. Reject
   GUID_NULL. If detection is unavailable, keep the note discoverable in the
   manager with a retry action. A failed window open must be recoverable without
   accepting again. Never lose the accepted document.
6. Desktop IDs, pinning, color, geometry and visibility stay local to each device.
   A second device makes its own first placement choice. Remote edits never
   override it. Closing a window currently tears down its sync engine. Test
   catch-up on reopen before promising background synchronization.

## Directory and invitation flow

1. **Share** opens an email field with recent recipients and multiple selections.
   Create one invitation per recipient, with independent retry and cancellation.
   Proposed initial policy gives the owner membership administration and all
   active participants editing rights.
2. **Send** records a pending invitation and queues delivery together. Deduplicate
   retries. Return the same acknowledgement whether the address is registered,
   blocked or new. Rate-limit by sender and destination. Avoid public account search.
3. **Notify** an existing account in the manager. An unregistered recipient gets
   an installation link and sender identification without note content. Opening
   the link never accepts an invite. Installing independently also works.
4. **Verify** the recipient's current email before exposing pending requests.
   Bind an invitation for an existing account to its immutable ID. Invalidate
   outstanding old-address invitations on email change. Never transfer memberships
   or trust to a later holder of an address.
5. **Decide** with Accept, Decline or Block. Always accept is opt-in, directional
   and revocable. Check expiry, cancellation, block status and sender authority
   again when accepting. Atomically create one membership and mark the invite
   accepted. A retry returns the same result. Only acceptance authorizes sync.
6. **Deliver** through the existing local receive path. If no authorized source
   is reachable, show “Accepted · waiting for content” in the manager. Avoid
   creating an editable blank replacement for an undelivered document.
7. **Recover** pending invitations and membership changes at startup and reconnect.
   Notifications only signal that state changed. Expiry, decline and cancellation
   end a pending request. Removing an accepted member is a separate operation.

### Minimum server records

| Record | Responsibility |
| --- | --- |
| Account and private email history | Stable account ID, verified current address and changes |
| Device | Account, proven endpoint identity and revocation state |
| Contact rule | Recipient, sender and ask / always accept / block |
| Shared sticky and membership | Existing sticky ID, owner, membership revision and active accounts |
| Invitation and delivery outbox | Recipient binding, lifecycle, expiry, retry key and notification status |
| Encrypted mailbox (later) | Authorized recipient device, ciphertext reference, expiry and acknowledgement |

No directory record for personal notes. No note text, document previews, device
private keys or Windows desktop identifiers in the directory or invitation email.
Keep billing separate from membership. Decide email-history retention before launch.

## Multi-participant routing

Live editing already works. The missing guarantee is **which connected devices
may exchange each note**. The current Rust peer set spans all notes. Inbound
peers are learned before envelope validation and the webview receives only
note ID and bytes. The editor filters by note ID. That is insufficient isolation.

- Retain the existing network process and synchronization protocol. Verify the
  authenticated device against active note membership in Rust before forwarding
  inbound frames or sending outbound frames. Never infer membership from a dial.
  Retire or gate legacy acceptance so it cannot bypass membership checks.
- Start with direct connections between authorized participants in small groups.
  Reply to handshake requests only on the originating peer session. Send local
  edits to authorized peers. The current engine suppresses remote echoes, so a
  hub cannot be assumed to forward edits. Test with the owner disconnected.
- Reuse the state-vector handshake after connections recover. Test simultaneous
  dials and ensure a closing session cannot erase a newer session for that peer.
  Measure connection count and relay use before enlarging groups.
- On removal, stop future delivery and refresh device authorization. Specify
  stale membership handling and key rotation before commercial rollout. Previously
  delivered copies cannot be recalled. Preserve local editing during outages.

## Infrastructure proposal and boundaries

*Superseded by [ADR 0001](adr/0001-sharing-server.md): a Rust API and Postgres on a VPS behind Cloudflare's free tier, plus a self-hosted iroh relay.* The original proposal was: start with one TypeScript API on Cloudflare Workers, D1 for directory metadata
and an email provider such as SES. Evaluate managed authentication before owning
login and recovery. Fetch invitations on startup, reconnect and explicit refresh.
Measure notification latency and idle cost before choosing persistent push.
Keep Yjs updates off the directory API. Measure Iroh relay usage separately.

Add R2 when implementing encrypted offline delivery. For a new recipient with
no registered device, first delivery may wait for an authorized source to return
after acceptance. Do not upload plaintext to bridge that gap. Mailbox retention,
device key distribution, recovery and application-level encryption require a
separate design. A temporary mailbox is not a backup.

## Delivery order and acceptance tests

Routing isolation comes first: it is a privacy bug the moment a third person
shares, and the placement and directory work both build on per-note membership.

1. **Routing isolation.** Replace the single peer set with per-note membership
   in Rust. With fake membership and existing transport fakes, share X with A/B
   and Y with A/C. Assert C receives zero X frames and cannot submit X updates.
   Repeat after removing B. Then share Z with A/B/C and verify concurrent edits
   converge, including after a disconnect. Repeat with real sidecars before
   claiming multi-party readiness. Until accounts exist, membership comes from
   the code flow: possessing a note's code is the capability, and a peer is
   admitted only to the notes it presents.
2. **Baseline and placement.** Run the current two-machine portable test with
   isolated identities and synthetic data. Record live edits, previews, offline
   divergence, reconnect and restart. Test first receipt, duplicate receipt,
   named placement, Move, filter visibility and failed moves. Probe focus on
   Windows with another app actively receiving typing. Verify restart retains
   the recipient's desktop and the sender's placement never changes.
3. **Background sync.** Today a note syncs only while its window is open on
   both machines at once, because closing the window destroys its sync engine.
   Run one engine per shared note independent of windows, so accepted notes
   receive content and catch up while closed. "Accepted · waiting for content",
   offline catch-up and multi-party sync all depend on this.
4. **Directory vertical slice.** Connect verified accounts and devices to the
   same membership boundary. Invite one existing and one new email in one action.
   Test independent outcomes, duplicate requests, wrong account, email changes,
   expiration, cancellation, blocks, trusted receipt and offline sender recovery.
   Write a short design record (auth provider, hosting, data retention) before
   the first server code: [ADR 0001](adr/0001-sharing-server.md).
5. **Delivery hardening.** Validate missed notifications, device revocation,
   sidecar recovery and encrypted queued delivery. Measure cost per active device
   and relayed traffic. Keep commercial limits undecided until measured.

Use failing tests first for deterministic behavior and real probes for Windows
and networking. Preserve existing coverage and Clippy gates, and hold new
pure-logic modules (membership, routing, invitation state) to full coverage.
The server gets its own test suite and coverage gate in CI from its first
commit. The current CI does not build the standalone sidecar. Add that check
with sidecar changes.
