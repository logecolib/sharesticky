//! One shared note's Yjs document, kept by the backend, with any number of
//! connections syncing against it: network peers and the note's own window.
//!
//! This is the standard y-sync protocol (y-protocols' `sync` messages, the
//! same bytes the webview's `SyncEngine` speaks), run as a small hub:
//! - SyncStep1 from a connection: reply with SyncStep2 (what it lacks). The
//!   first time we hear from a connection, also send our own SyncStep1, so the
//!   catch-up runs both ways.
//! - SyncStep2 or Update: apply it. If it changed the document, pass the change
//!   on to every *other* connection and mark the document for saving.
//!
//! Passing on only what actually changed the document is what keeps a mesh of
//! three or more machines from bouncing the same update around forever.
//!
//! Pure: no Tauri, no network, no storage. The caller delivers the frames this
//! returns and saves [`NoteDoc::state`] when [`NoteDoc::take_dirty`] says so.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use yrs::encoding::read::Error as ReadError;
use yrs::sync::SyncMessage;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{Doc, ReadTxn, StateVector, Subscription, Transact, Update};

use crate::platform::transport::PeerId;

/// Something syncing with the document.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Conn {
    Peer(PeerId),
    /// The note's own window on this machine.
    Window,
}

/// A frame to deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outbound {
    pub to: Conn,
    pub frame: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// The bytes were not a y-sync message.
    Malformed(String),
    /// The message decoded but its update could not be applied.
    BadUpdate(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(e) => write!(f, "not a sync message: {e}"),
            Self::BadUpdate(e) => write!(f, "could not apply update: {e}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<ReadError> for SyncError {
    fn from(e: ReadError) -> Self {
        Self::Malformed(e.to_string())
    }
}

pub struct NoteDoc {
    doc: Doc,
    greeted: HashSet<Conn>,
    dirty: bool,
    /// Changes the last applied message actually made, as Yjs updates.
    applied: Arc<Mutex<Vec<Vec<u8>>>>,
    _observer: Subscription,
}

impl NoteDoc {
    /// Load a document from its persisted state (empty bytes: a new document).
    pub fn from_state(bytes: &[u8]) -> Result<Self, SyncError> {
        let doc = Doc::new();
        if !bytes.is_empty() {
            let update = Update::decode_v1(bytes)?;
            doc.transact_mut()
                .apply_update(update)
                .map_err(|e| SyncError::BadUpdate(e.to_string()))?;
        }

        // Yjs reports an update only when a transaction really changed the
        // document - new content or new deletions - which is exactly the
        // "did this change anything?" test the hub needs.
        let applied: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let sink = applied.clone();
        let observer = doc
            .observe_update_v1(move |_, event| sink.lock().unwrap().push(event.update.clone()))
            .map_err(|e| SyncError::BadUpdate(e.to_string()))?;

        Ok(Self { doc, greeted: HashSet::new(), dirty: false, applied, _observer: observer })
    }

    /// Open the conversation with `conn`: our SyncStep1.
    pub fn greet(&mut self, conn: Conn) -> Outbound {
        let sv = self.doc.transact().state_vector();
        self.greeted.insert(conn.clone());
        Outbound { to: conn, frame: SyncMessage::SyncStep1(sv).encode_v1() }
    }

    /// Forget that we have greeted `conn`, e.g. because its session ended, so
    /// the next contact runs a full catch-up again.
    pub fn forget(&mut self, conn: &Conn) {
        self.greeted.remove(conn);
    }

    /// Handle one frame from `from`. `others` are the other connections that
    /// should hear about any change it makes.
    pub fn receive(&mut self, from: Conn, frame: &[u8], others: &[Conn]) -> Result<Vec<Outbound>, SyncError> {
        let mut out = Vec::new();
        match SyncMessage::decode_v1(frame)? {
            SyncMessage::SyncStep1(their_state) => {
                let missing = self.doc.transact().encode_state_as_update_v1(&their_state);
                out.push(Outbound { to: from.clone(), frame: SyncMessage::SyncStep2(missing).encode_v1() });
                if !self.greeted.contains(&from) {
                    out.push(self.greet(from));
                }
            }
            SyncMessage::SyncStep2(update) | SyncMessage::Update(update) => {
                for change in self.apply(&update)? {
                    self.dirty = true;
                    let frame = SyncMessage::Update(change).encode_v1();
                    out.extend(
                        others
                            .iter()
                            .filter(|conn| **conn != from)
                            .map(|conn| Outbound { to: conn.clone(), frame: frame.clone() }),
                    );
                }
            }
        }
        Ok(out)
    }

    /// Apply a Yjs update; return the changes it actually made.
    fn apply(&mut self, update: &[u8]) -> Result<Vec<Vec<u8>>, SyncError> {
        let update = Update::decode_v1(update)?;
        self.doc
            .transact_mut()
            .apply_update(update)
            .map_err(|e| SyncError::BadUpdate(e.to_string()))?;
        Ok(std::mem::take(&mut *self.applied.lock().unwrap()))
    }

    /// The whole document, as the bytes we persist in `yjs_state`.
    pub fn state(&self) -> Vec<u8> {
        self.doc.transact().encode_state_as_update_v1(&StateVector::default())
    }

    /// Whether the document changed since the last call.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    #[cfg(test)]
    fn text(&self) -> String {
        use yrs::GetString;
        let fragment = self.doc.get_or_insert_xml_fragment("default");
        fragment.get_string(&self.doc.transact())
    }

    #[cfg(test)]
    fn apply_raw(&self, update: Vec<u8>) {
        let update = Update::decode_v1(&update).unwrap();
        self.doc.transact_mut().apply_update(update).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Generated by the webview's own stack (yjs + y-protocols + y-prosemirror)
    // from a note containing one paragraph, "hello from js". Pinning these
    // keeps the Rust side honest about the bytes the windows actually send.
    const JS_STEP1: &str = "000701ca86bec6020f";
    const JS_STEP2: &str = "013d0103ca86bec6020007010764656661756c7403097061726167726170680700ca86bec60200060400ca86bec602010d68656c6c6f2066726f6d206a7300";
    const JS_UPDATE: &str = "023d0103ca86bec6020007010764656661756c7403097061726167726170680700ca86bec60200060400ca86bec602010d68656c6c6f2066726f6d206a7300";
    const JS_TEXT: &str = "<paragraph>hello from js</paragraph>";
    const RUST_STEP2: &str = "01330103010007010764656661756c7403097061726167726170680700010006040001010f68656c6c6f2066726f6d207275737400";

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn peer(name: &str) -> Conn {
        Conn::Peer(PeerId(name.into()))
    }

    fn empty() -> NoteDoc {
        NoteDoc::from_state(&[]).unwrap()
    }

    /// A document holding the JS note's content.
    fn with_js_note() -> NoteDoc {
        let mut doc = empty();
        doc.receive(Conn::Window, &hex(JS_UPDATE), &[]).unwrap();
        doc.take_dirty();
        doc
    }

    fn kinds(out: &[Outbound]) -> Vec<(Conn, u8)> {
        out.iter().map(|o| (o.to.clone(), o.frame[0])).collect()
    }

    const STEP1: u8 = 0;
    const STEP2: u8 = 1;
    const UPDATE: u8 = 2;

    mod interop_with_the_webview {
        use super::*;

        #[test]
        fn applies_a_step2_from_the_webview() {
            let mut doc = empty();

            doc.receive(peer("a"), &hex(JS_STEP2), &[]).unwrap();

            assert_eq!(doc.text(), JS_TEXT);
        }

        #[test]
        fn applies_a_live_update_from_the_webview() {
            let mut doc = empty();

            doc.receive(Conn::Window, &hex(JS_UPDATE), &[]).unwrap();

            assert_eq!(doc.text(), JS_TEXT);
        }

        /// A note written by `yrs` in the shape TipTap uses: one paragraph.
        /// A fixed client id keeps the bytes stable.
        fn rust_note_frame() -> Vec<u8> {
            use yrs::{Options, XmlElementPrelim, XmlFragment, XmlTextPrelim};
            let doc = Doc::with_options(Options { client_id: yrs::block::ClientID::new(1), ..Options::default() });
            let fragment = doc.get_or_insert_xml_fragment("default");
            {
                let mut txn = doc.transact_mut();
                let paragraph = fragment.insert(&mut txn, 0, XmlElementPrelim::empty("paragraph"));
                paragraph.insert(&mut txn, 0, XmlTextPrelim::new("hello from rust"));
            }
            let state = doc.transact().encode_state_as_update_v1(&StateVector::default());
            SyncMessage::SyncStep2(state).encode_v1()
        }

        // The webview test suite applies these exact bytes (RUST_STEP2 in
        // src/lib/sync-interop.test.ts) and checks the editor sees the text.
        #[test]
        fn produces_the_step2_the_webview_is_tested_against() {
            let hex: String = rust_note_frame().iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex, RUST_STEP2);
        }

        #[test]
        fn answers_a_webview_step1_with_a_step2() {
            let mut doc = with_js_note();
            doc.greet(Conn::Window);

            let out = doc.receive(Conn::Window, &hex(JS_STEP1), &[]).unwrap();

            assert_eq!(kinds(&out), [(Conn::Window, STEP2)]);
        }
    }

    mod handshake {
        use super::*;

        #[test]
        fn greeting_sends_our_step1() {
            let mut doc = empty();

            let out = doc.greet(peer("a"));

            assert_eq!((out.to, out.frame[0]), (peer("a"), STEP1));
        }

        #[test]
        fn first_contact_also_asks_for_what_we_lack() {
            let mut doc = empty();

            let out = doc.receive(peer("a"), &hex(JS_STEP1), &[]).unwrap();

            assert_eq!(kinds(&out), [(peer("a"), STEP2), (peer("a"), STEP1)]);
        }

        // Replying to every step1 with another step1 would ping-pong forever.
        #[test]
        fn a_connection_already_greeted_only_gets_its_answer() {
            let mut doc = empty();
            doc.greet(peer("a"));

            let out = doc.receive(peer("a"), &hex(JS_STEP1), &[]).unwrap();

            assert_eq!(kinds(&out), [(peer("a"), STEP2)]);
        }

        #[test]
        fn a_forgotten_connection_is_greeted_again() {
            let mut doc = empty();
            doc.greet(peer("a"));
            doc.forget(&peer("a"));

            let out = doc.receive(peer("a"), &hex(JS_STEP1), &[]).unwrap();

            assert_eq!(kinds(&out), [(peer("a"), STEP2), (peer("a"), STEP1)]);
        }

        #[test]
        fn two_documents_converge_through_the_handshake() {
            let mut a = with_js_note();
            let mut b = empty();

            // Deliver frames between the two until there is nothing left.
            let mut queue: Vec<(Conn, Outbound)> = vec![(peer("a"), a.greet(peer("b")))];
            while let Some((from, out)) = queue.pop() {
                let (target, sender) = if out.to == peer("b") { (&mut b, from) } else { (&mut a, from) };
                let me = if out.to == peer("b") { peer("b") } else { peer("a") };
                for reply in target.receive(sender, &out.frame, &[]).unwrap() {
                    queue.push((me.clone(), reply));
                }
            }

            assert_eq!(b.text(), JS_TEXT);
        }
    }

    mod changes {
        use super::*;

        #[test]
        fn are_passed_on_to_every_other_connection() {
            let mut doc = empty();

            let out = doc.receive(peer("a"), &hex(JS_UPDATE), &[Conn::Window, peer("b")]).unwrap();

            assert_eq!(kinds(&out), [(Conn::Window, UPDATE), (peer("b"), UPDATE)]);
        }

        #[test]
        fn are_never_sent_back_to_where_they_came_from() {
            let mut doc = empty();

            let out = doc.receive(peer("a"), &hex(JS_UPDATE), &[peer("a"), Conn::Window]).unwrap();

            assert_eq!(kinds(&out), [(Conn::Window, UPDATE)]);
        }

        #[test]
        fn mark_the_document_for_saving() {
            let mut doc = empty();

            doc.receive(peer("a"), &hex(JS_UPDATE), &[]).unwrap();

            assert!(doc.take_dirty());
            assert!(!doc.take_dirty(), "taking the flag clears it");
        }

        // What stops a mesh of three machines bouncing one edit around forever.
        #[test]
        fn an_update_we_already_have_goes_nowhere() {
            let mut doc = with_js_note();

            let out = doc.receive(peer("a"), &hex(JS_UPDATE), &[Conn::Window, peer("b")]).unwrap();

            assert!(out.is_empty());
            assert!(!doc.take_dirty());
        }

        #[test]
        fn a_step2_that_changes_the_document_is_passed_on_as_an_update() {
            let mut doc = empty();

            let out = doc.receive(peer("a"), &hex(JS_STEP2), &[Conn::Window]).unwrap();

            assert_eq!(kinds(&out), [(Conn::Window, UPDATE)]);
        }

        #[test]
        fn a_deletion_is_passed_on() {
            let mut doc = with_js_note();
            let mut other = with_js_note();
            // Delete the paragraph on `other`, then send that change to `doc`.
            let deletion = other.delete_everything();

            let out = doc.receive(peer("a"), &deletion, &[Conn::Window]).unwrap();

            assert_eq!(kinds(&out), [(Conn::Window, UPDATE)]);
            assert_eq!(doc.text(), "");
        }
    }

    mod persistence {
        use super::*;

        #[test]
        fn state_round_trips() {
            let doc = with_js_note();

            let reloaded = NoteDoc::from_state(&doc.state()).unwrap();

            assert_eq!(reloaded.text(), JS_TEXT);
        }

        #[test]
        fn a_new_document_starts_clean() {
            let mut doc = empty();

            assert!(!doc.take_dirty());
            assert_eq!(doc.text(), "");
        }

        #[test]
        fn corrupt_state_is_refused() {
            assert!(NoteDoc::from_state(&[0xFF, 0xFF, 0xFF]).is_err());
        }

        #[test]
        fn a_raw_update_can_seed_a_document() {
            let doc = empty();
            let other = with_js_note();

            doc.apply_raw(other.state());

            assert_eq!(doc.text(), JS_TEXT);
        }
    }

    mod bad_input {
        use super::*;

        #[test]
        fn garbage_is_refused() {
            let mut doc = empty();

            assert!(matches!(doc.receive(peer("a"), &[0x07, 0x01], &[]), Err(SyncError::Malformed(_))));
        }

        #[test]
        fn an_update_that_does_not_decode_is_refused() {
            let mut doc = empty();

            // A well-formed "update" message carrying junk.
            let result = doc.receive(peer("a"), &[UPDATE, 0x03, 0xFF, 0xFF, 0xFF], &[]);

            assert!(result.is_err());
            assert_eq!(doc.text(), "");
        }

        #[test]
        fn errors_explain_themselves() {
            assert!(SyncError::Malformed("eof".into()).to_string().contains("eof"));
            assert!(SyncError::BadUpdate("gap".into()).to_string().contains("gap"));
        }
    }

    impl NoteDoc {
        /// Delete all content locally and return the resulting update frame.
        fn delete_everything(&mut self) -> Vec<u8> {
            use yrs::XmlFragment;
            let before = self.doc.transact().state_vector();
            let fragment = self.doc.get_or_insert_xml_fragment("default");
            {
                let mut txn = self.doc.transact_mut();
                let len = fragment.len(&txn);
                fragment.remove_range(&mut txn, 0, len);
            }
            let update = self.doc.transact().encode_state_as_update_v1(&before);
            // A delete-only change: the state vector does not move, so encode
            // the delete set via a full diff against `before`.
            SyncMessage::Update(update).encode_v1()
        }
    }
}
