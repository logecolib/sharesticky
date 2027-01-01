//! The sync hub: one backend-held document per shared note, synced with the
//! note's peers and with the note's window, whether or not the window is open.
//!
//! Before this, each note window ran its own sync engine, so a note synced only
//! while both people had it open. Now the backend keeps the document: peers and
//! the window are both just connections to it (see [`NoteDoc`]). The hub:
//! - routes inbound network frames to the right document (through the same
//!   membership rules as before, see [`Router::accept`]),
//! - runs a catch-up with a peer whenever a session with it opens,
//! - saves every change it merges, so a closed note is still up to date,
//! - is the only writer of a shared note's document, so a window can never
//!   overwrite a newer merged state with an older one.
//!
//! Storage is passed in per call rather than held, so the hub is testable
//! against an in-memory repository and needs nothing from Tauri.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use std::time::Instant;

use super::note_doc::{Conn, NoteDoc, Outbound};
use super::redial::Redial;
use super::routing::Router;
use crate::platform::transport::{NetEvent, PeerId};
use crate::storage::repo::StickyRepo;

/// Where the hub reaches the note windows on this machine.
pub trait Windows: Send + Sync {
    /// Deliver a sync frame to a note's window. A closed window simply does
    /// not hear it; it catches up from the hub when it opens.
    fn deliver(&self, note_id: &str, frame: &[u8]);
    /// A peer's change to a note was merged and saved. Its preview, which only
    /// the webview can render, needs refreshing.
    fn merged(&self, note_id: &str);
}

pub struct SyncHub {
    router: Arc<Router>,
    windows: Arc<dyn Windows>,
    docs: Mutex<HashMap<String, NoteDoc>>,
    redial: Mutex<Redial>,
}

impl SyncHub {
    pub fn new(router: Arc<Router>, windows: Arc<dyn Windows>) -> Self {
        Self { router, windows, docs: Mutex::new(HashMap::new()), redial: Mutex::default() }
    }

    /// Handle something the network told us.
    pub fn on_net(&self, repo: &dyn StickyRepo, event: NetEvent) {
        match event {
            NetEvent::Frame(peer, bytes) => self.on_peer_frame(repo, peer, &bytes),
            // Frames sent before a session existed were dropped, so a new
            // session starts with a catch-up on every note this peer shares.
            NetEvent::Connected(peer) => {
                self.redial.lock().unwrap().connected(&peer);
                for note_id in self.router.notes_of(&peer) {
                    let greeting = self.with_doc(repo, &note_id, |doc| {
                        doc.forget(&Conn::Peer(peer.clone()));
                        vec![doc.greet(Conn::Peer(peer.clone()))]
                    });
                    match greeting {
                        Ok((out, _)) => self.deliver(&note_id, out),
                        Err(e) => log::warn!("cannot greet {peer} for {note_id}: {e}"),
                    }
                }
            }
            NetEvent::Disconnected(peer) => {
                self.redial.lock().unwrap().disconnected(&peer);
                let mut docs = self.docs.lock().unwrap();
                for note_id in self.router.notes_of(&peer) {
                    if let Some(doc) = docs.get_mut(&note_id) {
                        doc.forget(&Conn::Peer(peer.clone()));
                    }
                }
            }
        }
    }

    /// Accept a share code: remember the sharer, let it sync the note, and
    /// connect to it.
    pub fn join(&self, repo: &dyn StickyRepo, peer: PeerId, note_id: &str) -> Result<(), String> {
        repo.remember_member(note_id, &peer.0).map_err(|e| e.to_string())?;
        self.router.join(peer, note_id).map_err(|e| e.to_string())
    }

    /// At startup: let everyone each note was shared with sync it again. The
    /// redial ticker then reconnects them.
    pub fn restore(&self, repo: &dyn StickyRepo) {
        match repo.members() {
            Ok(members) => {
                for (note_id, peer) in members {
                    self.router.admit(&note_id, PeerId(peer));
                }
            }
            Err(e) => log::warn!("cannot restore who notes are shared with: {e}"),
        }
    }

