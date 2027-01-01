//! The port between our sharing logic and the peer-to-peer network.
//!
//! Everything above this trait is ordinary testable Rust. Everything below it
//! is a thin adapter holding the iroh QUIC calls and no decisions - see
//! `platform::iroh_transport` (added with the real adapter).
//!
//! Deliberately no iroh types appear in these signatures. If an `EndpointId` or
//! `Connection` leaked into the trait, every caller would transitively depend on
//! the network crate and we would have moved the problem rather than solved it.

use std::fmt;
use std::sync::Arc;

/// A peer's dialable identity: the hex form of its iroh `EndpointId` (an Ed25519
/// public key). The same string is our own address, shared out of band so a
/// peer can connect back.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PeerId(pub String);

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a transport operation did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// No live session to this peer - dial first, or it has dropped.
    NotConnected(String),
    /// A received frame was not a well-formed envelope.
    MalformedFrame(String),
    /// The transport itself is unusable (e.g. it failed to bind a socket).
    Unavailable(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected(s) => write!(f, "no live session to peer: {s}"),
            Self::MalformedFrame(s) => write!(f, "malformed frame: {s}"),
            Self::Unavailable(s) => write!(f, "transport unavailable: {s}"),
        }
    }
}

impl std::error::Error for TransportError {}

/// Something the network tells us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetEvent {
    /// A frame from a peer: who sent it, and its opaque bytes. What the bytes
    /// mean (which note, which sync message) is decoded a layer up.
    Frame(PeerId, Vec<u8>),
    /// A session with this peer is open; frames can flow both ways. The moment
    /// to run a catch-up, since anything sent before it was dropped.
    Connected(PeerId),
    /// The session with this peer ended.
    Disconnected(PeerId),
}

/// Where a transport delivers what it hears. Production hands events to the
/// sync hub; tests collect them in a vec. Keeping this a callback (not a
/// channel) frees the trait from any runtime/channel type.
pub type InboundSink = Arc<dyn Fn(NetEvent) + Send + Sync>;

/// Operations we need from the peer-to-peer network.
///
/// `dial` and `send` are **non-blocking**: they hand work to background tasks
/// and return at once, so command handlers never await the network. Delivery
/// failures and inbound frames both surface asynchronously (the latter via the
/// [`InboundSink`] given when the transport was built).
pub trait Transport: Send + Sync {
    /// Our own dialable id, to share with a peer so they can connect back.
    fn endpoint_id(&self) -> String;

    /// Begin connecting to a peer. Idempotent: a live session is reused.
    fn dial(&self, peer: &PeerId) -> Result<(), TransportError>;

    /// Enqueue a frame for delivery to an (already dialed) peer.
    fn send(&self, peer: &PeerId, frame: &[u8]) -> Result<(), TransportError>;
}

