//! Sharing (Phase 3b): live peer-to-peer sync of individual notes.
//!
//! The heavy lifting is elsewhere: the Yjs sync protocol runs in the webview,
//! and QUIC networking runs in the `net-sidecar` process behind the
//! [`Transport`](crate::platform::transport::Transport) port. These commands are
//! the seam between them - hand the webview our address, join a shared note,
//! send a note's sync frames to that note's members, and materialise a
//! received note. Who may sync which note is decided in
//! [`sync::routing`](crate::sync::routing).

use tauri::State;
use uuid::Uuid;

use crate::platform::transport::{PeerId, Transport, TransportError};
use crate::storage::now_millis;
use crate::storage::repo::{SqliteRepo, Sticky, StickyRepo};
use crate::sync::routing::Router;

/// Our dialable endpoint id, to hand to a peer so they can connect back.
#[tauri::command]
pub fn sharing_endpoint_id(router: State<'_, Router>) -> String {
    router.endpoint_id()
}

/// Join a shared note from a share code: admit the sharer to this note, then
/// connect to it.
#[tauri::command]
pub fn sharing_join(router: State<'_, Router>, peer_id: String, note_id: String) -> Result<(), String> {
    router.join(PeerId(peer_id), &note_id).map_err(|e| e.to_string())
}

/// Send a note's Yjs sync frame to that note's members.
#[tauri::command]
pub fn send_sync_frame(router: State<'_, Router>, note_id: String, frame: Vec<u8>) {
    router.send(&note_id, &frame);
}

/// Accept a shared note by id: create a local row with that exact id - so both
/// sides address the same Yjs document - if one does not already exist, marked
/// shared. Returns the sticky to open. Idempotent.
#[tauri::command]
pub fn accept_shared_sticky(repo: State<'_, SqliteRepo>, id: String) -> Result<Sticky, String> {
    if let Some(existing) = repo.get(&id).map_err(|e| e.to_string())? {
        return Ok(existing);
    }
    let now = now_millis();
    let sticky = Sticky {
        id,
        doc_id: Uuid::new_v4().to_string(),
        content: "{}".into(),
        color: "#c8e6c9".into(), // a received note gets a distinct default tint
        desktop_id: String::new(),
        position_x: 150.0,
        position_y: 150.0,
        width: 250.0,
        height: 200.0,
        pinned: 0,
        is_open: 1,
        sharing_tier: 1,
        share_key: String::new(),
        created_at: now,
        updated_at: now,
    };
    repo.create(&sticky).map_err(|e| e.to_string())?;
    Ok(sticky)
}

/// A transport that is present but does nothing, so the sharing commands degrade
/// to clear errors (never a panic on unmanaged state) when the sidecar could not
/// start - e.g. the binary is missing, or the machine is offline.
pub struct NoopTransport;

impl Transport for NoopTransport {
    fn endpoint_id(&self) -> String {
        String::new()
    }
    fn dial(&self, _peer: &PeerId) -> Result<(), TransportError> {
        Err(TransportError::Unavailable("sharing is offline".into()))
    }
    fn send(&self, _peer: &PeerId, _frame: &[u8]) -> Result<(), TransportError> {
        Err(TransportError::Unavailable("sharing is offline".into()))
    }
}