    /// Dial again anyone we share a note with but have no session with, when
    /// their backoff allows (see [`Redial`]). Call it regularly.
    pub fn redial(&self, now: Instant) {
        let wanted = self.router.peers();
        let due = self.redial.lock().unwrap().due(&wanted, now);
        // The lock is released first: a dial can report a session at once,
        // which comes straight back into the hub.
        for peer in due {
            if let Err(e) = self.router.dial(&peer) {
                log::info!("redial {peer}: {e}");
            }
        }
    }

    /// Handle a sync frame from a note's window.
    pub fn on_window_frame(&self, repo: &dyn StickyRepo, note_id: &str, frame: &[u8]) -> Result<(), String> {
        if !is_shared(repo, note_id) {
            return Err(format!("note {note_id} is not shared"));
        }
        let others = self.peers_of(note_id);
        let (out, _) = self.with_doc(repo, note_id, |doc| doc.receive(Conn::Window, frame, &others))?;
        self.deliver(note_id, out.map_err(|e| e.to_string())?);
        Ok(())
    }

    /// A note's window closed. When it opens again it is a new connection and
    /// gets a full catch-up.
    pub fn window_closed(&self, note_id: &str) {
        if let Some(doc) = self.docs.lock().unwrap().get_mut(note_id) {
            doc.forget(&Conn::Window);
        }
    }

    fn on_peer_frame(&self, repo: &dyn StickyRepo, peer: PeerId, bytes: &[u8]) {
        let (note_id, frame, admitted) = match self.router.accept(&peer, bytes, |note_id| is_shared(repo, note_id)) {
            Ok(routed) => routed,
            Err(why) => {
                log::warn!("dropping frame from {peer}: {why:?}");
                return;
            }
        };
        // Someone joined with the share code: remember them, so the note
        // reconnects to them after a restart.
        if admitted {
            if let Err(e) = repo.remember_member(&note_id, &peer.0) {
                log::warn!("cannot remember {peer} for {note_id}: {e}");
            }
        }

        let mut others = self.peers_of(&note_id);
        others.push(Conn::Window);
        match self.with_doc(repo, &note_id, |doc| doc.receive(Conn::Peer(peer.clone()), &frame, &others)) {
            Ok((Ok(out), saved)) => {
                self.deliver(&note_id, out);
                if saved {
                    self.windows.merged(&note_id);
                }
            }
            Ok((Err(e), _)) => log::warn!("bad sync frame from {peer} for {note_id}: {e}"),
            Err(e) => log::warn!("cannot sync {note_id} with {peer}: {e}"),
        }
    }

    fn peers_of(&self, note_id: &str) -> Vec<Conn> {
        self.router.members(note_id).into_iter().map(Conn::Peer).collect()
    }

    /// Run `f` on a note's document, loading it first if need be, and save the
    /// document if `f` changed it. Returns `f`'s result and whether it saved.
    ///
    /// Only the documents' lock is held here, never while delivering: a
    /// delivery can come straight back into the hub.
    fn with_doc<T>(
        &self,
        repo: &dyn StickyRepo,
        note_id: &str,
        f: impl FnOnce(&mut NoteDoc) -> T,
    ) -> Result<(T, bool), String> {
        let mut docs = self.docs.lock().unwrap();
        if !docs.contains_key(note_id) {
            let bytes = repo.get_doc(note_id).map_err(|e| e.to_string())?.unwrap_or_default();
            let doc = NoteDoc::from_state(&bytes).map_err(|e| e.to_string())?;
            docs.insert(note_id.to_string(), doc);
        }
        let doc = docs.get_mut(note_id).expect("just inserted");
        let result = f(doc);
        let saved = doc.take_dirty();
        if saved {
            repo.save_state(note_id, &doc.state()).map_err(|e| e.to_string())?;
        }
        Ok((result, saved))
    }

