//! Receiving a shared note onto this machine.
//!
//! One path, used by the share-code flow today and by email invitations later.
//! It decides what a receipt does to local storage and nothing else: windows,
//! focus and networking stay with the caller, so this is testable anywhere.
//!
//! The rules:
//! - A note we have never seen is created under the sender's id (so both sides
//!   address the same Yjs document), marked shared, and placed on the desktop
//!   the user is looking at.
//! - A shared note we already have is left exactly as it is. Receiving again
//!   must not move it off the desktop the user put it on.
//! - A private note that happens to have the same id is never turned into a
//!   shared one.

use uuid::Uuid;

use crate::platform::desktop_id::usable_desktop;
use crate::storage::repo::{RepoError, Sticky, StickyRepo};

/// The tint a received note starts with, so it stands out from local notes.
const RECEIVED_COLOR: &str = "#c8e6c9";

/// What a receipt did.
#[derive(Debug, Clone, PartialEq)]
pub enum Receipt {
    /// First receipt: the note is new here.
    Created(Sticky),
    /// The note was already here and shared; nothing changed.
    AlreadyHere(Sticky),
}

impl Receipt {
    pub fn sticky(&self) -> &Sticky {
        match self {
            Self::Created(s) | Self::AlreadyHere(s) => s,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReceiveError {
    /// A private note on this machine already uses this id.
    PrivateNoteWithSameId,
    Storage(String),
}

impl std::fmt::Display for ReceiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PrivateNoteWithSameId => {
                write!(f, "a private note on this machine already uses that id")
            }
            Self::Storage(e) => write!(f, "storage error: {e}"),
        }
    }
}

impl std::error::Error for ReceiveError {}

impl From<RepoError> for ReceiveError {
    fn from(e: RepoError) -> Self {
        Self::Storage(e.to_string())
    }
}

