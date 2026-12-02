use super::apply::{apply, client_signature, mint, Transition};
use super::events::{decode, encode, Event};
use super::tree::{CommitInfo, ObjectStore, StoreError, TreeEntry};
use super::view::Session;
use super::*;
use std::cell::Cell;

#[test]
fn payload_base64_roundtrip_legacy_and_size() {
    for bytes in [
        Vec::new(),
        b"hello".to_vec(),
        (0..=255).collect(),
        vec![255; 4096],
    ] {
        let events = vec![Event::Payload {
            path: ".caos/payload".into(),
            bytes: bytes.clone(),
        }];
        let message = encode(Kind::MessageAppend, &events);
        assert_eq!(
            decode(&message).unwrap(),
            (Kind::MessageAppend, events.clone())
        );
        let mut legacy = serde_json::json!({"events": events});
        assert!(legacy["events"][0]["value"]["bytes"].is_string());
        legacy["events"][0]["value"]["bytes"] = serde_json::json!(bytes);
        let mut old = Kind::MessageAppend.message();
        old.push(b'\n');
        old.extend(canonical::canonical_bytes(&legacy).unwrap());
        assert_eq!(decode(&old).unwrap(), (Kind::MessageAppend, events));
        if bytes.len() == 4096 {
            assert!(
                message.len() < old.len() / 2,
                "{} vs {}",
                message.len(),
                old.len()
            );
        }
    }
}

#[test]
fn malformed_payloads_and_records_are_rejected() {
    for encoded in [serde_json::json!("not base64!"), serde_json::json!([256])] {
        let body = serde_json::json!({"events": [{"event": "payload", "value": {"path": ".caos/payload", "bytes": encoded}}]});
        let mut message = Kind::MessageAppend.message();
        message.push(b'\n');
        message.extend(canonical::canonical_bytes(&body).unwrap());
        assert!(decode(&message).is_err());
    }
    // A deserializable record is still subject to semantic validation.
    let bad = AsyncRecord {
        task: Oid::parse(&"a".repeat(40), "test").unwrap(),
        status: TaskStatus::Pending,
        result: Some(Oid::parse(&"b".repeat(40), "test").unwrap()),
        reason: None,
        target_ref: None,
    };
    assert!(decode(&encode(Kind::MessageAppend, &[Event::Async(bad)])).is_err());
}

struct CountingStore {
    inner: MemoryStore,
    commits: Cell<usize>,
}
impl ObjectStore for CountingStore {
    fn read_blob(&self, oid: &Oid) -> Result<Vec<u8>, StoreError> {
        self.inner.read_blob(oid)
    }
    fn read_tree(&self, oid: &Oid) -> Result<Vec<TreeEntry>, StoreError> {
        self.inner.read_tree(oid)
    }
    fn read_commit(&self, oid: &Oid) -> Result<CommitInfo, StoreError> {
        self.commits.set(self.commits.get() + 1);
        self.inner.read_commit(oid)
    }
    fn write_blob(&mut self, bytes: &[u8]) -> Result<Oid, StoreError> {
        self.inner.write_blob(bytes)
    }
    fn write_tree(&mut self, entries: &[TreeEntry]) -> Result<Oid, StoreError> {
        self.inner.write_tree(entries)
    }
    fn write_commit(&mut self, commit: &CommitInfo) -> Result<Oid, StoreError> {
        self.inner.write_commit(commit)
    }
}

fn legacy_identity(store: &mut CountingStore, head: &Oid) -> Oid {
    let mut info = store.read_commit(head).unwrap();
    let mut value = canonical::parse_canonical(
        &Session::open(store, head)
            .unwrap()
            .snapshot()
            .read(paths::IDENTITY)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    value.as_object_mut().unwrap().remove("fork_source");
    let mut tree = TreeBuilder::from(Some(info.tree));
    tree.put(
        paths::IDENTITY,
        Mode::Blob,
        canonical::canonical_bytes(&value).unwrap(),
    );
    info.tree = tree.build(store).unwrap();
    store.write_commit(&info).unwrap()
}

#[test]
fn identity_uses_metadata_without_walking_history_and_legacy_falls_back() {
    let mut store = CountingStore {
        inner: MemoryStore::new(),
        commits: Cell::new(0),
    };
    let fork = fixtures::golden(&mut store);
    let source = store.read_commit(&fork).unwrap().parents[0].clone();
    let mut root = source.clone();
    loop {
        let info = store.read_commit(&root).unwrap();
        if Kind::parse_message(&info.message).unwrap() == Kind::SessionRoot {
            break;
        }
        root = info.parents[0].clone();
    }
    for (head, expected) in [
        (&source, IdentityKind::Root),
        (
            &fork,
            IdentityKind::Fork {
                source: source.clone(),
            },
        ),
    ] {
        let session = Session::open(&store, head).unwrap();
        store.commits.set(0);
        assert_eq!(session.identity().unwrap().kind, expected);
        assert_eq!(store.commits.get(), 0);
        assert_eq!(
            Session::open_tree(&store, session.tree())
                .unwrap()
                .identity()
                .unwrap()
                .kind,
            expected
        );
    }
    // Descendants inherit the fork marker, rather than looking for the fork commit.
    let transition = Transition::TitleSet {
        title: "descendant".into(),
    };
    let applied = apply(&mut store, Some(&fork), &transition).unwrap();
    let descendant = mint(
        &mut store,
        &fork,
        &applied,
        transition.kind(),
        &client_signature("test", "test@example.com", 1),
    )
    .unwrap();
    let session = Session::open(&store, &descendant).unwrap();
    store.commits.set(0);
    assert_eq!(
        session.identity().unwrap().kind,
        IdentityKind::Fork {
            source: source.clone()
        }
    );
    assert_eq!(store.commits.get(), 0);

    for head in [root, fork] {
        let expected = Session::open(&store, &head).unwrap().identity().unwrap();
        let legacy = legacy_identity(&mut store, &head);
        let session = Session::open(&store, &legacy).unwrap();
        store.commits.set(0);
        assert_eq!(session.identity().unwrap(), expected);
        assert!(store.commits.get() > 0);
        validate_commit(&store, &legacy).unwrap();
    }
}
