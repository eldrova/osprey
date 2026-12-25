//! Storage for secrets and paired peers.
//!
//! Each app supplies a `SecretStore` that protects the private key (Keychain on
//! macOS, DPAPI on Windows). `PeerStore` persists paired devices; `JsonPeerStore`
//! is the file implementation both apps share.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::wire::Os;

/// Errors from the secret and peer stores.
#[derive(Debug)]
pub enum StoreError {
    /// Reading or writing the backing file failed.
    Io(io::Error),
    /// Stored data is malformed, or a record breaks a rule. Nothing is written.
    Format(String),
    /// The platform protection API failed, for example Keychain or DPAPI.
    Platform(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Io(err) => write!(f, "store I/O failed: {err}"),
            StoreError::Format(msg) => write!(f, "store data is invalid: {msg}"),
            StoreError::Platform(msg) => write!(f, "platform protection failed: {msg}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Io(err) => Some(err),
            StoreError::Format(_) | StoreError::Platform(_) => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(err: io::Error) -> Self {
        StoreError::Io(err)
    }
}

/// Protected storage for named secret values, such as the identity private key.
///
/// Implementations must not write the values to plain files. Values are opaque bytes.
pub trait SecretStore {
    /// Returns the value saved under `name`, or `None` when nothing is saved.
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError>;

    /// Saves `value` under `name`, replacing any previous value.
    fn set(&mut self, name: &str, value: &[u8]) -> Result<(), StoreError>;
}

/// A `SecretStore` held in memory. For tests only: nothing is protected or persisted.
#[derive(Clone, Default)]
pub struct MemorySecretStore {
    values: BTreeMap<String, Vec<u8>>,
}

impl SecretStore for MemorySecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.values.get(name).cloned())
    }

    fn set(&mut self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        self.values.insert(name.to_owned(), value.to_vec());
        Ok(())
    }
}

/// Seals and opens secret bytes for `ProtectedFileStore`: DPAPI on Windows, a stand-in in
/// tests. A sealed value must be useless without the platform's key.
pub trait Protector {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, StoreError>;
    /// Fails on a value this protector did not seal, or one that was changed.
    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>, StoreError>;
}

/// The longest secret name `ProtectedFileStore` takes.
const SECRET_NAME_LIMIT: usize = 64;
/// What follows a secret's name in its file name.
const SEALED_EXTENSION: &str = ".sealed";

/// A `SecretStore` that keeps each value sealed by a `Protector` in a file of its own in one
/// folder, `<name>.sealed`. The Windows app's store, with DPAPI.
///
/// Only a missing file reads as nothing saved. Any other read error, and a value that does not
/// open, is an error, as the macOS Keychain store treats every status but not-found: a read
/// that quietly gave nothing would make a new identity and lose every pairing. A file that does
/// not open is never replaced. Each write goes to `<file>.tmp` and is renamed over the file.
pub struct ProtectedFileStore<P> {
    dir: PathBuf,
    protector: P,
}

impl<P: Protector> ProtectedFileStore<P> {
    /// Keeps its files in `dir`, which the first write creates.
    pub fn new(dir: impl Into<PathBuf>, protector: P) -> Self {
        Self {
            dir: dir.into(),
            protector,
        }
    }

    /// The file for `name`. Names are short and plain, so one cannot reach outside `dir`.
    fn path(&self, name: &str) -> Result<PathBuf, StoreError> {
        let plain = !name.is_empty()
            && name.len() <= SECRET_NAME_LIMIT
            && !name.starts_with('.')
            && name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'));
        if !plain {
            return Err(StoreError::Format("secret name is not a plain name".to_owned()));
        }
        Ok(self.dir.join(format!("{name}{SEALED_EXTENSION}")))
    }
}

impl<P: Protector> SecretStore for ProtectedFileStore<P> {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let sealed = match fs::read(self.path(name)?) {
            Ok(sealed) => sealed,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(StoreError::Io(err)),
        };
        self.protector.unprotect(&sealed).map(Some)
    }

    fn set(&mut self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        let path = self.path(name)?;
        let sealed = self.protector.protect(value)?;
        fs::create_dir_all(&self.dir)?;
        let mut tmp_name = path.clone().into_os_string();
        tmp_name.push(".tmp");
        let tmp_path = PathBuf::from(tmp_name);
        let mut tmp = fs::File::create(&tmp_path)?;
        tmp.write_all(&sealed)?;
        tmp.sync_all()?;
        drop(tmp);
        fs::rename(&tmp_path, &path)?;
        Ok(())
    }
}

