//! Per-note routing for shared notes: which peers may exchange which note.
//!
//! One connection to a peer can carry many notes (see the envelope in
//! [`transport`](crate::platform::transport)), so being connected says nothing
//! about what a peer may see. Every frame is checked against the note's
//! membership here, in Rust, before it leaves for a peer or reaches the webview.
//!
//! Until accounts exist, membership comes from the share-code flow. A code
//! carries the note id, so possessing it is the capability:
//! - the receiver records the sharer as a member when it accepts a code;
//! - the sharer admits a peer to a note only when that note is shared locally
//!   and the peer presents it in a frame.
//!
//! A peer is never admitted to anything just because it connected.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::platform::transport::{decode_envelope, encode_envelope, PeerId, Transport, TransportError};

/// Which peers may sync each note. Kept in memory here; the sync hub saves each
/// admission (`note_members`) and restores them at startup.
#[derive(Debug, Default)]
pub struct Membership {
    notes: HashMap<String, HashSet<PeerId>>,
}

impl Membership {
    /// Let `peer` sync `note_id`. Returns whether it was newly admitted.
    pub fn admit(&mut self, note_id: &str, peer: PeerId) -> bool {
        self.notes.entry(note_id.to_string()).or_default().insert(peer)
    }

    pub fn is_member(&self, note_id: &str, peer: &PeerId) -> bool {
        self.notes.get(note_id).is_some_and(|peers| peers.contains(peer))
    }

    /// The peers that may sync `note_id`, in no particular order.
    pub fn members(&self, note_id: &str) -> Vec<PeerId> {
        self.notes
            .get(note_id)
            .map(|peers| peers.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Everyone who may sync any note, once each.
    pub fn peers(&self) -> Vec<PeerId> {
        let all: HashSet<&PeerId> = self.notes.values().flatten().collect();
        all.into_iter().cloned().collect()
    }

    /// The notes `peer` may sync, in no particular order.
    pub fn notes_of(&self, peer: &PeerId) -> Vec<String> {
        self.notes
            .iter()
            .filter(|(_, peers)| peers.contains(peer))
            .map(|(note, _)| note.clone())
            .collect()
    }
}

/// Why an inbound frame was not passed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dropped {
    /// The bytes were not a well-formed envelope.
    Malformed(String),
    /// The sender is not a member of the note, and the note is not shared here,
    /// so presenting its id grants nothing.
    NotShared { note_id: String },
}

/// Decide what to do with a frame from `peer`: hand back the note id and sync
/// payload to deliver, or say why it was dropped.
///
/// `note_is_shared` reports whether a note exists locally and is shared. A
/// non-member presenting a shared note is admitted (it holds the code); any
/// other non-member is refused, and admitted to nothing.
pub fn route_inbound(
    membership: &Mutex<Membership>,
    peer: &PeerId,
    bytes: &[u8],
    note_is_shared: impl Fn(&str) -> bool,
) -> Result<(String, Vec<u8>), Dropped> {
    let (note_id, payload) = decode_envelope(bytes).map_err(|e| Dropped::Malformed(e.to_string()))?;
    let mut membership = membership.lock().unwrap();
    if !membership.is_member(&note_id, peer) {
        if !note_is_shared(&note_id) {
            return Err(Dropped::NotShared { note_id });
        }
        membership.admit(&note_id, peer.clone());
    }
    Ok((note_id, payload))
}

/// Sends a note's frames to that note's members, and nobody else.
pub struct Router {
    transport: Arc<dyn Transport>,
    membership: Arc<Mutex<Membership>>,
}

impl Router {
    /// `membership` is shared with the inbound path, which admits peers that
    /// present a shared note.
    pub fn new(transport: Arc<dyn Transport>, membership: Arc<Mutex<Membership>>) -> Self {
        Self { transport, membership }
    }

    /// Our dialable endpoint id.
    pub fn endpoint_id(&self) -> String {
        self.transport.endpoint_id()
    }

    /// Accept a share code: admit the sharer to the note, then connect to it.
    pub fn join(&self, peer: PeerId, note_id: &str) -> Result<(), TransportError> {
        self.membership.lock().unwrap().admit(note_id, peer.clone());
        self.transport.dial(&peer)
    }