/// Receive the shared note `id`.
///
/// `current_desktop` is the desktop the user is looking at, if it is known.
/// An unknown, malformed or null desktop leaves the note unassigned, which the
/// manager shows on every desktop - better than tagging it somewhere unreachable.
pub fn receive<R: StickyRepo + ?Sized>(
    repo: &R,
    id: &str,
    current_desktop: Option<&str>,
    now: i64,
) -> Result<Receipt, ReceiveError> {
    if let Some(existing) = repo.get(id)? {
        return if existing.sharing_tier >= 1 {
            Ok(Receipt::AlreadyHere(existing))
        } else {
            Err(ReceiveError::PrivateNoteWithSameId)
        };
    }

    let desktop_id = current_desktop
        .and_then(|d| usable_desktop(d).ok())
        .unwrap_or_default();

    let sticky = Sticky {
        id: id.to_string(),
        doc_id: Uuid::new_v4().to_string(),
        content: "{}".into(),
        color: RECEIVED_COLOR.into(),
        desktop_id,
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
    repo.create(&sticky)?;
    Ok(Receipt::Created(sticky))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::repo::{test_repo, StickyPatch, WritesFail};

    const NOTE: &str = "7d1c9a8e-4b1f-4c55-9a0e-3f2b6d7e8a91";
    const DESK_A: &str = "{3F9D399E-C0CF-41D2-9743-5A229563DEDA}";
    const DESK_B: &str = "{0EDBDC61-DD54-40A1-B6D9-E36E5BA42B7A}";
    const NULL_DESK: &str = "{00000000-0000-0000-0000-000000000000}";

    fn created(receipt: Result<Receipt, ReceiveError>) -> Sticky {
        match receipt {
            Ok(Receipt::Created(s)) => s,
            other => panic!("expected a new note, got {other:?}"),
        }
    }

    mod first_receipt {
        use super::*;

        #[test]
        fn creates_the_note_under_the_senders_id() {
            let repo = test_repo();

            let sticky = created(receive(&repo, NOTE, Some(DESK_A), 5000));

            assert_eq!(sticky.id, NOTE);
            assert_eq!(repo.get(NOTE).unwrap().as_ref(), Some(&sticky));
        }

        #[test]
        fn marks_the_note_shared() {
            let repo = test_repo();

            let sticky = created(receive(&repo, NOTE, Some(DESK_A), 5000));

            assert_eq!(sticky.sharing_tier, 1);
        }

        #[test]
        fn places_the_note_on_the_desktop_the_user_is_looking_at() {
            let repo = test_repo();

            let sticky = created(receive(&repo, NOTE, Some(DESK_A), 5000));

            assert_eq!(sticky.desktop_id, DESK_A);
        }

        #[test]
        fn leaves_the_note_unassigned_when_the_desktop_is_unknown() {
            let repo = test_repo();

            let sticky = created(receive(&repo, NOTE, None, 5000));

            assert_eq!(sticky.desktop_id, "");
        }

        #[test]
        fn never_places_a_note_on_the_null_desktop() {
            let repo = test_repo();

            let sticky = created(receive(&repo, NOTE, Some(NULL_DESK), 5000));

            assert_eq!(sticky.desktop_id, "");
        }

        #[test]
        fn never_places_a_note_on_a_malformed_desktop() {
            let repo = test_repo();

            let sticky = created(receive(&repo, NOTE, Some("garbage"), 5000));

            assert_eq!(sticky.desktop_id, "");
        }

        #[test]
        fn opens_with_the_received_tint_and_timestamps() {
            let repo = test_repo();

            let sticky = created(receive(&repo, NOTE, Some(DESK_A), 5000));

            assert_eq!(sticky.color, RECEIVED_COLOR);
            assert_eq!(sticky.is_open, 1);
            assert_eq!((sticky.created_at, sticky.updated_at), (5000, 5000));
        }
    }

    mod repeat_receipt {
        use super::*;

        #[test]
        fn returns_the_existing_note_unchanged() {
            let repo = test_repo();
            let first = created(receive(&repo, NOTE, Some(DESK_A), 5000));

            let again = receive(&repo, NOTE, Some(DESK_A), 9000).unwrap();

            assert_eq!(again, Receipt::AlreadyHere(first));
        }

        #[test]
        fn does_not_retag_a_note_the_user_moved_elsewhere() {
            let repo = test_repo();
            created(receive(&repo, NOTE, Some(DESK_A), 5000));
            let moved = StickyPatch { desktop_id: Some(DESK_B.into()), ..Default::default() };
            repo.update(NOTE, &moved, false).unwrap();

            // Received again while the user is looking at desktop A.
            let again = receive(&repo, NOTE, Some(DESK_A), 9000).unwrap();

            assert_eq!(again.sticky().desktop_id, DESK_B);
            assert_eq!(repo.get(NOTE).unwrap().unwrap().desktop_id, DESK_B);
        }
    }

    mod private_note_with_the_same_id {
        use super::*;

        fn private_note() -> Sticky {
            Sticky {
                id: NOTE.into(),
                doc_id: "doc".into(),
                content: "{}".into(),
                color: "#fff9c4".into(),
                desktop_id: DESK_B.into(),
                position_x: 0.0,
                position_y: 0.0,
                width: 250.0,
                height: 200.0,
                pinned: 0,
                is_open: 1,
                sharing_tier: 0,
                share_key: String::new(),
                created_at: 1000,
                updated_at: 1000,
            }
        }

        #[test]
        fn is_rejected() {
            let repo = test_repo();
            repo.create(&private_note()).unwrap();

            let result = receive(&repo, NOTE, Some(DESK_A), 5000);

            assert_eq!(result, Err(ReceiveError::PrivateNoteWithSameId));
        }

        #[test]
        fn is_never_turned_into_a_shared_note() {
            let repo = test_repo();
            repo.create(&private_note()).unwrap();

            let _ = receive(&repo, NOTE, Some(DESK_A), 5000);

            assert_eq!(repo.get(NOTE).unwrap(), Some(private_note()));
        }
    }

    #[test]
    fn reports_a_note_that_could_not_be_saved() {
        let repo = WritesFail(test_repo());

        let result = receive(&repo, NOTE, Some(DESK_A), 5000);

        assert!(matches!(result, Err(ReceiveError::Storage(e)) if e.contains("disk full")));
    }

    #[test]
    fn errors_explain_themselves() {
        assert!(ReceiveError::PrivateNoteWithSameId.to_string().contains("private"));
        assert!(ReceiveError::Storage("disk".into()).to_string().contains("disk"));
    }
}