/// A paired device. The device id is the pinned certificate fingerprint (FR-6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    /// 64 lowercase hex characters: the SHA-256 of the peer's certificate DER.
    pub device_id: String,
    /// The name the peer sent in `DiscoverResponse`.
    pub name: String,
    pub os: Os,
    /// Auto-accept for this device (FR-8). Off unless the user turns it on.
    #[serde(default)]
    pub auto_accept: bool,
    /// This device may control this one's keyboard and mouse (section 5.11). Off unless the
    /// user turns it on. Builds before control ignore the field and keep it on a rewrite only
    /// if they write the record back unchanged, so a downgrade may turn it off.
    #[serde(default)]
    pub allow_control: bool,
    /// The name a person on this device gave the peer, shown here in place of `name`. It never
    /// leaves this device. A new pairing starts without one, as it starts with auto-accept off.
    /// Builds before it drop the field when they rewrite the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
}

impl Peer {
    /// What this device shows for the peer: the name a person gave it, or the peer's own.
    pub fn shown_name(&self) -> &str {
        self.custom_name.as_deref().unwrap_or(&self.name)
    }
}

/// Persistent set of paired peers, keyed by device id.
pub trait PeerStore {
    /// Returns every paired peer, ordered by device id.
    fn list(&self) -> Result<Vec<Peer>, StoreError>;

    /// Returns the peer with `device_id`, or `None` when it is not paired.
    fn get(&self, device_id: &str) -> Result<Option<Peer>, StoreError>;

    /// Adds the peer, or replaces the record with the same device id.
    fn put(&mut self, peer: Peer) -> Result<(), StoreError>;

    /// Removes the peer. Removing a device that is not paired does nothing.
    fn remove(&mut self, device_id: &str) -> Result<(), StoreError>;
}

const PEER_FILE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct PeerFile {
    version: u32,
    peers: Vec<Peer>,
}

/// A `PeerStore` kept in one JSON file.
///
/// A missing file means no paired peers. A file that cannot be parsed is an error,
/// and it is never overwritten, so pairings are not lost silently. Each change is
/// written to `<path>.tmp` and renamed over the file.
pub struct JsonPeerStore {
    path: PathBuf,
    peers: BTreeMap<String, Peer>,
}

impl JsonPeerStore {
    /// Opens the store at `path`, reading the file when it exists.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    path,
                    peers: BTreeMap::new(),
                });
            }
            Err(err) => return Err(StoreError::Io(err)),
        };

        let file: PeerFile =
            serde_json::from_str(&text).map_err(|err| StoreError::Format(err.to_string()))?;
        if file.version != PEER_FILE_VERSION {
            return Err(StoreError::Format(format!(
                "unsupported peer file version {}",
                file.version
            )));
        }

        let mut peers = BTreeMap::new();
        for peer in file.peers {
            validate_device_id(&peer.device_id)?;
            if peers.insert(peer.device_id.clone(), peer).is_some() {
                return Err(StoreError::Format("duplicate device id".to_owned()));
            }
        }
        Ok(Self { path, peers })
    }

    /// Writes `peers` to the file, replacing it only after the temp file is complete.
    fn persist(&self, peers: &BTreeMap<String, Peer>) -> Result<(), StoreError> {
        let file = PeerFile {
            version: PEER_FILE_VERSION,
            peers: peers.values().cloned().collect(),
        };
        let mut bytes =
            serde_json::to_vec_pretty(&file).map_err(|err| StoreError::Format(err.to_string()))?;
        bytes.push(b'\n');

        if let Some(dir) = self.path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let mut tmp_name = self.path.clone().into_os_string();
        tmp_name.push(".tmp");
        let tmp_path = PathBuf::from(tmp_name);

        let mut tmp = fs::File::create(&tmp_path)?;
        tmp.write_all(&bytes)?;
        tmp.sync_all()?;
        drop(tmp);
        fs::rename(&tmp_path, &self.path)?;
        Ok(())
    }
}

impl PeerStore for JsonPeerStore {
    fn list(&self) -> Result<Vec<Peer>, StoreError> {
        Ok(self.peers.values().cloned().collect())
    }

    fn get(&self, device_id: &str) -> Result<Option<Peer>, StoreError> {
        Ok(self.peers.get(device_id).cloned())
    }

    fn put(&mut self, peer: Peer) -> Result<(), StoreError> {
        validate_device_id(&peer.device_id)?;
        let mut next = self.peers.clone();
        next.insert(peer.device_id.clone(), peer);
        self.persist(&next)?;
        self.peers = next;
        Ok(())
    }

    fn remove(&mut self, device_id: &str) -> Result<(), StoreError> {
        if !self.peers.contains_key(device_id) {
            return Ok(());
        }
        let mut next = self.peers.clone();
        next.remove(device_id);
        self.persist(&next)?;
        self.peers = next;
        Ok(())
    }
}