/// The wire envelope carried by every frame: which note the sync payload belongs
/// to, then the payload itself.
///
/// Layout: `[u16 big-endian note-id length][note-id utf-8][payload]`. Note ids
/// are short (uuid-like), far under `u16::MAX`. Routing lives here, not in the
/// transport, so one connection can carry many notes.
pub fn encode_envelope(note_id: &str, payload: &[u8]) -> Vec<u8> {
    let id = note_id.as_bytes();
    let mut out = Vec::with_capacity(2 + id.len() + payload.len());
    out.extend_from_slice(&(id.len() as u16).to_be_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(payload);
    out
}

/// Inverse of [`encode_envelope`]. Returns the note id and the payload bytes.
pub fn decode_envelope(bytes: &[u8]) -> Result<(String, Vec<u8>), TransportError> {
    if bytes.len() < 2 {
        return Err(TransportError::MalformedFrame("shorter than header".into()));
    }
    let id_len = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
    let rest = &bytes[2..];
    if rest.len() < id_len {
        return Err(TransportError::MalformedFrame("note id truncated".into()));
    }
    let (id_bytes, payload) = rest.split_at(id_len);
    let note_id = std::str::from_utf8(id_bytes)
        .map_err(|_| TransportError::MalformedFrame("note id not utf-8".into()))?
        .to_string();
    Ok((note_id, payload.to_vec()))
}

/// An in-process stand-in for the network, for tests and local wiring.
///
/// Endpoints register an inbound sink under their id; a `send` routes straight
/// into the target's sink, tagged with the sender's id. No sockets, no runtime.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    pub struct FakeNetwork {
        sinks: Arc<Mutex<HashMap<PeerId, InboundSink>>>,
        offline: Arc<Mutex<std::collections::HashSet<PeerId>>>,
    }

    impl FakeNetwork {
        /// Register an endpoint `id` whose inbound frames go to `on_inbound`.
        pub fn endpoint(&self, id: &str, on_inbound: InboundSink) -> FakeTransport {
            self.sinks
                .lock()
                .unwrap()
                .insert(PeerId(id.to_string()), on_inbound);
            FakeTransport {
                id: PeerId(id.to_string()),
                net: self.clone(),
                dialed: Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// Take an endpoint off the network, or put it back.
        pub fn set_offline(&self, id: &str, offline: bool) {
            let mut set = self.offline.lock().unwrap();
            if offline {
                set.insert(PeerId(id.to_string()));
            } else {
                set.remove(&PeerId(id.to_string()));
            }
        }

        /// Can these two endpoints reach each other right now?
        fn linked(&self, a: &PeerId, b: &PeerId) -> bool {
            let offline = self.offline.lock().unwrap();
            !offline.contains(a) && !offline.contains(b)
        }
    }

    pub struct FakeTransport {
        id: PeerId,
        net: FakeNetwork,
        dialed: Arc<Mutex<Vec<PeerId>>>,
    }

    impl FakeTransport {
        /// Peers this transport was asked to dial, in order.
        pub fn dialed(&self) -> Vec<PeerId> {
            self.dialed.lock().unwrap().clone()
        }

        /// End the session with `peer`, as a dropped connection would.
        pub fn hang_up(&self, peer: &PeerId) {
            self.tell_both_ends(peer, NetEvent::Disconnected);
        }

        /// Report a session event to this end (about `peer`) and to `peer`
        /// (about us), when both are on the network.
        fn tell_both_ends(&self, peer: &PeerId, event: fn(PeerId) -> NetEvent) {
            if !self.net.linked(&self.id, peer) {
                return;
            }
            // Clone the sinks out so no lock is held while they run; a sink may
            // well send in response.
            let (mine, theirs) = {
                let sinks = self.net.sinks.lock().unwrap();
                (sinks.get(&self.id).cloned(), sinks.get(peer).cloned())
            };
            if let (Some(mine), Some(theirs)) = (mine, theirs) {
                mine(event(peer.clone()));
                theirs(event(self.id.clone()));
            }
        }
    }

    impl Transport for FakeTransport {
        fn endpoint_id(&self) -> String {
            self.id.0.clone()
        }

        fn dial(&self, peer: &PeerId) -> Result<(), TransportError> {
            self.dialed.lock().unwrap().push(peer.clone());
            self.tell_both_ends(peer, NetEvent::Connected);
            Ok(())
        }

        fn send(&self, peer: &PeerId, frame: &[u8]) -> Result<(), TransportError> {
            if !self.net.linked(&self.id, peer) {
                return Err(TransportError::NotConnected(peer.0.clone()));
            }
            let sink = self
                .net
                .sinks
                .lock()
                .unwrap()
                .get(peer)
                .cloned()
                .ok_or_else(|| TransportError::NotConnected(peer.0.clone()))?;
            sink(NetEvent::Frame(self.id.clone(), frame.to_vec()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeNetwork;
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn envelope_round_trips_note_id_and_payload() {
        let frame = encode_envelope("note-42", b"\x00\x01\x02sync-bytes");
        let (id, payload) = decode_envelope(&frame).unwrap();
        assert_eq!(id, "note-42");
        assert_eq!(payload, b"\x00\x01\x02sync-bytes");
    }

    #[test]
    fn envelope_round_trips_empty_payload() {
        let frame = encode_envelope("n", b"");
        let (id, payload) = decode_envelope(&frame).unwrap();
        assert_eq!(id, "n");
        assert!(payload.is_empty());
    }

    #[test]
    fn decode_rejects_a_frame_shorter_than_its_header() {
        assert!(matches!(
            decode_envelope(&[0x00]),
            Err(TransportError::MalformedFrame(_))
        ));
    }

    #[test]
    fn decode_rejects_a_truncated_note_id() {
        // Header claims a 5-byte id but only 2 bytes follow.
        let bytes = [0x00, 0x05, b'a', b'b'];
        assert!(matches!(
            decode_envelope(&bytes),
            Err(TransportError::MalformedFrame(_))
        ));
    }

    #[test]
    fn decode_rejects_a_non_utf8_note_id() {
        let bytes = [0x00, 0x01, 0xFF];
        assert!(matches!(
            decode_envelope(&bytes),
            Err(TransportError::MalformedFrame(_))
        ));
    }

    fn collector() -> (InboundSink, Arc<Mutex<Vec<NetEvent>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = seen.clone();
        let sink: InboundSink = Arc::new(move |inbound| sink_seen.lock().unwrap().push(inbound));
        (sink, seen)
    }

    #[test]
    fn fake_delivers_a_frame_to_the_target_tagged_with_the_sender() {
        let net = FakeNetwork::default();
        let (sink_b, seen_b) = collector();
        let a = net.endpoint("A", collector().0);
        let _b = net.endpoint("B", sink_b);

        a.send(&PeerId("B".into()), b"hello").unwrap();

        let seen = seen_b.lock().unwrap();
        assert_eq!(*seen, [NetEvent::Frame(PeerId("A".into()), b"hello".to_vec())]);
    }

    // Catch-up runs when a session opens, so both ends must hear about it.
    #[test]
    fn fake_dial_reports_the_new_session_at_both_ends() {
        let net = FakeNetwork::default();
        let (sink_a, seen_a) = collector();
        let (sink_b, seen_b) = collector();
        let a = net.endpoint("A", sink_a);
        let _b = net.endpoint("B", sink_b);

        a.dial(&PeerId("B".into())).unwrap();

        assert_eq!(*seen_a.lock().unwrap(), [NetEvent::Connected(PeerId("B".into()))]);
        assert_eq!(*seen_b.lock().unwrap(), [NetEvent::Connected(PeerId("A".into()))]);
    }

    #[test]
    fn fake_dial_to_nobody_reports_nothing() {
        let net = FakeNetwork::default();
        let (sink_a, seen_a) = collector();
        let a = net.endpoint("A", sink_a);

        a.dial(&PeerId("ghost".into())).unwrap();

        assert!(seen_a.lock().unwrap().is_empty());
    }

    #[test]
    fn fake_hang_up_reports_the_lost_session_at_both_ends() {
        let net = FakeNetwork::default();
        let (sink_a, seen_a) = collector();
        let (sink_b, seen_b) = collector();
        let a = net.endpoint("A", sink_a);
        let _b = net.endpoint("B", sink_b);

        a.hang_up(&PeerId("B".into()));

        assert_eq!(*seen_a.lock().unwrap(), [NetEvent::Disconnected(PeerId("B".into()))]);
        assert_eq!(*seen_b.lock().unwrap(), [NetEvent::Disconnected(PeerId("A".into()))]);
    }

    #[test]
    fn fake_send_to_an_unregistered_peer_is_not_connected() {
        let net = FakeNetwork::default();
        let a = net.endpoint("A", collector().0);
        assert_eq!(
            a.send(&PeerId("ghost".into()), b"x"),
            Err(TransportError::NotConnected("ghost".into()))
        );
    }

    // Offline divergence: both sides edit while apart, then reconnect.
    #[test]
    fn fake_offline_endpoint_neither_sends_nor_receives() {
        let net = FakeNetwork::default();
        let (sink_b, seen_b) = collector();
        let a = net.endpoint("A", collector().0);
        let b = net.endpoint("B", sink_b);

        net.set_offline("A", true);

        assert!(matches!(a.send(&PeerId("B".into()), b"x"), Err(TransportError::NotConnected(_))));
        assert!(matches!(b.send(&PeerId("A".into()), b"x"), Err(TransportError::NotConnected(_))));
        a.dial(&PeerId("B".into())).unwrap();
        assert!(seen_b.lock().unwrap().is_empty(), "no session while offline");
    }

    #[test]
    fn fake_endpoint_back_online_works_again() {
        let net = FakeNetwork::default();
        let (sink_b, seen_b) = collector();
        let a = net.endpoint("A", collector().0);
        let _b = net.endpoint("B", sink_b);
        net.set_offline("A", true);

        net.set_offline("A", false);
        a.send(&PeerId("B".into()), b"x").unwrap();

        assert_eq!(seen_b.lock().unwrap().len(), 1);
    }

    #[test]
    fn fake_records_dialed_peers() {
        let net = FakeNetwork::default();
        let a = net.endpoint("A", collector().0);
        a.dial(&PeerId("B".into())).unwrap();
        a.dial(&PeerId("C".into())).unwrap();
        assert_eq!(a.dialed(), vec![PeerId("B".into()), PeerId("C".into())]);
    }
}
