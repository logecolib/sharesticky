//! Sharing (Phase 3b): live peer-to-peer sync of individual notes.
//!
//! The heavy lifting is elsewhere: the Yjs sync protocol runs in the webview,
//! and QUIC networking runs in the `net-sidecar` process behind the
//! [`Transport`](crate::platform::transport::Transport) port. These commands are
//! the seam between them - hand the webview our address, join a shared note,
//! send a note's sync frames to that note's members, and materialise a
//! received note. Who may sync which note is decided in
//! [`sync::routing`](crate::sync::routing).

use std::sync::Arc;

use tauri::{Emitter, Manager, State};

use crate::platform::transport::{PeerId, Transport, TransportError};
use crate::storage::now_millis;
use crate::storage::repo::{SqliteRepo, Sticky};
use crate::sync::receive::{receive, Receipt};
use crate::sync::hub::{SyncHub, Windows};
use crate::sync::routing::Router;

/// Our dialable endpoint id, to hand to a peer so they can connect back.
#[tauri::command]
pub fn sharing_endpoint_id(router: State<'_, Arc<Router>>) -> String {
    router.endpoint_id()
}

/// Join a shared note from a share code: admit the sharer to this note, then
/// connect to it.
#[tauri::command]
pub fn sharing_join(router: State<'_, Arc<Router>>, peer_id: String, note_id: String) -> Result<(), String> {
    router.join(PeerId(peer_id), &note_id).map_err(|e| e.to_string())
}

/// A sync frame from a shared note's window, for the backend's copy of the
/// note. The hub passes changes on to the note's peers and saves them.
#[tauri::command]
pub fn send_sync_frame(
    hub: State<'_, Arc<SyncHub>>,
    repo: State<'_, SqliteRepo>,
    note_id: String,
    frame: Vec<u8>,
) -> Result<(), String> {
    hub.on_window_frame(&*repo, &note_id, &frame)
}

/// A shared note's window closed; the next one to open gets a full catch-up.
#[tauri::command]
pub fn sync_window_closed(hub: State<'_, Arc<SyncHub>>, note_id: String) {
    hub.window_closed(&note_id);
}

/// How the hub reaches note windows: Tauri events, which every window hears
/// and each filters by note id.
pub struct TauriWindows(pub tauri::AppHandle);

impl Windows for TauriWindows {
    fn deliver(&self, note_id: &str, frame: &[u8]) {
        let _ = self.0.emit("sync-frame", serde_json::json!({ "note_id": note_id, "frame": frame }));
    }

    fn merged(&self, note_id: &str) {
        let _ = self.0.emit("sticky-doc-merged", serde_json::json!({ "id": note_id }));
    }
}

/// Receive a shared note onto this desktop.
///
/// What happens to storage is decided in [`sync::receive`](crate::sync::receive).
/// Only a note that is new here gets a window, and that window is shown
/// without activating it: a note arriving must not take the keyboard from
/// whatever the user is typing into. Receiving a note again touches no window.
#[tauri::command]
pub async fn receive_shared_sticky(app: tauri::AppHandle, id: String) -> Result<Sticky, String> {
    let repo = app.state::<SqliteRepo>();
    let current = crate::commands::desktop::get_current_desktop_id().ok();
    let receipt = receive(&*repo, &id, current.as_deref(), now_millis()).map_err(|e| e.to_string())?;

    if let Receipt::Created(sticky) = &receipt {
        crate::commands::sticky::ensure_sticky_window(
            &app,
            &crate::commands::sticky::StickyWindowOptions {
                id: sticky.id.clone(),
                position_x: sticky.position_x,
                position_y: sticky.position_y,
                width: sticky.width,
                height: sticky.height,
                pinned: sticky.pinned == 1,
            },
        )?;
        let _ = app.emit("stickies-changed", ());
    }
    Ok(receipt.sticky().clone())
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