/// Checks the device id form: 64 lowercase hex characters.
fn validate_device_id(device_id: &str) -> Result<(), StoreError> {
    let valid = device_id.len() == 64
        && device_id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if valid {
        Ok(())
    } else {
        Err(StoreError::Format(
            "device id must be 64 lowercase hex characters".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("osprey-core-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn peer(digit: char, name: &str) -> Peer {
        Peer {
            device_id: digit.to_string().repeat(64),
            name: name.to_owned(),
            os: Os::Windows,
            auto_accept: false,
            allow_control: false,
            custom_name: None,
        }
    }

    #[test]
    fn a_custom_name_round_trips_and_is_left_out_when_unset() {
        let dir = scratch_dir("custom-name");
        let path = dir.join("peers.json");
        let mut store = JsonPeerStore::open(&path).unwrap();
        store.put(peer('a', "Desk")).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("custom_name"), "{text}");
        let mut named = peer('b', "Desk");
        named.custom_name = Some("Office".to_owned());
        store.put(named.clone()).unwrap();
        let store = JsonPeerStore::open(&path).unwrap();
        assert_eq!(store.get(&named.device_id).unwrap(), Some(named.clone()));
        assert_eq!(named.shown_name(), "Office");
        assert_eq!(peer('a', "Desk").shown_name(), "Desk");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_secret_store_round_trips_values() {
        let mut store = MemorySecretStore::default();
        assert_eq!(store.get("key").unwrap(), None);
        store.set("key", b"value").unwrap();
        assert_eq!(store.get("key").unwrap().as_deref(), Some(&b"value"[..]));
        store.set("key", b"next").unwrap();
        assert_eq!(store.get("key").unwrap().as_deref(), Some(&b"next"[..]));
    }

    /// Stands in for DPAPI: a tag in front and every byte flipped, so a test can see that no
    /// plain value reaches the disk and that a changed file does not open.
    struct Flip;

    const TAG: &[u8] = b"SEALED:";

    impl Protector for Flip {
        fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, StoreError> {
            Ok(TAG.iter().copied().chain(plain.iter().map(|b| !b)).collect())
        }

        fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>, StoreError> {
            let body = sealed
                .strip_prefix(TAG)
                .ok_or_else(|| StoreError::Platform("not sealed here".to_owned()))?;
            Ok(body.iter().map(|b| !b).collect())
        }
    }

    /// A protector that cannot seal, as DPAPI with no user profile loaded.
    struct Refuses;

    impl Protector for Refuses {
        fn protect(&self, _: &[u8]) -> Result<Vec<u8>, StoreError> {
            Err(StoreError::Platform("refused".to_owned()))
        }

        fn unprotect(&self, _: &[u8]) -> Result<Vec<u8>, StoreError> {
            Err(StoreError::Platform("refused".to_owned()))
        }
    }

    #[test]
    fn protected_store_round_trips_sealed_values_across_reopen() {
        let dir = scratch_dir("sealed-round-trip");
        let mut store = ProtectedFileStore::new(dir.join("secrets"), Flip);
        assert_eq!(store.get("identity.key").unwrap(), None, "a missing file is nothing saved");
        store.set("identity.key", b"private key bytes").unwrap();
        store.set("identity.key", b"newer bytes").unwrap();

        let file = dir.join("secrets").join("identity.key.sealed");
        let on_disk = fs::read(&file).unwrap();
        assert!(on_disk.starts_with(TAG), "the file holds what the protector sealed");
        assert!(!on_disk.windows(5).any(|w| w == b"newer"), "no plain value on disk");
        assert!(!dir.join("secrets").join("identity.key.sealed.tmp").exists());

        let reopened = ProtectedFileStore::new(dir.join("secrets"), Flip);
        assert_eq!(reopened.get("identity.key").unwrap().as_deref(), Some(&b"newer bytes"[..]));
        assert_eq!(reopened.get("identity.cert").unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn protected_store_fails_on_a_value_that_does_not_open_and_keeps_it() {
        let dir = scratch_dir("sealed-corrupt");
        let file = dir.join("identity.key.sealed");
        fs::write(&file, b"changed by someone").unwrap();
        let store = ProtectedFileStore::new(&dir, Flip);
        assert!(matches!(store.get("identity.key"), Err(StoreError::Platform(_))));
        assert_eq!(fs::read(&file).unwrap(), b"changed by someone");

        // A new identity is never made over it.
        let mut store = store;
        assert!(crate::identity::Identity::load_or_create(&mut store).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"changed by someone");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn protected_store_read_errors_other_than_missing_are_errors() {
        let dir = scratch_dir("sealed-unreadable");
        // A folder where the file should be reads as an error, not as nothing saved.
        fs::create_dir_all(dir.join("identity.key.sealed")).unwrap();
        let store = ProtectedFileStore::new(&dir, Flip);
        assert!(matches!(store.get("identity.key"), Err(StoreError::Io(_))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn protected_store_writes_nothing_when_sealing_fails() {
        let dir = scratch_dir("sealed-refused");
        let mut store = ProtectedFileStore::new(dir.join("secrets"), Refuses);
        assert!(matches!(store.set("identity.key", b"x"), Err(StoreError::Platform(_))));
        assert!(!dir.join("secrets").exists());
        assert!(crate::identity::Identity::load_or_create(&mut store).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn protected_store_refuses_names_that_are_not_plain() {
        let dir = scratch_dir("sealed-names");
        let mut store = ProtectedFileStore::new(&dir, Flip);
        for name in ["", "../x", "a/b", "a\\b", ".hidden", "Upper", "a b", &"a".repeat(65)] {
            assert!(matches!(store.get(name), Err(StoreError::Format(_))), "{name:?}");
            assert!(matches!(store.set(name, b"v"), Err(StoreError::Format(_))), "{name:?}");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_peer_file_means_no_peers() {
        let dir = scratch_dir("peers-missing");
        let store = JsonPeerStore::open(dir.join("peers.json")).unwrap();
        assert!(store.list().unwrap().is_empty());
        assert_eq!(store.get(&"a".repeat(64)).unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_persists_across_reopen() {
        let dir = scratch_dir("peers-put");
        let path = dir.join("peers.json");
        let mut store = JsonPeerStore::open(&path).unwrap();
        store.put(peer('b', "Desk PC")).unwrap();
        store.put(peer('a', "Studio Mac")).unwrap();

        let reopened = JsonPeerStore::open(&path).unwrap();
        let listed = reopened.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].device_id, "a".repeat(64), "ordered by device id");
        assert_eq!(listed[0].name, "Studio Mac");
        assert_eq!(listed[0].os, Os::Windows);
        assert_eq!(reopened.get(&"b".repeat(64)).unwrap().unwrap().name, "Desk PC");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_replaces_the_record_with_the_same_id() {
        let dir = scratch_dir("peers-replace");
        let path = dir.join("peers.json");
        let mut store = JsonPeerStore::open(&path).unwrap();
        store.put(peer('a', "Old name")).unwrap();
        store.put(peer('a', "New name")).unwrap();
        let reopened = JsonPeerStore::open(&path).unwrap();
        let listed = reopened.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "New name");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_persists_across_reopen() {
        let dir = scratch_dir("peers-remove");
        let path = dir.join("peers.json");
        let mut store = JsonPeerStore::open(&path).unwrap();
        store.put(peer('a', "Studio Mac")).unwrap();
        store.put(peer('b', "Desk PC")).unwrap();
        store.remove(&"a".repeat(64)).unwrap();
        store.remove(&"c".repeat(64)).unwrap();

        let reopened = JsonPeerStore::open(&path).unwrap();
        let listed = reopened.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].device_id, "b".repeat(64));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_rejects_a_malformed_device_id_and_writes_nothing() {
        let dir = scratch_dir("peers-bad-id");
        let path = dir.join("peers.json");
        let mut store = JsonPeerStore::open(&path).unwrap();
        let bad = Peer {
            device_id: "ABC".to_owned(),
            ..peer('a', "x")
        };
        assert!(matches!(store.put(bad), Err(StoreError::Format(_))));
        assert!(store.list().unwrap().is_empty());
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_an_error_and_is_left_untouched() {
        let dir = scratch_dir("peers-corrupt");
        let path = dir.join("peers.json");
        fs::write(&path, b"{not json").unwrap();
        assert!(matches!(
            JsonPeerStore::open(&path),
            Err(StoreError::Format(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), b"{not json");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_file_version_is_an_error() {
        let dir = scratch_dir("peers-version");
        let path = dir.join("peers.json");
        fs::write(&path, br#"{"version":2,"peers":[]}"#).unwrap();
        assert!(matches!(
            JsonPeerStore::open(&path),
            Err(StoreError::Format(_))
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_accept_defaults_to_off_when_absent() {
        let dir = scratch_dir("peers-default");
        let path = dir.join("peers.json");
        let id = "d".repeat(64);
        fs::write(
            &path,
            format!(
                r#"{{"version":1,"peers":[{{"device_id":"{id}","name":"Desk PC","os":"windows"}}]}}"#
            ),
        )
        .unwrap();
        let store = JsonPeerStore::open(&path).unwrap();
        assert!(!store.get(&id).unwrap().unwrap().auto_accept);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_temp_file_is_left_after_a_write() {
        let dir = scratch_dir("peers-tmp");
        let path = dir.join("peers.json");
        let mut store = JsonPeerStore::open(&path).unwrap();
        store.put(peer('a', "Studio Mac")).unwrap();
        assert!(path.exists());
        assert!(!dir.join("peers.json.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