    fn deliver(&self, note_id: &str, out: Vec<Outbound>) {
        for Outbound { to, frame } in out {
            match to {
                Conn::Peer(peer) => self.router.send_to(&peer, note_id, &frame),
                Conn::Window => self.windows.deliver(note_id, &frame),
            }
        }
    }
}

/// Does `note_id` exist here as a shared note?
fn is_shared(repo: &dyn StickyRepo, note_id: &str) -> bool {
    matches!(repo.get(note_id), Ok(Some(s)) if s.sharing_tier >= 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    use yrs::sync::SyncMessage;
    use yrs::updates::encoder::Encode;
    use yrs::{Doc, Options, ReadTxn, StateVector, Transact, XmlElementPrelim, XmlFragment, XmlTextPrelim};

    use crate::platform::transport::fake::{FakeNetwork, FakeTransport};
    use crate::platform::transport::{InboundSink, Transport};
    use crate::storage::repo::{test_repo, SqliteRepo, Sticky};
    use crate::sync::routing::Membership;

    const NOTE: &str = "7d1c9a8e-4b1f-4c55-9a0e-3f2b6d7e8a91";
    const STEP1: u8 = 0;
    const STEP2: u8 = 1;

    /// What the windows on one device were sent.
    #[derive(Default)]
    struct RecordingWindows {
        delivered: Mutex<Vec<(String, Vec<u8>)>>,
        merged: Mutex<Vec<String>>,
    }

    impl Windows for RecordingWindows {
        fn deliver(&self, note_id: &str, frame: &[u8]) {
            self.delivered.lock().unwrap().push((note_id.into(), frame.to_vec()));
        }
        fn merged(&self, note_id: &str) {
            self.merged.lock().unwrap().push(note_id.into());
        }
    }

    impl RecordingWindows {
        fn kinds(&self) -> Vec<u8> {
            self.delivered.lock().unwrap().iter().map(|(_, f)| f[0]).collect()
        }
    }

    /// One machine: a hub, its router on the fake network, its repository.
    struct Device {
        id: String,
        hub: Arc<SyncHub>,
        router: Arc<Router>,
        transport: Arc<FakeTransport>,
        repo: Arc<SqliteRepo>,
        windows: Arc<RecordingWindows>,
    }

    impl Device {
        fn on(net: &FakeNetwork, id: &str) -> Self {
            Self::with_repo(net, id, Arc::new(test_repo()))
        }

        fn with_repo(net: &FakeNetwork, id: &str, repo: Arc<SqliteRepo>) -> Self {
            let windows = Arc::new(RecordingWindows::default());
            // The sink needs the hub, and the hub needs the router built from
            // the transport that owns the sink: tie the knot after the fact.
            let cell: Arc<OnceLock<Arc<SyncHub>>> = Arc::new(OnceLock::new());
            let (sink_cell, sink_repo) = (cell.clone(), repo.clone());
            let sink: InboundSink = Arc::new(move |event| {
                if let Some(hub) = sink_cell.get() {
                    hub.on_net(&*sink_repo, event);
                }
            });
            let transport = Arc::new(net.endpoint(id, sink));
            let router = Arc::new(Router::new(transport.clone(), Arc::new(Mutex::new(Membership::default()))));
            let hub = Arc::new(SyncHub::new(router.clone(), windows.clone()));
            let _ = cell.set(hub.clone());
            Self { id: id.into(), hub, router, transport, repo, windows }
        }

        /// A shared note exists here (as after sharing it, or receiving it).
        fn has_shared_note(&self) -> &Self {
            self.repo.create(&shared_note()).unwrap();
            self
        }

        /// Accept the other device's share code for the note.
        fn join(&self, sharer: &Device) {
            self.router.join(PeerId(sharer.id.clone()), NOTE).unwrap();
        }

        /// The user types `text` into this device's window of the note.
        fn type_in_window(&self, client: u64, text: &str) {
            self.hub.on_window_frame(&*self.repo, NOTE, &edit(client, text)).unwrap();
        }

        /// The note's text as saved on this device.
        fn saved_text(&self) -> String {
            let bytes = self.repo.get_doc(NOTE).unwrap().unwrap_or_default();
            NoteDoc::from_state(&bytes).unwrap().text()
        }
    }

    fn shared_note() -> Sticky {
        Sticky {
            id: NOTE.into(),
            doc_id: "doc".into(),
            content: "{}".into(),
            color: "#c8e6c9".into(),
            desktop_id: String::new(),
            position_x: 0.0,
            position_y: 0.0,
            width: 250.0,
            height: 200.0,
            pinned: 0,
            is_open: 0,
            sharing_tier: 1,
            share_key: String::new(),
            created_at: 1000,
            updated_at: 1000,
        }
    }

    /// A window's update frame adding one paragraph, as the editor would send.
    /// Independent clients' paragraphs merge side by side.
    fn edit(client: u64, text: &str) -> Vec<u8> {
        let doc = Doc::with_options(Options { client_id: yrs::block::ClientID::new(client), ..Options::default() });
        let fragment = doc.get_or_insert_xml_fragment("default");
        {
            let mut txn = doc.transact_mut();
            let paragraph = fragment.insert(&mut txn, 0, XmlElementPrelim::empty("paragraph"));
            paragraph.insert(&mut txn, 0, XmlTextPrelim::new(text));
        }
        let update = doc.transact().encode_state_as_update_v1(&StateVector::default());
        SyncMessage::Update(update).encode_v1()
    }

    fn step1_from_an_empty_window() -> Vec<u8> {
        SyncMessage::SyncStep1(StateVector::default()).encode_v1()
    }

    mod between_devices {
        use super::*;

        #[test]
        fn an_edit_is_saved_on_the_other_device_with_its_window_closed() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            b.has_shared_note().join(&a);

            a.type_in_window(1, "from a");

            assert!(b.saved_text().contains("from a"), "B saved: {}", b.saved_text());
            assert_eq!(*b.windows.merged.lock().unwrap(), [NOTE]);
        }

        #[test]
        fn joining_catches_up_on_what_was_written_before() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            a.type_in_window(1, "written earlier");

            b.has_shared_note().join(&a);

            assert!(b.saved_text().contains("written earlier"));
        }

        #[test]
        fn edits_made_apart_converge_when_the_devices_reconnect() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            b.has_shared_note().join(&a);

            // The connection drops; both keep writing.
            b.transport.hang_up(&PeerId("A".into()));
            net.set_offline("B", true);
            a.type_in_window(1, "a while apart");
            b.type_in_window(2, "b while apart");
            assert!(!b.saved_text().contains("a while apart"));

            // Back online, B reconnects.
            net.set_offline("B", false);
            b.join(&a);

            for device in [&a, &b] {
                let text = device.saved_text();
                assert!(text.contains("a while apart") && text.contains("b while apart"), "{}: {text}", device.id);
            }
        }

        #[test]
        fn a_dropped_session_is_redialled_and_caught_up() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            b.has_shared_note().join(&a);
            b.transport.hang_up(&PeerId("A".into()));
            net.set_offline("B", true);
            a.type_in_window(1, "while b was away");
            net.set_offline("B", false);

            b.hub.redial(std::time::Instant::now());

            assert!(b.saved_text().contains("while b was away"));
        }

        #[test]
        fn a_failed_dial_is_tried_again_later() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            a.type_in_window(1, "waiting");
            net.set_offline("A", true); // not reachable yet
            b.has_shared_note().join(&a);
            let t0 = std::time::Instant::now();
            net.set_offline("A", false);

            b.hub.redial(t0);

            assert!(b.saved_text().contains("waiting"));
        }

        #[test]
        fn a_live_session_is_not_redialled() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            b.has_shared_note().join(&a);

            b.hub.redial(std::time::Instant::now());

            assert_eq!(b.transport.dialed(), [PeerId("A".into())], "only the join dialled");
        }

        #[test]
        fn three_devices_all_get_an_edit_and_it_stops_there() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            let c = Device::on(&net, "C");
            a.has_shared_note();
            b.has_shared_note().join(&a);
            c.has_shared_note().join(&a);
            c.join(&b); // a full mesh, where an echo would circle forever

            b.type_in_window(2, "from b");

            assert!(a.saved_text().contains("from b"));
            assert!(c.saved_text().contains("from b"));
            assert_eq!(c.windows.merged.lock().unwrap().len(), 1, "C merged the edit once");
        }

        #[test]
        fn an_edit_reaches_only_the_people_the_note_was_shared_with() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            let outsider = Device::on(&net, "C");
            a.has_shared_note();
            b.has_shared_note().join(&a);
            outsider.has_shared_note(); // same note id, never given the code
            outsider.transport.dial(&PeerId("A".into())).unwrap();

            a.type_in_window(1, "for b only");

            assert!(b.saved_text().contains("for b only"));
            assert!(outsider.saved_text().is_empty());
        }

        #[test]
        fn a_note_that_is_not_shared_cannot_be_written_into() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let intruder = Device::on(&net, "X");
            a.repo.create(&Sticky { id: "private".into(), sharing_tier: 0, ..shared_note() }).unwrap();
            intruder.transport.dial(&PeerId("A".into())).unwrap();

            intruder.router.send_to(&PeerId("A".into()), "private", &edit(9, "graffiti"));

            assert!(a.repo.get_doc("private").unwrap().is_none());
            assert!(a.windows.delivered.lock().unwrap().is_empty());
        }

        // One damaged note must not stop the others syncing.
        #[test]
        fn a_note_whose_saved_document_is_damaged_is_skipped_not_fatal() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            a.repo.save_state(NOTE, &[0xFF, 0xFF, 0xFF]).unwrap();

            b.has_shared_note().join(&a); // A cannot answer for NOTE...
            b.type_in_window(2, "still typing"); // ...nor take B's edit

            assert!(b.saved_text().contains("still typing"), "B's own copy is unaffected");
            assert_eq!(a.repo.get_doc(NOTE).unwrap(), Some(vec![0xFF, 0xFF, 0xFF]));
        }

        #[test]
        fn a_garbled_frame_from_a_member_changes_nothing() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            a.type_in_window(1, "intact");
            b.has_shared_note().join(&a);

            b.router.send_to(&PeerId("A".into()), NOTE, &[0x07, 0x01]);

            assert!(a.saved_text().contains("intact"));
        }
    }

    mod across_restarts {
        use super::*;

        impl Device {
            /// The app restarts: same identity and database, fresh memory.
            fn restart(self, net: &FakeNetwork) -> Device {
                let id = self.id.clone();
                let repo = self.repo.clone();
                drop(self);
                let fresh = Device::with_repo(net, &id, repo);
                fresh.hub.restore(&*fresh.repo);
                fresh
            }
        }

        #[test]
        fn joining_remembers_the_sharer() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            b.has_shared_note();

            b.hub.join(&*b.repo, PeerId("A".into()), NOTE).unwrap();

            assert_eq!(b.repo.members().unwrap(), [(NOTE.to_string(), "A".to_string())]);
        }

        #[test]
        fn the_sharer_remembers_who_joined() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            b.has_shared_note();

            b.hub.join(&*b.repo, PeerId("A".into()), NOTE).unwrap();

            assert_eq!(a.repo.members().unwrap(), [(NOTE.to_string(), "B".to_string())]);
        }

        #[test]
        fn after_a_restart_the_note_catches_up_without_the_code_again() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            b.has_shared_note();
            b.hub.join(&*b.repo, PeerId("A".into()), NOTE).unwrap();

            // B's app closes; A keeps writing; B starts again.
            b.transport.hang_up(&PeerId("A".into()));
            net.set_offline("B", true);
            a.type_in_window(1, "while b was closed");
            net.set_offline("B", false);
            let b = b.restart(&net);

            b.hub.redial(std::time::Instant::now());

            assert!(b.saved_text().contains("while b was closed"));
        }

        #[test]
        fn a_sharer_that_restarted_still_sends_to_who_joined() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            b.has_shared_note();
            b.hub.join(&*b.repo, PeerId("A".into()), NOTE).unwrap();

            let a = a.restart(&net);
            a.hub.redial(std::time::Instant::now());
            a.type_in_window(1, "after a restarted");

            assert!(b.saved_text().contains("after a restarted"));
        }

        #[test]
        fn a_join_that_cannot_be_remembered_is_an_error() {
            use crate::storage::repo::WritesFail;
            let net = FakeNetwork::default();
            let b = Device::on(&net, "B");

            let result = b.hub.join(&WritesFail(test_repo()), PeerId("A".into()), NOTE);

            assert!(result.is_err());
        }
    }

    mod with_the_window {
        use super::*;

        #[test]
        fn an_opening_window_gets_the_saved_note_and_is_asked_for_its_own() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            a.has_shared_note();

            a.hub.on_window_frame(&*a.repo, NOTE, &step1_from_an_empty_window()).unwrap();

            assert_eq!(a.windows.kinds(), [STEP2, STEP1]);
        }

        #[test]
        fn a_window_already_greeted_just_gets_its_answer() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            a.has_shared_note();
            a.hub.on_window_frame(&*a.repo, NOTE, &step1_from_an_empty_window()).unwrap();
            a.windows.delivered.lock().unwrap().clear();

            a.hub.on_window_frame(&*a.repo, NOTE, &step1_from_an_empty_window()).unwrap();

            assert_eq!(a.windows.kinds(), [STEP2]);
        }

        #[test]
        fn a_reopened_window_is_greeted_again() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            a.has_shared_note();
            a.hub.on_window_frame(&*a.repo, NOTE, &step1_from_an_empty_window()).unwrap();
            a.hub.window_closed(NOTE);
            a.windows.delivered.lock().unwrap().clear();

            a.hub.on_window_frame(&*a.repo, NOTE, &step1_from_an_empty_window()).unwrap();

            assert_eq!(a.windows.kinds(), [STEP2, STEP1]);
        }

        #[test]
        fn closing_a_window_the_hub_never_saw_is_harmless() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");

            a.hub.window_closed(NOTE);
        }

        #[test]
        fn the_hub_saves_what_the_window_types() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            a.has_shared_note();

            a.type_in_window(1, "typed here");

            assert!(a.saved_text().contains("typed here"));
            // The window announces its own preview; the hub only reports
            // changes that came from elsewhere.
            assert!(a.windows.merged.lock().unwrap().is_empty());
        }

        #[test]
        fn a_peer_edit_is_shown_in_the_open_window() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            let b = Device::on(&net, "B");
            a.has_shared_note();
            b.has_shared_note().join(&a);

            a.type_in_window(1, "live");

            assert!(b.windows.delivered.lock().unwrap().iter().any(|(note, f)| note == NOTE && f[0] == 2));
        }

        // Private notes save themselves from their window, as before; the hub
        // must never become a second writer for them.
        #[test]
        fn a_private_note_is_not_the_hubs_to_keep() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            a.repo.create(&Sticky { sharing_tier: 0, ..shared_note() }).unwrap();

            let result = a.hub.on_window_frame(&*a.repo, NOTE, &edit(1, "mine"));

            assert!(result.is_err());
            assert!(a.repo.get_doc(NOTE).unwrap().is_none());
        }

        #[test]
        fn a_garbled_window_frame_is_an_error() {
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            a.has_shared_note();

            assert!(a.hub.on_window_frame(&*a.repo, NOTE, &[0x07]).is_err());
        }

        #[test]
        fn a_window_frame_that_cannot_be_saved_is_an_error() {
            use crate::storage::repo::WritesFail;
            let net = FakeNetwork::default();
            let a = Device::on(&net, "A");
            a.has_shared_note();
            let failing = WritesFail(test_repo());
            failing.0.create(&shared_note()).unwrap();

            let result = a.hub.on_window_frame(&failing, NOTE, &edit(1, "lost"));

            assert!(result.is_err());
        }
    }

    /// The same hub over two real sidecars and the real network. Ignored in
    /// the normal suite; run with:
    /// `cargo test --lib real_sidecars -- --ignored --nocapture`
    mod real_sidecars {
        use super::*;
        use std::path::PathBuf;
        use std::time::{Duration, Instant};

        use crate::platform::iroh_sidecar::IrohSidecarTransport;

        fn sidecar_exe() -> PathBuf {
            if let Ok(p) = std::env::var("SHARESTICKY_SIDECAR") {
                return PathBuf::from(p);
            }
            let exe = std::env::current_exe().unwrap();
            exe.parent().unwrap().parent().unwrap().join("sharesticky-net.exe")
        }

        struct RealDevice {
            hub: Arc<SyncHub>,
            router: Arc<Router>,
            repo: Arc<SqliteRepo>,
            windows: Arc<RecordingWindows>,
        }

        impl RealDevice {
            fn spawn() -> Self {
                let repo = Arc::new(test_repo());
                repo.create(&shared_note()).unwrap();
                let windows = Arc::new(RecordingWindows::default());
                let cell: Arc<OnceLock<Arc<SyncHub>>> = Arc::new(OnceLock::new());
                let (sink_cell, sink_repo) = (cell.clone(), repo.clone());
                let sink: InboundSink = Arc::new(move |event| {
                    if let Some(hub) = sink_cell.get() {
                        hub.on_net(&*sink_repo, event);
                    }
                });
                let seed: [u8; 32] = rand::random();
                let transport = IrohSidecarTransport::spawn(&sidecar_exe(), &seed, sink).expect("sidecar");
                let router = Arc::new(Router::new(Arc::new(transport), Arc::new(Mutex::new(Membership::default()))));
                let hub = Arc::new(SyncHub::new(router.clone(), windows.clone()));
                let _ = cell.set(hub.clone());
                // As the app does: redial lost or unreached peers.
                let ticker = hub.clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(500));
                    ticker.redial(Instant::now());
                });
                Self { hub, router, repo, windows }
            }

            fn saved_text(&self) -> String {
                let bytes = self.repo.get_doc(NOTE).unwrap().unwrap_or_default();
                NoteDoc::from_state(&bytes).unwrap().text()
            }

            fn wait_for_text(&self, needle: &str, timeout: Duration) -> bool {
                let deadline = Instant::now() + timeout;
                while Instant::now() < deadline {
                    if self.saved_text().contains(needle) {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                false
            }
        }

        #[test]
        #[ignore = "real network probe; run with --ignored --nocapture"]
        fn a_closed_note_is_caught_up_and_kept_live_over_real_sidecars() {
            let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Info).try_init();
            let started = Instant::now();
            let a = RealDevice::spawn();
            let b = RealDevice::spawn();

            // A wrote before B joined; B has no window open at any point.
            a.hub.on_window_frame(&*a.repo, NOTE, &edit(1, "written before joining")).unwrap();
            b.router.join(PeerId(a.router.endpoint_id()), NOTE).unwrap();
            assert!(
                b.wait_for_text("written before joining", Duration::from_secs(30)),
                "B never caught up; B saved: {:?}",
                b.saved_text()
            );
            println!("catch-up after {:?}", started.elapsed());

            // A live edit afterwards also lands, and flows back the other way.
            a.hub.on_window_frame(&*a.repo, NOTE, &edit(3, "live edit")).unwrap();
            assert!(b.wait_for_text("live edit", Duration::from_secs(10)), "live edit never arrived");
            b.hub.on_window_frame(&*b.repo, NOTE, &edit(2, "reply from b")).unwrap();
            assert!(a.wait_for_text("reply from b", Duration::from_secs(10)), "reply never arrived");
            assert!(!b.windows.merged.lock().unwrap().is_empty());
            println!("done after {:?}", started.elapsed());
        }
    }
}