    /// Decide what to do with a frame from `peer`; see [`route_inbound`].
    /// Also says whether this frame is what admitted the peer to the note.
    pub fn accept(
        &self,
        peer: &PeerId,
        bytes: &[u8],
        note_is_shared: impl Fn(&str) -> bool,
    ) -> Result<(String, Vec<u8>, bool), Dropped> {
        let was_member = decode_envelope(bytes)
            .map(|(note_id, _)| self.membership.lock().unwrap().is_member(&note_id, peer))
            .unwrap_or(true);
        let (note_id, payload) = route_inbound(&self.membership, peer, bytes, note_is_shared)?;
        Ok((note_id, payload, !was_member))
    }

    /// Let `peer` sync `note_id`, e.g. restoring who a note was shared with.
    pub fn admit(&self, note_id: &str, peer: PeerId) {
        self.membership.lock().unwrap().admit(note_id, peer);
    }

    /// Send one sync frame for `note_id` to one peer. Best-effort, like `send`.
    pub fn send_to(&self, peer: &PeerId, note_id: &str, frame: &[u8]) {
        let _ = self.transport.send(peer, &encode_envelope(note_id, frame));
    }

    /// The peers that may sync `note_id`.
    pub fn members(&self, note_id: &str) -> Vec<PeerId> {
        self.membership.lock().unwrap().members(note_id)
    }

    /// The notes `peer` may sync.
    pub fn notes_of(&self, peer: &PeerId) -> Vec<String> {
        self.membership.lock().unwrap().notes_of(peer)
    }

    /// Everyone we share any note with.
    pub fn peers(&self) -> Vec<PeerId> {
        self.membership.lock().unwrap().peers()
    }

    /// Connect (again) to a peer we share notes with.
    pub fn dial(&self, peer: &PeerId) -> Result<(), TransportError> {
        self.transport.dial(peer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Send to every member of a note, as the sync hub does when it passes a
    /// change on.
    fn broadcast(router: &Router, note_id: &str, frame: &[u8]) {
        for peer in router.members(note_id) {
            router.send_to(&peer, note_id, frame);
        }
    }
    use crate::platform::transport::fake::{FakeNetwork, FakeTransport};
    use crate::platform::transport::{InboundSink, NetEvent};

    /// What reached "the webview" on a test device: (note id, sync payload).
    type Delivered = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    fn peer(id: &str) -> PeerId {
        PeerId(id.to_string())
    }

    // --- Membership -------------------------------------------------------

    #[test]
    fn a_note_has_no_members_until_one_is_admitted() {
        let m = Membership::default();
        assert!(m.members("X").is_empty());
        assert!(!m.is_member("X", &peer("B")));
    }

    #[test]
    fn admitting_a_peer_makes_it_a_member_of_that_note_only() {
        let mut m = Membership::default();

        assert!(m.admit("X", peer("B")));

        assert!(m.is_member("X", &peer("B")));
        assert!(!m.is_member("Y", &peer("B")));
        assert_eq!(m.members("X"), vec![peer("B")]);
    }

    #[test]
    fn admitting_the_same_peer_twice_reports_it_was_already_a_member() {
        let mut m = Membership::default();
        m.admit("X", peer("B"));

        assert!(!m.admit("X", peer("B")));
        assert_eq!(m.members("X").len(), 1);
    }

    // --- Inbound ----------------------------------------------------------

    #[test]
    fn a_frame_from_a_member_is_delivered_with_its_note_and_payload() {
        let m = Mutex::new(Membership::default());
        m.lock().unwrap().admit("X", peer("A"));

        let routed = route_inbound(&m, &peer("A"), &encode_envelope("X", b"sync"), |_| false);

        assert_eq!(routed, Ok(("X".to_string(), b"sync".to_vec())));
    }

    #[test]
    fn a_peer_presenting_a_shared_note_is_admitted_and_its_frame_delivered() {
        // The sharer's side: B holds the code for X, so it knows X's id.
        let m = Mutex::new(Membership::default());

        let routed = route_inbound(&m, &peer("B"), &encode_envelope("X", b"hi"), |n| n == "X");

        assert_eq!(routed, Ok(("X".to_string(), b"hi".to_vec())));
        assert!(m.lock().unwrap().is_member("X", &peer("B")));
    }

    #[test]
    fn a_peer_presenting_a_note_that_is_not_shared_is_dropped_and_admitted_to_nothing() {
        let m = Mutex::new(Membership::default());

        let routed = route_inbound(&m, &peer("M"), &encode_envelope("private", b"x"), |_| false);

        assert_eq!(routed, Err(Dropped::NotShared { note_id: "private".into() }));
        assert!(m.lock().unwrap().members("private").is_empty());
    }

    #[test]
    fn a_malformed_frame_is_dropped_and_admits_its_sender_to_nothing() {
        let m = Mutex::new(Membership::default());

        let routed = route_inbound(&m, &peer("M"), &[0x00], |_| true);

        assert!(matches!(routed, Err(Dropped::Malformed(_))));
        assert!(m.lock().unwrap().notes.is_empty());
    }

    // --- End to end over the fake network ---------------------------------

    /// One device: a router for outbound, and an inbound sink that routes
    /// frames through membership and records what reached "the webview".
    struct Device {
        router: Router,
        transport: Arc<FakeTransport>,
        membership: Arc<Mutex<Membership>>,
        delivered: Delivered,
        shared: Arc<Mutex<HashSet<String>>>,
    }

    impl Device {
        fn on(net: &FakeNetwork, id: &str) -> Self {
            let membership = Arc::new(Mutex::new(Membership::default()));
            let delivered = Arc::new(Mutex::new(Vec::new()));
            let shared = Arc::new(Mutex::new(HashSet::new()));

            let (sink_m, sink_d, sink_s) = (membership.clone(), delivered.clone(), shared.clone());
            let sink: InboundSink = Arc::new(move |event| {
                let NetEvent::Frame(from, bytes) = event else { return };
                let is_shared = |n: &str| sink_s.lock().unwrap().contains(n);
                if let Ok(frame) = route_inbound(&sink_m, &from, &bytes, is_shared) {
                    sink_d.lock().unwrap().push(frame);
                }
            });

            let transport = Arc::new(net.endpoint(id, sink));
            Self {
                router: Router::new(transport.clone(), membership.clone()),
                transport,
                membership,
                delivered,
                shared,
            }
        }

        /// Mark a note as shared on this device (the toolbar's share button).
        fn share(&self, note_id: &str) {
            self.shared.lock().unwrap().insert(note_id.to_string());
        }

        fn delivered_notes(&self) -> Vec<String> {
            self.delivered.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
        }
    }

    #[test]
    fn lists_the_notes_a_peer_may_sync() {
        let mut m = Membership::default();
        m.admit("x", PeerId("B".into()));
        m.admit("y", PeerId("B".into()));
        m.admit("z", PeerId("C".into()));

        let mut notes = m.notes_of(&PeerId("B".into()));
        notes.sort();

        assert_eq!(notes, ["x", "y"]);
        assert!(m.notes_of(&PeerId("nobody".into())).is_empty());
    }

    #[test]
    fn lists_everyone_who_shares_a_note_once() {
        let mut m = Membership::default();
        m.admit("x", PeerId("B".into()));
        m.admit("y", PeerId("B".into()));
        m.admit("y", PeerId("C".into()));

        let mut peers = m.peers();
        peers.sort_by(|a, b| a.0.cmp(&b.0));

        assert_eq!(peers, [PeerId("B".into()), PeerId("C".into())]);
    }

    #[test]
    fn send_to_reaches_one_member_only() {
        let net = FakeNetwork::default();
        let a = Device::on(&net, "A");
        let b = Device::on(&net, "B");
        let c = Device::on(&net, "C");
        b.share("x");
        c.share("x");
        a.membership.lock().unwrap().admit("x", PeerId("B".into()));
        a.membership.lock().unwrap().admit("x", PeerId("C".into()));

        a.router.send_to(&PeerId("B".into()), "x", b"only-b");

        assert_eq!(*b.delivered.lock().unwrap(), [("x".to_string(), b"only-b".to_vec())]);
        assert!(c.delivered.lock().unwrap().is_empty());
    }

    #[test]
    fn the_router_answers_who_shares_what() {
        let net = FakeNetwork::default();
        let a = Device::on(&net, "A");
        a.membership.lock().unwrap().admit("x", PeerId("B".into()));

        assert_eq!(a.router.members("x"), [PeerId("B".into())]);
        assert_eq!(a.router.notes_of(&PeerId("B".into())), ["x"]);
    }

    #[test]
    fn the_router_reports_its_transports_endpoint_id() {
        let net = FakeNetwork::default();
        let a = Device::on(&net, "A");
        assert_eq!(a.router.endpoint_id(), "A");
    }

    #[test]
    fn join_admits_the_sharer_and_dials_it() {
        let net = FakeNetwork::default();
        let b = Device::on(&net, "B");

        b.router.join(peer("A"), "X").unwrap();

        assert!(b.membership.lock().unwrap().is_member("X", &peer("A")));
        assert_eq!(b.transport.dialed(), vec![peer("A")]);
    }

    #[test]
    fn a_peer_never_receives_frames_for_a_note_shared_with_someone_else() {
        // A shares X with B and Y with C.
        let net = FakeNetwork::default();
        let a = Device::on(&net, "A");
        let b = Device::on(&net, "B");
        let c = Device::on(&net, "C");
        a.share("X");
        a.share("Y");
        b.router.join(peer("A"), "X").unwrap();
        c.router.join(peer("A"), "Y").unwrap();
        // Each receiver announces itself, as the sync handshake does.
        broadcast(&b.router, "X", b"step1-from-B");
        broadcast(&c.router, "Y", b"step1-from-C");

        // A edits both notes.
        broadcast(&a.router, "X", b"edit-X");
        broadcast(&a.router, "Y", b"edit-Y");

        assert_eq!(b.delivered_notes(), vec!["X"]);
        assert_eq!(c.delivered_notes(), vec!["Y"]);
    }

    #[test]
    fn a_peer_cannot_push_updates_into_a_note_it_was_not_given() {
        let net = FakeNetwork::default();
        let a = Device::on(&net, "A");
        let c = Device::on(&net, "C");
        a.share("Y");
        // C was given Y, and tries to write into A's unshared note X.
        c.router.join(peer("A"), "Y").unwrap();
        c.membership.lock().unwrap().admit("X", peer("A"));

        broadcast(&c.router, "X", b"forged-X");

        assert!(a.delivered_notes().is_empty());
        assert!(!a.membership.lock().unwrap().is_member("X", &peer("C")));
    }

    #[test]
    fn frames_for_a_note_with_no_members_go_nowhere() {
        let net = FakeNetwork::default();
        let a = Device::on(&net, "A");
        let b = Device::on(&net, "B");
        a.share("X");

        broadcast(&a.router, "X", b"edit-X");

        assert!(b.delivered_notes().is_empty());
    }

    #[test]
    fn a_send_to_a_vanished_member_does_not_stop_delivery_to_the_others() {
        let net = FakeNetwork::default();
        let a = Device::on(&net, "A");
        let b = Device::on(&net, "B");
        // "gone" is a member but has no endpoint on the network any more.
        a.membership.lock().unwrap().admit("X", peer("gone"));
        a.membership.lock().unwrap().admit("X", peer("B"));
        b.membership.lock().unwrap().admit("X", peer("A"));

        broadcast(&a.router, "X", b"edit-X");

        assert_eq!(b.delivered_notes(), vec!["X"]);
    }

    // --- Probe: the same isolation over real iroh sidecars ----------------

    /// Diagnostic, not part of the normal suite: needs the debug sidecar built
    /// (`cargo build --manifest-path net-sidecar/Cargo.toml`) and internet
    /// access for iroh's relays. Run with
    /// `cargo test --lib real_sidecars -- --ignored --nocapture`.
    mod real_sidecars {
        use super::*;
        use crate::platform::iroh_sidecar::IrohSidecarTransport;
        use std::path::PathBuf;
        use std::time::{Duration, Instant};

        /// The sidecar next to the test binary's target dir, or `SHARESTICKY_SIDECAR`.
        fn sidecar_exe() -> PathBuf {
            if let Ok(p) = std::env::var("SHARESTICKY_SIDECAR") {
                return PathBuf::from(p);
            }
            // target/debug/deps/<test>.exe -> target/debug/sharesticky-net.exe
            let exe = std::env::current_exe().unwrap();
            exe.parent().unwrap().parent().unwrap().join("sharesticky-net.exe")
        }

        struct RealDevice {
            router: Router,
            id: PeerId,
            delivered: Delivered,
            shared: Arc<Mutex<HashSet<String>>>,
        }

        impl RealDevice {
            fn spawn() -> Self {
                let membership = Arc::new(Mutex::new(Membership::default()));
                let delivered = Arc::new(Mutex::new(Vec::new()));
                let shared = Arc::new(Mutex::new(HashSet::new()));
                let (sink_m, sink_d, sink_s) = (membership.clone(), delivered.clone(), shared.clone());
                let sink: InboundSink = Arc::new(move |event| {
                    let NetEvent::Frame(from, bytes) = event else { return };
                    let is_shared = |n: &str| sink_s.lock().unwrap().contains(n);
                    if let Ok(frame) = route_inbound(&sink_m, &from, &bytes, is_shared) {
                        sink_d.lock().unwrap().push(frame);
                    }
                });
                let seed: [u8; 32] = rand::random();
                let transport = IrohSidecarTransport::spawn(&sidecar_exe(), &seed, sink)
                    .expect("sidecar should start - is it built, and is the machine online?");
                let id = PeerId(transport.endpoint_id());
                Self {
                    router: Router::new(Arc::new(transport), membership),
                    id,
                    delivered,
                    shared,
                }
            }

            fn has(&self, note: &str, payload: &[u8]) -> bool {
                self.delivered.lock().unwrap().iter().any(|(n, p)| n == note && p == payload)
            }

            fn delivered_notes(&self) -> HashSet<String> {
                self.delivered.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
            }
        }

        #[test]
        #[ignore = "spawns real iroh sidecars and needs internet"]
        fn real_sidecars_keep_each_note_to_its_own_members() {
            let a = RealDevice::spawn();
            let b = RealDevice::spawn();
            let c = RealDevice::spawn();
            a.shared.lock().unwrap().extend(["X".to_string(), "Y".to_string()]);
            b.router.join(a.id.clone(), "X").unwrap();
            c.router.join(a.id.clone(), "Y").unwrap();

            // Dialing is asynchronous: keep dialling, announcing and editing
            // until both edits have landed.
            let deadline = Instant::now() + Duration::from_secs(60);
            while !(b.has("X", b"edit-X") && c.has("Y", b"edit-Y")) {
                assert!(Instant::now() < deadline, "edits did not arrive within 60s");
                // A sidecar is not discoverable for a few seconds after it
                // starts, so a first dial can fail; redial as the app does.
                let _ = b.router.dial(&a.id);
                let _ = c.router.dial(&a.id);
                broadcast(&b.router, "X", b"step1-from-B");
                broadcast(&c.router, "Y", b"step1-from-C");
                // C also tries to write into X, which it was never given.
                broadcast(&c.router, "X", b"forged-X");
                broadcast(&a.router, "X", b"edit-X");
                broadcast(&a.router, "Y", b"edit-Y");
                std::thread::sleep(Duration::from_millis(500));
            }
            // Give any stray frame time to arrive before checking for absence.
            std::thread::sleep(Duration::from_secs(3));

            println!("A got {:?}, B got {:?}, C got {:?}", a.delivered_notes(), b.delivered_notes(), c.delivered_notes());
            assert_eq!(b.delivered_notes(), HashSet::from(["X".to_string()]));
            assert_eq!(c.delivered_notes(), HashSet::from(["Y".to_string()]));
            assert!(!a.has("X", b"forged-X"), "C's forged frame for X reached A");
        }
    }
}
