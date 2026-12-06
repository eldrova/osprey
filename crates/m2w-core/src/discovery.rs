//! DNS-SD discovery rules of `docs/protocol.md` section 1, for the Windows app.
//!
//! Pure logic with no OS calls and no `cfg`, so the Mac tests hold for Windows. The Windows layer
//! feeds it what `DnsServiceBrowse` and `DnsServiceResolve` report and what the engine's look-ups
//! answer, and it says which look-ups to start and which devices to show. It follows the macOS
//! app's `PeerTable.swift` and `DeviceDirectory.swift`, so both apps treat a record alike.
//!
//! A TXT record proves nothing. A device reaches the list only once a look-up has checked its
//! certificate against the TXT `id`, and a paired device found at its last known address only
//! once its whole device id matched.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::engine::{Engine, Event, LookUpRequest};
use crate::identity::ADVERTISED_ID_LEN;
use crate::store::{Peer, StoreError};
use crate::wire::{Os, Trust};

/// The DNS-SD service type.
pub const SERVICE_TYPE: &str = "_mac2win._tcp";

/// The only domain the apps browse and register in.
pub const DOMAIN: &str = "local";

/// The protocol version this build advertises in `v`.
pub const CURRENT_VERSION: u64 = 1;

/// Any device on the network can advertise, and each new peer costs a connection and a thread in
/// the core, so the list has a limit far above a home network. The same as `PeerTable.limit`.
pub const PEER_LIMIT: usize = 64;

/// The most service instances the browse bookkeeping holds, resolved or not. Each one can start
/// a resolve, so a flood of records stops here.
pub const INSTANCE_LIMIT: usize = 4 * PEER_LIMIT;

/// The longest host a resolve may report, in bytes. A DNS name is at most 253.
const HOST_LIMIT: usize = 255;

/// The name to browse: `_mac2win._tcp.local`.
pub fn browse_name() -> String {
    format!("{SERVICE_TYPE}.{DOMAIN}")
}

/// The full instance name this device registers. The instance is the advertised id, because the
/// default would be the computer name, which FR-3 keeps off the network.
pub fn instance_name(advertised_id: &str) -> String {
    format!("{advertised_id}.{SERVICE_TYPE}.{DOMAIN}")
}

/// True for a full instance name of this service type, such as one a browse reports. DNS names
/// compare without case.
pub fn is_instance_name(name: &str) -> bool {
    let suffix = format!(".{SERVICE_TYPE}.{DOMAIN}");
    let name = name.strip_suffix('.').unwrap_or(name);
    name.len() > suffix.len()
        && name.is_char_boundary(name.len() - suffix.len())
        && name[name.len() - suffix.len()..].eq_ignore_ascii_case(&suffix)
}

/// The text form of an IPv4 address as Windows hands it over: a `u32` holding the four bytes in
/// network order, so its first byte in memory is the first part of the address.
pub fn ipv4_text(network_order: u32) -> String {
    Ipv4Addr::from(network_order.to_ne_bytes()).to_string()
}

fn is_advertised_id(text: &str) -> bool {
    text.len() == ADVERTISED_ID_LEN && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_device_id(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The advertised id of a device id: its first 16 characters.
pub fn advertised_id(device_id: &str) -> Option<&str> {
    is_device_id(device_id).then(|| &device_id[..ADVERTISED_ID_LEN])
}

/// The TXT `vis` value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    /// `e`: the 10-minute visible mode is on.
    Everyone,
    /// `p`: paired devices only.
    Paired,
}

impl Visibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Visibility::Everyone => "e",
            Visibility::Paired => "p",
        }
    }

    fn parse(text: &str) -> Option<Visibility> {
        match text {
            "e" => Some(Visibility::Everyone),
            "p" => Some(Visibility::Paired),
            _ => None,
        }
    }
}

/// The TXT record: `v`, `id` and `vis`, and nothing that names the device (FR-3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceRecord {
    pub version: u64,
    pub id: String,
    pub visibility: Visibility,
}

impl ServiceRecord {
    /// This build's record for `advertised_id`.
    pub fn new(advertised_id: &str, visibility: Visibility) -> ServiceRecord {
        ServiceRecord {
            version: CURRENT_VERSION,
            id: advertised_id.to_owned(),
            visibility,
        }
    }

    /// None when the record is not one of ours. The rules are `ServiceRecord.init?(txt:)` in
    /// `PeerTable.swift`: `v` is decimal digits for a number from 1 up to the largest signed
    /// 64-bit value, `id` is 16 lowercase hex characters, `vis` is `e` or `p`. Keys match
    /// exactly, and other keys are ignored. A key that comes twice counts the first time
    /// (RFC 6763 section 6.4), and a key with no `=` has no value, so it fails the check.
    pub fn from_pairs<'a>(
        pairs: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    ) -> Option<ServiceRecord> {
        let mut v = None;
        let mut id = None;
        let mut vis = None;
        for (key, value) in pairs {
            let slot = match key {
                "v" => &mut v,
                "id" => &mut id,
                "vis" => &mut vis,
                _ => continue,
            };
            if slot.is_none() {
                *slot = Some(value);
            }
        }
        let v = v??;
        let id = id??;
        let visibility = Visibility::parse(vis??)?;
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) || !is_advertised_id(id) {
            return None;
        }
        // Swift's `Int(v)` is 64-bit and signed, so a larger number is no record there either.
        let version = v.parse::<i64>().ok().filter(|version| *version > 0)?;
        Some(ServiceRecord {
            version: version.unsigned_abs(),
            id: id.to_owned(),
            visibility,
        })
    }

    /// The same from the TXT strings of a DNS record, each `key=value`, split at the first `=`.
    pub fn from_strings<'a>(entries: impl IntoIterator<Item = &'a str>) -> Option<ServiceRecord> {
        ServiceRecord::from_pairs(entries.into_iter().filter(|entry| !entry.is_empty()).map(
            |entry| match entry.split_once('=') {
                Some((key, value)) => (key, Some(value)),
                None => (entry, None),
            },
        ))
    }

    /// The keys and values to advertise, in this order.
    pub fn pairs(&self) -> [(&'static str, String); 3] {
        [
            ("v", self.version.to_string()),
            ("id", self.id.clone()),
            ("vis", self.visibility.as_str().to_owned()),
        ]
    }
}

/// Where a resolve found a service, or where a paired device was last found.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

impl Target {
    /// None for what no look-up could use: no host, a host too long or with a control
    /// character, or port 0.
    pub fn new(host: &str, port: u16) -> Option<Target> {
        let usable = !host.is_empty()
            && host.len() <= HOST_LIMIT
            && !host.chars().any(char::is_control)
            && port != 0;
        usable.then(|| Target { host: host.to_owned(), port })
    }
}

/// One resolved service: its full instance name, its TXT pairs and where it listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowsedService {
    pub instance: String,
    pub txt: Vec<(String, Option<String>)>,
    pub target: Target,
}

/// A service whose record is ours, keyed by the TXT `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowsedPeer {
    pub instance: String,
    pub record: ServiceRecord,
    pub target: Target,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerChange {
    Added(BrowsedPeer),
    Changed(BrowsedPeer),
    Removed(BrowsedPeer),
}

/// Turns the browse's whole list of services into peers, keyed by the TXT `id`, as
/// `PeerTable.swift` does.
///
/// A device can appear once per network interface, or with a stale instance after a crash, so
/// one id can have several services and leaves only with the last of them.
#[derive(Clone, Debug)]
pub struct PeerTable {
    own_id: String,
    /// The advertised ids of paired devices. They come first of all, because records cost
    /// nothing to fake and the limit must not keep a real device off the list.
    preferred: BTreeSet<String>,
    /// Instances whose look-up proved the device behind their id. Among instances of one id,
    /// one whose first label is the id comes first, then a proven one, then the first by name.
    proven: BTreeSet<String>,
    peers: BTreeMap<String, BrowsedPeer>,
}

/// True when the first label of `instance`, a browse key, is `id`. The instance name is the
/// advertised id (`docs/protocol.md` section 1), unless DNS-SD renamed it for a conflict.
fn named_for(instance: &str, id: &str) -> bool {
    instance.as_bytes().get(..id.len()) == Some(id.as_bytes())
        && instance.as_bytes().get(id.len()) == Some(&b'.')
}

impl PeerTable {
    pub fn new(own_id: &str) -> PeerTable {
        PeerTable {
            own_id: own_id.to_owned(),
            preferred: BTreeSet::new(),
            proven: BTreeSet::new(),
            peers: BTreeMap::new(),
        }
    }

    pub fn prefer(&mut self, ids: BTreeSet<String>) {
        self.preferred = ids;
    }

    /// The instances a look-up proved, for the order among instances of one id.
    pub fn prove(&mut self, instances: BTreeSet<String>) {
        self.proven = instances;
    }

    pub fn peers(&self) -> &BTreeMap<String, BrowsedPeer> {
        &self.peers
    }

    /// Replaces the list with `services`, the browse's whole current result.
    pub fn update(&mut self, services: &[BrowsedService]) -> Vec<PeerChange> {
        let mut ordered: Vec<BrowsedPeer> = services
            .iter()
            .filter_map(|service| {
                let record = ServiceRecord::from_pairs(
                    service.txt.iter().map(|(key, value)| (key.as_str(), value.as_deref())),
                )?;
                (record.id != self.own_id).then(|| BrowsedPeer {
                    instance: service.instance.clone(),
                    record,
                    target: service.target.clone(),
                })
            })
            .collect();
        // Paired first, then known peers, so a flood of new ones cannot push a device off the
        // list. Among instances of one id, a record costs nothing to fake, so the one named for
        // the id and then a proven one go before the name order. A stable sort keeps the
        // browse's order among equal names.
        ordered.sort_by(|first, second| {
            let key = |peer: &BrowsedPeer| {
                (
                    !self.preferred.contains(&peer.record.id),
                    !self.peers.contains_key(&peer.record.id),
                    !named_for(&peer.instance, &peer.record.id),
                    !self.proven.contains(&peer.instance),
                )
            };
            (key(first), &first.instance).cmp(&(key(second), &second.instance))
        });
        let mut found: BTreeMap<String, BrowsedPeer> = BTreeMap::new();
        for peer in ordered {
            if found.contains_key(&peer.record.id) {
                continue;
            }
            if found.len() >= PEER_LIMIT {
                break;
            }
            found.insert(peer.record.id.clone(), peer);
        }

        let ids: BTreeSet<&String> = self.peers.keys().chain(found.keys()).collect();
        let changes = ids
            .into_iter()
            .filter_map(|id| match (self.peers.get(id), found.get(id)) {
                (None, Some(new)) => Some(PeerChange::Added(new.clone())),
                (Some(old), None) => Some(PeerChange::Removed(old.clone())),
                (Some(old), Some(new)) if old != new => Some(PeerChange::Changed(new.clone())),
                _ => None,
            })
            .collect();
        self.peers = found;
        changes
    }
}

#[derive(Clone, Debug, Default)]
struct Instance {
    service: Option<BrowsedService>,
    resolving: bool,
    /// Resolves that failed since the last one that answered.
    failures: u8,
}

/// An instance that never resolved goes after this many failed resolves, so records that lead
/// nowhere do not hold places for good.
const RESOLVE_FAILURES: u8 = 2;

/// What `Browse::found` decided.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Start a resolve of the instance now.
    pub resolve: bool,
    /// The list of services changed, because a resolved instance made room for this one.
    pub changed: bool,
}

/// One key per instance, however a record spells it: DNS names compare without case, and a
/// trailing dot is the same name.
fn instance_key(instance: &str) -> String {
    instance.strip_suffix('.').unwrap_or(instance).to_ascii_lowercase()
}

/// The browse's instances and what their resolves said. A browse names an instance and nothing
/// else, so each one is resolved for its TXT record, host and port.
#[derive(Clone, Debug, Default)]
pub struct Browse {
    instances: BTreeMap<String, Instance>,
    /// The advertised ids of paired devices, whose own instance names always find a place.
    preferred: BTreeSet<String>,
}

impl Browse {
    /// The paired devices' advertised ids, as `PeerTable::prefer` takes them.
    pub fn prefer(&mut self, ids: BTreeSet<String>) {
        self.preferred = ids;
    }

    /// A browse reported `instance`. It needs a resolve now when it is new, or when it came
    /// again with none running, since a changed record comes back this way. Nothing for a name
    /// of another service type.
    ///
    /// Past `INSTANCE_LIMIT`, a newcomer takes the place of an instance that never resolved and
    /// whose resolve failed, or of one whose TXT record `PeerTable` refuses. A paired device's own name, `<id>._mac2win._tcp.local`, may take
    /// any place but another paired device's, preferring one that never resolved, so a flood of
    /// records cannot keep it out. There is one such name per paired device, so they are bounded.
    pub fn found(&mut self, instance: &str) -> Found {
        if !is_instance_name(instance) {
            return Found::default();
        }
        let key = instance_key(instance);
        let mut changed = false;
        if !self.instances.contains_key(&key) && self.instances.len() >= INSTANCE_LIMIT {
            let Some(victim) = self.victim(&key) else {
                return Found::default();
            };
            changed = self.instances.remove(&victim).is_some_and(|entry| entry.service.is_some());
        }
        let entry = self.instances.entry(key).or_default();
        if entry.resolving {
            return Found { resolve: false, changed };
        }
        entry.resolving = true;
        Found { resolve: true, changed }
    }

    fn is_paired(&self, key: &str) -> bool {
        key.get(..ADVERTISED_ID_LEN)
            .is_some_and(|id| self.preferred.contains(id) && key == instance_name(id))
    }

    /// The instance that makes room for `newcomer` in a full browse, if any may.
    fn victim(&self, newcomer: &str) -> Option<String> {
        let paired = self.is_paired(newcomer);
        self.instances
            .iter()
            .filter(|(key, _)| !self.is_paired(key))
            .filter_map(|(key, entry)| {
                // A record `PeerTable` refuses is no peer, however often it answers, so it
                // gives way as a failed resolve does.
                let usable = entry.service.as_ref().is_some_and(|service| {
                    ServiceRecord::from_pairs(
                        service.txt.iter().map(|(key, value)| (key.as_str(), value.as_deref())),
                    )
                    .is_some()
                });
                let rank = match (entry.service.is_some(), usable, entry.failures > 0) {
                    (true, false, _) | (false, _, true) => 0,
                    (false, _, false) => 1,
                    (true, true, _) => 2,
                };
                (rank == 0 || paired).then_some((rank, key))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, key)| key.clone())
    }

    /// The instance went away. True when the list of services changed.
    pub fn lost(&mut self, instance: &str) -> bool {
        self.instances
            .remove(&instance_key(instance))
            .is_some_and(|entry| entry.service.is_some())
    }

    /// A resolve answered. True when the list of services changed. An instance that went away
    /// meanwhile stays away.
    pub fn resolved(
        &mut self,
        instance: &str,
        txt: Vec<(String, Option<String>)>,
        target: Target,
    ) -> bool {
        let key = instance_key(instance);
        let Some(entry) = self.instances.get_mut(&key) else {
            return false;
        };
        entry.resolving = false;
        entry.failures = 0;
        let service = BrowsedService { instance: key, txt, target };
        if entry.service.as_ref() == Some(&service) {
            return false;
        }
        entry.service = Some(service);
        true
    }

    /// A resolve failed or was given up. What an earlier resolve found stays. An instance that
    /// never resolved goes after `RESOLVE_FAILURES` of these.
    pub fn resolve_failed(&mut self, instance: &str) {
        let key = instance_key(instance);
        let Some(entry) = self.instances.get_mut(&key) else {
            return;
        };
        entry.resolving = false;
        entry.failures = entry.failures.saturating_add(1);
        if entry.service.is_none() && entry.failures >= RESOLVE_FAILURES {
            self.instances.remove(&key);
        }
    }

    /// A resolve could not start, as when too many run: no failure, so try again later.
    pub fn resolve_skipped(&mut self, instance: &str) {
        if let Some(entry) = self.instances.get_mut(&instance_key(instance)) {
            entry.resolving = false;
        }
    }

    /// The instances to resolve again, all that have no resolve running. The panel opening asks
    /// this, so a record change that no browse callback reported shows up when someone looks.
    pub fn refresh(&mut self) -> Vec<String> {
        self.instances
            .iter_mut()
            .filter(|(_, entry)| !entry.resolving)
            .map(|(name, entry)| {
                entry.resolving = true;
                name.clone()
            })
            .collect()
    }

    /// The browse ended: everything it reported is gone.
    pub fn clear(&mut self) -> bool {
        let had = self.instances.values().any(|entry| entry.service.is_some());
        self.instances.clear();
        had
    }

    /// Every resolved service, for `PeerTable::update`.
    pub fn services(&self) -> Vec<BrowsedService> {
        self.instances.values().filter_map(|entry| entry.service.clone()).collect()
    }
}

const ADDRESS_FILE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct AddressFile {
    version: u32,
    addresses: BTreeMap<String, Target>,
}

/// Where each paired device was last found, by device id, so a paired device can be tried when
/// no browse finds it. Kept in its own file, so the peer list and `m2w_list_peers` stay as
/// they are.
///
/// A missing file means no addresses. A file that cannot be parsed is an error, and it is never
/// overwritten. Each change is written to `<path>.tmp` and renamed over the file.
#[derive(Debug, Default)]
pub struct KnownAddresses {
    /// None keeps the addresses in memory only.
    path: Option<PathBuf>,
    addresses: BTreeMap<String, Target>,
}

impl KnownAddresses {
    pub fn open(path: impl Into<PathBuf>) -> Result<KnownAddresses, StoreError> {
        let path = path.into();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(KnownAddresses {
                    path: Some(path),
                    addresses: BTreeMap::new(),
                });
            }
            Err(err) => return Err(StoreError::Io(err)),
        };
        let file: AddressFile =
            serde_json::from_str(&text).map_err(|err| StoreError::Format(err.to_string()))?;
        if file.version != ADDRESS_FILE_VERSION {
            return Err(StoreError::Format(format!(
                "unsupported address file version {}",
                file.version
            )));
        }
        for (device_id, target) in &file.addresses {
            if !is_device_id(device_id) || Target::new(&target.host, target.port).is_none() {
                return Err(StoreError::Format("invalid address entry".to_owned()));
            }
        }
        Ok(KnownAddresses {
            path: Some(path),
            addresses: file.addresses,
        })
    }

    pub fn get(&self, device_id: &str) -> Option<&Target> {
        self.addresses.get(device_id)
    }

    /// Saves `target` for `device_id`. Writes only on a change.
    pub fn remember(&mut self, device_id: &str, target: &Target) -> Result<(), StoreError> {
        if !is_device_id(device_id) {
            return Err(StoreError::Format("device id must be 64 lowercase hex characters".into()));
        }
        if self.addresses.get(device_id) == Some(target) {
            return Ok(());
        }
        let mut next = self.addresses.clone();
        next.insert(device_id.to_owned(), target.clone());
        self.persist(&next)?;
        self.addresses = next;
        Ok(())
    }

    /// Keeps only the devices in `paired`, so an address leaves with its pairing.
    pub fn retain(&mut self, paired: &BTreeSet<String>) -> Result<(), StoreError> {
        if self.addresses.keys().all(|id| paired.contains(id)) {
            return Ok(());
        }
        let next: BTreeMap<String, Target> = self
            .addresses
            .iter()
            .filter(|(id, _)| paired.contains(*id))
            .map(|(id, target)| (id.clone(), target.clone()))
            .collect();
        self.persist(&next)?;
        self.addresses = next;
        Ok(())
    }

    fn persist(&self, addresses: &BTreeMap<String, Target>) -> Result<(), StoreError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = AddressFile {
            version: ADDRESS_FILE_VERSION,
            addresses: addresses.clone(),
        };
        let mut bytes =
            serde_json::to_vec_pretty(&file).map_err(|err| StoreError::Format(err.to_string()))?;
        bytes.push(b'\n');
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let mut tmp_name = path.clone().into_os_string();
        tmp_name.push(".tmp");
        let tmp_path = PathBuf::from(tmp_name);
        let mut tmp = fs::File::create(&tmp_path)?;
        tmp.write_all(&bytes)?;
        tmp.sync_all()?;
        drop(tmp);
        fs::rename(&tmp_path, path)?;
        Ok(())
    }
}

/// What the directory needs from the engine. `Engine` is the real one, and tests use a fake.
pub trait LookUps {
    /// Starts a look-up, and returns its id, or None when the engine refused it.
    fn start_look_up(&mut self, request: LookUpRequest) -> Option<u64>;
}

impl LookUps for Engine {
    fn start_look_up(&mut self, request: LookUpRequest) -> Option<u64> {
        self.look_up(request).ok()
    }
}

/// What a look-up proved about a device. `name` and `model` are peer text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub id: String,
    pub device_id: String,
    pub name: String,
    pub model: String,
    pub os: Os,
    /// This device's own record of the peer, not what the peer claims.
    pub paired: bool,
    pub heif: bool,
    pub accepting: bool,
    /// The device would take a control session from this one (section 5.11).
    pub control: bool,
    /// Where the look-up reached it, for a send or a pairing.
    pub target: Target,
}

/// The device the toggle controls: a paired Mac that a look-up proved, one that said it takes
/// control first, so a Mac that would refuse is chosen only to say why. By name, then device id,
/// so the choice holds from one press to the next.
pub fn control_target<'a>(devices: impl IntoIterator<Item = &'a Seen>) -> Option<&'a Seen> {
    devices
        .into_iter()
        .filter(|seen| seen.paired && seen.os == Os::Macos)
        .min_by(|a, b| {
            (!a.control, &a.name, &a.device_id).cmp(&(!b.control, &b.name, &b.device_id))
        })
}

#[derive(Clone, Debug)]
struct Pending {
    id: String,
    target: Target,
    /// Started at a paired device's last known address, not from a browse.
    direct: bool,
    /// The browsed instance it looks up. Empty for a direct one.
    instance: String,
}

#[derive(Clone, Debug)]
struct Named {
    seen: Seen,
    direct: bool,
    /// The browsed instance whose look-up named it. Empty for a direct one.
    instance: String,
}

/// The devices on the network, as the panel lists them.
///
/// Browsed peers get a look-up when they appear or change, and a failed one gets another try
/// the next time the panel opens. Paired devices that no browse found are tried once at their
/// last known address each time the panel opens. Nothing here runs on a timer (FR-2).
pub struct Directory {
    table: PeerTable,
    /// Advertised id to device id, for every paired device.
    paired: BTreeMap<String, String>,
    known: KnownAddresses,
    look_ups: HashMap<u64, Pending>,
    /// Peers whose running look-up started before their record changed.
    outdated: BTreeSet<String>,
    /// Browsed peers whose last look-up failed.
    retry: BTreeSet<String>,
    named: BTreeMap<String, Named>,
}

impl Directory {
    pub fn new(own_id: &str, known: KnownAddresses) -> Directory {
        Directory {
            table: PeerTable::new(own_id),
            paired: BTreeMap::new(),
            known,
            look_ups: HashMap::new(),
            outdated: BTreeSet::new(),
            retry: BTreeSet::new(),
            named: BTreeMap::new(),
        }
    }

    /// The paired devices, from `Engine::peers`. A device that is no longer paired loses its
    /// last known address, and its row if only that address found it.
    pub fn set_paired(&mut self, peers: &[Peer]) -> bool {
        self.paired = peers
            .iter()
            .filter_map(|peer| {
                advertised_id(&peer.device_id).map(|id| (id.to_owned(), peer.device_id.clone()))
            })
            .collect();
        self.table.prefer(self.paired.keys().cloned().collect());
        let device_ids: BTreeSet<String> = self.paired.values().cloned().collect();
        // An address is a convenience: a failed write leaves the old file, which `retain`
        // tries again with the next change.
        let _ = self.known.retain(&device_ids);
        let before = self.named.len();
        let paired = &self.paired;
        self.named
            .retain(|id, named| !named.direct || paired.get(id) == Some(&named.seen.device_id));
        self.named.len() != before
    }

    /// The advertised ids of the paired devices, for `Browse::prefer`.
    pub fn paired_ids(&self) -> BTreeSet<String> {
        self.paired.keys().cloned().collect()
    }

    /// The browse's whole list changed. True when the rows may have changed.
    pub fn services(&mut self, services: &[BrowsedService], core: &mut dyn LookUps) -> bool {
        let mut rows = false;
        let proven = self
            .named
            .values()
            .filter(|named| !named.direct)
            .map(|named| named.instance.clone())
            .collect();
        self.table.prove(proven);
        for change in self.table.update(services) {
            match change {
                PeerChange::Added(peer) | PeerChange::Changed(peer) => {
                    let id = peer.record.id.clone();
                    self.retry.remove(&id);
                    // The record's visibility can change the row. A row found at the last
                    // known address stays until a look-up proves the browsed record, because
                    // anyone can advertise any id.
                    rows |= self.named.contains_key(&id);
                    self.look_up(&id, peer.target.clone(), false, core);
                }
                PeerChange::Removed(peer) => {
                    let id = &peer.record.id;
                    self.retry.remove(id);
                    self.outdated.remove(id);
                    // An answer to an old browsed look-up has no place left to go. What the
                    // last known address found does not depend on the browse.
                    self.look_ups.retain(|_, pending| &pending.id != id || pending.direct);
                    if self.named.get(id).is_some_and(|named| !named.direct) {
                        self.named.remove(id);
                        rows = true;
                    }
                }
            }
        }
        rows
    }

    /// Takes the engine's `looked_up` and `look_up_failed`, and ignores every other event. True
    /// when the rows may have changed.
    pub fn handle(&mut self, event: &Event, core: &mut dyn LookUps) -> bool {
        match event {
            Event::LookedUp {
                id: look_up,
                device_id,
                name,
                model,
                os,
                trust,
                heif,
                accepting,
                control,
            } => {
                let Some(pending) = self.look_ups.remove(look_up) else {
                    return false;
                };
                let id = pending.id.clone();
                let paired_id = self.paired.get(&id);
                let usable = if pending.direct {
                    // Only the whole device id makes a last known address the paired device,
                    // and a browsed record that a look-up proved stands for it already.
                    paired_id == Some(device_id) && !self.proven(&id)
                } else {
                    self.table.peers().contains_key(&id) && device_id.starts_with(&id)
                };
                if !usable {
                    self.follow_up(&id, core);
                    return false;
                }
                let paired = *trust == Trust::Paired && paired_id == Some(device_id);
                if paired {
                    let _ = self.known.remember(device_id, &pending.target);
                }
                self.retry.remove(&id);
                self.named.insert(
                    id.clone(),
                    Named {
                        seen: Seen {
                            id: id.clone(),
                            device_id: device_id.clone(),
                            name: name.clone(),
                            model: model.clone(),
                            os: *os,
                            paired,
                            heif: *heif,
                            accepting: *accepting,
                            control: *control,
                            target: pending.target,
                        },
                        direct: pending.direct,
                        instance: pending.instance,
                    },
                );
                self.follow_up(&id, core);
                true
            }
            Event::LookUpFailed { id: look_up, reason, .. } => {
                let Some(pending) = self.look_ups.remove(look_up) else {
                    return false;
                };
                let id = pending.id;
                if pending.direct {
                    // The device is not at its last known address now, so its row goes.
                    let rows = self.named.get(&id).is_some_and(|named| named.direct)
                        && self.named.remove(&id).is_some();
                    self.follow_up(&id, core);
                    return rows;
                }
                // The record's place is not the device it names: what an earlier look-up of
                // the same instance proved no longer holds.
                let mut rows = false;
                if *reason == "identity"
                    && self.named.get(&id).is_some_and(|named| {
                        !named.direct && named.instance == pending.instance
                    })
                {
                    self.named.remove(&id);
                    rows = true;
                }
                // A change held back by a direct try still running is looked up after it.
                if !self.follow_up(&id, core)
                    && !self.outdated.contains(&id)
                    && self.table.peers().contains_key(&id)
                {
                    self.retry.insert(id);
                }
                rows
            }
            _ => false,
        }
    }

    /// The panel opened: each paired device that no proven browsed record stands for is tried
    /// once at its last known address, and browsed peers whose look-up failed get another.
    /// Returns how many look-ups started.
    ///
    /// The direct tries go first: a stranger's record with a paired device's id fails every
    /// time, and its retry waits for the direct answer, which a browsed look-up already running
    /// does not hold up.
    pub fn panel_opened(&mut self, core: &mut dyn LookUps) -> usize {
        let mut started = 0;
        let direct: Vec<(String, Target)> = self
            .paired
            .iter()
            .filter(|(id, _)| !self.proven(id))
            .filter_map(|(id, device_id)| Some((id.clone(), self.known.get(device_id)?.clone())))
            .collect();
        for (id, target) in direct {
            started += usize::from(self.look_up(&id, target, true, core));
        }
        for id in std::mem::take(&mut self.retry) {
            if let Some(target) = self.table.peers().get(&id).map(|peer| peer.target.clone()) {
                started += usize::from(self.look_up(&id, target, false, core));
            }
        }
        started
    }

    /// Looks the browsed device behind `id` up again, after this device paired with it or
    /// removed it: a row's `paired` is this device's record at its last look-up. A look-up
    /// already running answers about the old record, so it is marked outdated and its answer
    /// starts this one, as macOS's `lookUpAgain` does. True when one started now.
    pub fn look_up_again(&mut self, id: &str, core: &mut dyn LookUps) -> bool {
        let Some(target) = self.table.peers().get(id).map(|peer| peer.target.clone()) else {
            return false;
        };
        self.look_up(id, target, false, core)
    }

    /// True when a look-up of a browsed record proved the device behind `id`, and for a paired
    /// id that it is the paired device. A record alone proves nothing.
    fn proven(&self, id: &str) -> bool {
        self.named.get(id).is_some_and(|named| {
            !named.direct
                && self.paired.get(id).is_none_or(|device_id| *device_id == named.seen.device_id)
        })
    }

    /// After any answer for `id`: a browsed record that came while the look-up ran gets its own
    /// now, whatever the answer was, since the answer was about an older record or another
    /// address. True when one started.
    fn follow_up(&mut self, id: &str, core: &mut dyn LookUps) -> bool {
        if !self.outdated.remove(id) {
            return false;
        }
        let Some(target) = self.table.peers().get(id).map(|peer| peer.target.clone()) else {
            return false;
        };
        self.look_up(id, target, false, core)
    }

    /// At most one browsed and one direct look-up per device at a time, because each holds a
    /// core thread. A direct try runs beside a browsed look-up, since a fake record that keeps
    /// changing keeps one of those running and would otherwise hold the paired device out of
    /// sight. A browsed one waits for both: a record change during either marks it outdated,
    /// and the answer starts the next.
    fn look_up(&mut self, id: &str, target: Target, direct: bool, core: &mut dyn LookUps) -> bool {
        if self.look_ups.values().any(|pending| pending.id == id && (pending.direct || !direct)) {
            if !direct {
                self.outdated.insert(id.to_owned());
            }
            return false;
        }
        let request = LookUpRequest {
            host: target.host.clone(),
            port: target.port,
            advertised_id: id.to_owned(),
        };
        let instance = if direct {
            String::new()
        } else {
            self.table.peers().get(id).map(|peer| peer.instance.clone()).unwrap_or_default()
        };
        match core.start_look_up(request) {
            Some(look_up) => {
                let pending = Pending { id: id.to_owned(), target, direct, instance };
                self.look_ups.insert(look_up, pending);
                true
            }
            None => {
                if !direct {
                    self.retry.insert(id.to_owned());
                }
                false
            }
        }
    }

    /// The devices to list: every paired device a look-up proved, and unpaired ones in their
    /// visible mode (FR-7). A device with no look-up yet has no row, since its name stays off
    /// the network (FR-3). Ordered by advertised id; the panel sorts.
    pub fn devices(&self) -> Vec<&Seen> {
        self.named
            .iter()
            .filter(|(id, named)| {
                named.seen.paired
                    || self
                        .table
                        .peers()
                        .get(*id)
                        .is_some_and(|peer| peer.record.visibility == Visibility::Everyone)
            })
            .map(|(_, named)| &named.seen)
            .collect()
    }

    /// The device behind an advertised id, once a look-up proved it.
    pub fn seen(&self, id: &str) -> Option<&Seen> {
        self.named.get(id).map(|named| &named.seen)
    }

    pub fn known(&self) -> &KnownAddresses {
        &self.known
    }
}

/// How long a registration or deregistration may go without its answer before the next panel
/// open stops waiting for it, in ms.
pub const ADVERTISE_PATIENCE_MS: u64 = 10_000;

/// What the Windows layer must do to its own record. Each request carries its number as the
/// context, and its answers come back to `Advertiser::answered` with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdvertiseAction {
    /// Register a new request `number` with this visibility.
    Register { number: u64, visibility: Visibility },
    /// Take request `number` off the network.
    Deregister { number: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdvertisePhase {
    /// Nothing on the network: before the start, or after a failure that waits for a panel open.
    Idle,
    Registering { number: u64, visibility: Visibility, since: u64 },
    Live { number: u64, visibility: Visibility },
    Deregistering { number: u64, since: u64 },
}

/// The one registration of this device's record, one request at a time.
///
/// A record cannot change in place, so a new `vis` takes a deregistration and a new
/// registration of the same instance name. Taking a registration off before its own answer
/// came, or registering again before the deregistration answered, left an old `vis` on the
/// network after quick flips of the switch, so a change while a request runs is only recorded,
/// and acted on when the answer comes. With no timers, a missing answer is given up at the next
/// panel open, once `ADVERTISE_PATIENCE_MS` have passed. Times are ms of one monotonic clock.
#[derive(Clone, Debug)]
pub struct Advertiser {
    wanted: Visibility,
    phase: AdvertisePhase,
    numbers: u64,
}

impl Advertiser {
    pub fn new(visibility: Visibility) -> Advertiser {
        Advertiser { wanted: visibility, phase: AdvertisePhase::Idle, numbers: 0 }
    }

    /// The first registration.
    pub fn start(&mut self, now: u64) -> Option<AdvertiseAction> {
        self.reconcile(now)
    }

    /// The switch changed.
    pub fn want(&mut self, visibility: Visibility, now: u64) -> Option<AdvertiseAction> {
        self.wanted = visibility;
        self.reconcile(now)
    }

    /// The OS answered request `number`: its registration, or later its deregistration. An
    /// answer for any other request is old and changes nothing.
    pub fn answered(&mut self, number: u64, ok: bool, now: u64) -> Option<AdvertiseAction> {
        match self.phase {
            AdvertisePhase::Registering { number: current, visibility, .. } if current == number => {
                if ok {
                    self.phase = AdvertisePhase::Live { number, visibility };
                    self.reconcile(now)
                } else {
                    self.failed(visibility, now)
                }
            }
            // A registration the OS dropped later, as on a name conflict.
            AdvertisePhase::Live { number: current, visibility } if current == number && !ok => {
                self.failed(visibility, now)
            }
            AdvertisePhase::Deregistering { number: current, .. } if current == number => {
                self.phase = AdvertisePhase::Idle;
                self.reconcile(now)
            }
            _ => None,
        }
    }

    /// The OS refused a request at once: a registration it never started, or a deregistration
    /// it did not take, which leaves nothing to wait for.
    pub fn refused(&mut self, number: u64, now: u64) -> Option<AdvertiseAction> {
        match self.phase {
            AdvertisePhase::Registering { number: current, visibility, .. } if current == number => {
                self.failed(visibility, now)
            }
            AdvertisePhase::Deregistering { number: current, .. } if current == number => {
                self.phase = AdvertisePhase::Idle;
                self.reconcile(now)
            }
            _ => None,
        }
    }

    /// The panel opened: retry a failed registration, and stop waiting for an answer that is
    /// `ADVERTISE_PATIENCE_MS` late. A registration that never answered is taken off first,
    /// since it may be on the network.
    pub fn panel_opened(&mut self, now: u64) -> Option<AdvertiseAction> {
        match self.phase {
            AdvertisePhase::Registering { number, since, .. }
                if now.saturating_sub(since) >= ADVERTISE_PATIENCE_MS =>
            {
                self.phase = AdvertisePhase::Deregistering { number, since: now };
                Some(AdvertiseAction::Deregister { number })
            }
            AdvertisePhase::Deregistering { since, .. }
                if now.saturating_sub(since) >= ADVERTISE_PATIENCE_MS =>
            {
                self.phase = AdvertisePhase::Idle;
                self.reconcile(now)
            }
            _ => self.reconcile(now),
        }
    }

    /// The request that may be on the network, for the deregistration at quit.
    pub fn current(&self) -> Option<u64> {
        match self.phase {
            AdvertisePhase::Registering { number, .. } | AdvertisePhase::Live { number, .. } => {
                Some(number)
            }
            AdvertisePhase::Idle | AdvertisePhase::Deregistering { .. } => None,
        }
    }

    /// The visibility on the network once its registration answered.
    pub fn live(&self) -> Option<Visibility> {
        match self.phase {
            AdvertisePhase::Live { visibility, .. } => Some(visibility),
            _ => None,
        }
    }

    /// A registration of `visibility` failed. One that the switch has since changed is
    /// registered again at once, with the wanted value; otherwise the next panel open retries,
    /// so a failing OS is not asked in a loop.
    fn failed(&mut self, visibility: Visibility, now: u64) -> Option<AdvertiseAction> {
        self.phase = AdvertisePhase::Idle;
        if visibility != self.wanted { self.reconcile(now) } else { None }
    }

    fn reconcile(&mut self, now: u64) -> Option<AdvertiseAction> {
        match self.phase {
            AdvertisePhase::Idle => {
                self.numbers += 1;
                let number = self.numbers;
                let visibility = self.wanted;
                self.phase = AdvertisePhase::Registering { number, visibility, since: now };
                Some(AdvertiseAction::Register { number, visibility })
            }
            AdvertisePhase::Live { number, visibility } if visibility != self.wanted => {
                self.phase = AdvertisePhase::Deregistering { number, since: now };
                Some(AdvertiseAction::Deregister { number })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &str = "00000000000000aa";
    const A: &str = "0123456789abcdef";
    const B: &str = "fedcba9876543210";

    fn device_id(id: &str) -> String {
        format!("{id}{}", "1".repeat(48))
    }

    fn txt(id: &str, vis: &str) -> Vec<(String, Option<String>)> {
        vec![
            ("v".into(), Some("1".into())),
            ("id".into(), Some(id.into())),
            ("vis".into(), Some(vis.into())),
        ]
    }

    fn service(instance: &str, id: &str, vis: &str, port: u16) -> BrowsedService {
        BrowsedService {
            instance: instance.to_owned(),
            txt: txt(id, vis),
            target: Target::new("192.168.1.20", port).unwrap(),
        }
    }

    fn record(pairs: &[(&str, &str)]) -> Option<ServiceRecord> {
        ServiceRecord::from_pairs(pairs.iter().map(|(key, value)| (*key, Some(*value))))
    }

    #[test]
    fn a_record_of_ours_parses() {
        let parsed = record(&[("v", "1"), ("id", A), ("vis", "e")]).unwrap();
        assert_eq!(parsed, ServiceRecord { version: 1, id: A.into(), visibility: Visibility::Everyone });
        assert_eq!(record(&[("vis", "p"), ("id", A), ("v", "2")]).unwrap().version, 2);
        assert_eq!(
            record(&[("v", "1"), ("id", A), ("vis", "p"), ("other", "x")]).unwrap().visibility,
            Visibility::Paired
        );
    }

    #[test]
    fn the_version_follows_swift_int_rules() {
        for bad in ["", "0", "-1", "+1", " 1", "1 ", "1.0", "x", "9223372036854775808", "١"] {
            assert_eq!(record(&[("v", bad), ("id", A), ("vis", "e")]), None, "{bad:?}");
        }
        let max = record(&[("v", "9223372036854775807"), ("id", A), ("vis", "e")]).unwrap();
        assert_eq!(max.version, i64::MAX as u64);
        assert_eq!(record(&[("v", "007"), ("id", A), ("vis", "e")]).unwrap().version, 7);
    }

    #[test]
    fn the_id_is_sixteen_lowercase_hex() {
        for bad in ["", "0123456789ABCDEF", "0123456789abcde", "0123456789abcdef0", "0123456789abcdeg"] {
            assert_eq!(record(&[("v", "1"), ("id", bad), ("vis", "e")]), None, "{bad:?}");
        }
    }

    #[test]
    fn vis_is_e_or_p_and_keys_match_exactly() {
        for bad in ["", "E", "P", "ep", "x"] {
            assert_eq!(record(&[("v", "1"), ("id", A), ("vis", bad)]), None, "{bad:?}");
        }
        assert_eq!(record(&[("V", "1"), ("id", A), ("vis", "e")]), None);
        assert_eq!(record(&[("v", "1"), ("ID", A), ("vis", "e")]), None);
        assert_eq!(record(&[("v", "1"), ("id", A)]), None);
        assert_eq!(record(&[("id", A), ("vis", "e")]), None);
        assert_eq!(record(&[("v", "1"), ("vis", "e")]), None);
    }

    #[test]
    fn the_first_of_a_repeated_key_counts() {
        let first = record(&[("v", "1"), ("id", A), ("vis", "e"), ("vis", "p"), ("id", B)]).unwrap();
        assert_eq!((first.id.as_str(), first.visibility), (A, Visibility::Everyone));
        assert_eq!(record(&[("v", "x"), ("v", "1"), ("id", A), ("vis", "e")]), None);
    }

    #[test]
    fn txt_strings_split_at_the_first_equals_sign() {
        let entries = ["v=1", "", "id=0123456789abcdef", "vis=p"];
        assert_eq!(ServiceRecord::from_strings(entries).unwrap().id, A);
        // A key with no `=` is present with no value, so the first `vis` has none.
        assert_eq!(ServiceRecord::from_strings(["v=1", "id=0123456789abcdef", "vis", "vis=p"]), None);
        assert_eq!(ServiceRecord::from_strings(["v=1", "id=0123456789abcdef", "vis=p=x"]), None);
        assert_eq!(ServiceRecord::from_strings(["v=1", "id=0123456789abcdef", "vis="]), None);
    }

    #[test]
    fn what_we_advertise_parses_back_and_names_nothing() {
        for visibility in [Visibility::Everyone, Visibility::Paired] {
            let ours = ServiceRecord::new(A, visibility);
            let pairs = ours.pairs();
            assert_eq!(pairs.clone().map(|(key, _)| key), ["v", "id", "vis"]);
            let back = ServiceRecord::from_pairs(pairs.iter().map(|(k, v)| (*k, Some(v.as_str()))));
            assert_eq!(back.as_ref(), Some(&ours));
            let strings: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
            assert_eq!(ServiceRecord::from_strings(strings.iter().map(String::as_str)), Some(ours));
        }
        assert_eq!(ServiceRecord::new(A, Visibility::Paired).pairs()[0].1, "1");
    }

    #[test]
    fn names_and_addresses() {
        assert_eq!(browse_name(), "_mac2win._tcp.local");
        assert_eq!(instance_name(A), "0123456789abcdef._mac2win._tcp.local");
        assert!(is_instance_name("0123456789abcdef._mac2win._tcp.local"));
        assert!(is_instance_name("0123456789abcdef._MAC2WIN._tcp.local."));
        assert!(!is_instance_name("_mac2win._tcp.local"));
        assert!(!is_instance_name("x._other._tcp.local"));
        assert!(!is_instance_name("é._mac2win._tcp.loca"));
        assert_eq!(advertised_id(&device_id(A)), Some(A));
        assert_eq!(advertised_id(A), None);
        // 192.168.1.20 in network order, as it sits in memory.
        assert_eq!(ipv4_text(u32::from_ne_bytes([192, 168, 1, 20])), "192.168.1.20");
        assert_eq!(Target::new("", 1), None);
        assert_eq!(Target::new("host", 0), None);
        assert_eq!(Target::new("ho\nst", 1), None);
        assert_eq!(Target::new(&"a".repeat(256), 1), None);
    }

    #[test]
    fn the_table_keys_by_id_and_skips_its_own_and_foreign_records() {
        let mut table = PeerTable::new(OWN);
        let mut junk = service("junk._mac2win._tcp.local", A, "e", 1);
        junk.txt[0].1 = Some("0".into());
        let changes = table.update(&[
            service("own._mac2win._tcp.local", OWN, "e", 1),
            junk,
            service("a._mac2win._tcp.local", A, "p", 1),
        ]);
        assert_eq!(changes.len(), 1);
        assert!(matches!(&changes[0], PeerChange::Added(peer) if peer.record.id == A));
        assert_eq!(table.peers().len(), 1);
    }

    #[test]
    fn one_id_on_two_interfaces_leaves_with_the_last() {
        let mut table = PeerTable::new(OWN);
        let first = service("a1._mac2win._tcp.local", A, "p", 1);
        let second = service("a2._mac2win._tcp.local", A, "p", 1);
        assert_eq!(table.update(&[first.clone(), second.clone()]).len(), 1);
        assert_eq!(table.peers()[A].instance, first.instance);
        // The kept instance goes: the other one takes over, as a change.
        let changes = table.update(std::slice::from_ref(&second));
        assert!(matches!(&changes[..], [PeerChange::Changed(peer)] if peer.instance == second.instance));
        let changes = table.update(&[]);
        assert!(matches!(&changes[..], [PeerChange::Removed(peer)] if peer.record.id == A));
        assert!(table.update(&[]).is_empty());
    }

    #[test]
    fn a_record_or_port_change_is_a_change() {
        let mut table = PeerTable::new(OWN);
        table.update(&[service("a._mac2win._tcp.local", A, "p", 1)]);
        let changes = table.update(&[service("a._mac2win._tcp.local", A, "e", 1)]);
        assert!(matches!(&changes[..], [PeerChange::Changed(peer)] if peer.record.visibility == Visibility::Everyone));
        let changes = table.update(&[service("a._mac2win._tcp.local", A, "e", 2)]);
        assert!(matches!(&changes[..], [PeerChange::Changed(peer)] if peer.target.port == 2));
        assert!(table.update(&[service("a._mac2win._tcp.local", A, "e", 2)]).is_empty());
    }

    fn many(count: usize, start: usize) -> Vec<BrowsedService> {
        (start..start + count)
            .map(|n| service(&format!("{n:016x}._mac2win._tcp.local"), &format!("{n:016x}"), "e", 1))
            .collect()
    }

    #[test]
    fn the_limit_keeps_paired_then_known_peers() {
        let mut table = PeerTable::new(OWN);
        let early = many(10, 1000);
        table.update(&early);
        let paired = format!("{:016x}", 99_999);
        table.prefer([paired.clone()].into());
        // A flood of names that sort before the known ones, and a paired device last of all.
        let mut flood = many(200, 0);
        flood.extend(early.iter().cloned());
        flood.push(service("zz._mac2win._tcp.local", &paired, "p", 1));
        table.update(&flood);
        assert_eq!(table.peers().len(), PEER_LIMIT);
        assert!(table.peers().contains_key(&paired));
        for known in &early {
            assert!(table.peers().contains_key(&known.instance[..16]));
        }
    }

    #[test]
    fn browse_resolves_each_instance_once_at_a_time() {
        let mut browse = Browse::default();
        let a = "0123456789abcdef._mac2win._tcp.local";
        assert!(browse.found(a).resolve);
        assert!(!browse.found(a).resolve, "a resolve is already running");
        assert!(!browse.found("x._other._tcp.local").resolve);
        let target = Target::new("10.0.0.2", 5000).unwrap();
        assert!(browse.resolved(a, txt(A, "p"), target.clone()));
        assert!(!browse.resolved(a, txt(A, "p"), target.clone()), "no resolve was running");
        assert_eq!(browse.services().len(), 1);
        // A repeat report resolves again; the same answer changes nothing.
        assert!(browse.found(&a.to_uppercase()).resolve);
        assert!(!browse.resolved(a, txt(A, "p"), target.clone()));
        assert!(browse.found(a).resolve);
        assert!(browse.resolved(a, txt(A, "e"), target.clone()));
        assert!(browse.found(a).resolve);
        browse.resolve_failed(a);
        assert_eq!(browse.services()[0].txt, txt(A, "e"), "a failed resolve keeps the last answer");
        assert_eq!(browse.refresh(), vec![a.to_owned()]);
        assert!(browse.refresh().is_empty());
        assert!(browse.lost(a));
        assert!(!browse.lost(a));
        assert!(!browse.resolved(a, txt(A, "p"), target), "a lost instance stays lost");
        assert!(browse.services().is_empty());
    }

    #[test]
    fn browse_keys_ignore_case_and_a_trailing_dot() {
        let mut browse = Browse::default();
        let target = Target::new("10.0.0.2", 5000).unwrap();
        assert!(browse.found("0123456789ABCDEF._mac2win._tcp.local.").resolve);
        assert!(!browse.found("0123456789abcdef._mac2win._tcp.local").resolve, "the same instance");
        assert!(browse.resolved("0123456789abcdef._mac2win._tcp.local.", txt(A, "p"), target));
        assert!(browse.lost("0123456789abcdef._mac2win._tcp.local"));
        assert!(browse.services().is_empty());
    }

    #[test]
    fn browse_holds_at_most_its_limit() {
        let mut browse = Browse::default();
        for n in 0..INSTANCE_LIMIT {
            assert!(browse.found(&format!("{n:016x}._mac2win._tcp.local")).resolve);
        }
        assert!(!browse.found("ffffffffffffffff._mac2win._tcp.local").resolve);
        assert!(!browse.lost("0000000000000000._mac2win._tcp.local"), "it had no service yet");
        assert!(browse.found("ffffffffffffffff._mac2win._tcp.local").resolve);
        assert!(!browse.clear());
        assert!(browse.found("0000000000000000._mac2win._tcp.local").resolve);
    }

    fn instance(n: usize) -> String {
        format!("{n:016x}._mac2win._tcp.local")
    }

    /// Fills the browse with `INSTANCE_LIMIT` instances that never resolve.
    fn flooded() -> Browse {
        let mut browse = Browse::default();
        for n in 0..INSTANCE_LIMIT {
            assert!(browse.found(&instance(n)).resolve);
        }
        browse
    }

    #[test]
    fn a_paired_device_gets_into_a_full_browse() {
        let mut browse = flooded();
        browse.prefer([A.to_owned()].into());
        assert!(browse.found(&instance_name(A)).resolve, "a paired device's own name gets in");
        assert!(!browse.found(&instance_name(A).to_uppercase()).resolve, "once");
        assert!(!browse.found(&format!("{A}.x._mac2win._tcp.local")).resolve, "only its exact name");
        assert!(!browse.found(&format!("{A} (2)._mac2win._tcp.local")).resolve);
        assert!(!browse.found(&instance_name(B)).resolve, "not paired");
        assert!(browse.resolved(&instance_name(A), txt(A, "p"), Target::new("h", 1).unwrap()));
        assert_eq!(browse.services().len(), 1);
    }

    #[test]
    fn a_full_browse_evicts_failed_strangers_first() {
        let mut browse = flooded();
        browse.prefer([A.to_owned()].into());
        let target = Target::new("h", 1).unwrap();
        // One stranger resolved, one failed; the rest are still resolving.
        assert!(browse.resolved(&instance(0), txt(B, "e"), target.clone()));
        browse.resolve_failed(&instance(1));
        assert!(browse.found(&instance_name(A)).resolve);
        assert!(!browse.found(&instance(1)).resolve, "the failed stranger went, so it is new");
        assert_eq!(browse.services().len(), 1, "the resolved one stayed");
    }

    #[test]
    fn a_flood_that_never_resolves_does_not_last() {
        let mut browse = flooded();
        // Every resolve fails once: any new instance can take a failed one's place.
        for n in 0..INSTANCE_LIMIT {
            browse.resolve_failed(&instance(n));
        }
        assert!(browse.found(&instance(INSTANCE_LIMIT)).resolve, "a newcomer gets in");
        // A second failure drops an instance that never resolved.
        for name in browse.refresh() {
            browse.resolve_failed(&name);
        }
        assert!(browse.refresh().len() <= 1, "only the newcomer is left to resolve");
        // A busy moment is no failure.
        let mut busy = Browse::default();
        assert!(busy.found(&instance(0)).resolve);
        busy.resolve_skipped(&instance(0));
        busy.resolve_skipped(&instance(0));
        busy.resolve_skipped(&instance(0));
        assert_eq!(busy.refresh(), vec![instance(0)]);
    }

    #[test]
    fn a_flood_of_records_no_peer_table_takes_does_not_last() {
        let mut browse = flooded();
        let target = Target::new("h", 1).unwrap();
        // Every flooding host answers its resolve, with a TXT record that is not ours.
        let junk = vec![("id".to_owned(), Some("not-an-id".to_owned()))];
        for n in 0..INSTANCE_LIMIT {
            browse.resolved(&instance(n), junk.clone(), target.clone());
        }
        assert!(PeerTable::new("1111111111111111").update(&browse.services()).is_empty(), "no peer in them");
        let newcomer = browse.found(&instance(INSTANCE_LIMIT));
        assert!(newcomer.resolve, "an unpaired newcomer still gets a resolve");
        assert!(newcomer.changed, "a junk service made room");
        // A newcomer whose record is ours keeps its place against the next one.
        assert!(browse.resolved(&instance(INSTANCE_LIMIT), txt(A, "p"), target));
        for n in INSTANCE_LIMIT + 1..2 * INSTANCE_LIMIT {
            assert!(browse.found(&instance(n)).resolve);
        }
        assert!(!browse.found(&instance(2 * INSTANCE_LIMIT)).resolve, "only junk gave way");
        assert_eq!(browse.services().len(), 1);
    }

    #[test]
    fn a_resolved_instance_keeps_its_answer_through_failures() {
        let mut browse = Browse::default();
        let target = Target::new("h", 1).unwrap();
        assert!(browse.found(&instance(0)).resolve);
        assert!(browse.resolved(&instance(0), txt(A, "p"), target));
        for _ in 0..5 {
            browse.refresh();
            browse.resolve_failed(&instance(0));
        }
        assert_eq!(browse.services().len(), 1);
    }

    #[derive(Default)]
    struct FakeCore {
        next: u64,
        requests: Vec<LookUpRequest>,
        refuse: bool,
    }

    impl LookUps for FakeCore {
        fn start_look_up(&mut self, request: LookUpRequest) -> Option<u64> {
            if self.refuse {
                return None;
            }
            self.next += 1;
            self.requests.push(request);
            Some(self.next)
        }
    }

    fn looked_up(id: u64, device_id: &str, trust: Trust) -> Event {
        Event::LookedUp {
            id,
            device_id: device_id.to_owned(),
            name: "Desk".into(),
            model: "PC".into(),
            os: Os::Windows,
            trust,
            heif: false,
            accepting: true,
            control: false,
        }
    }

    fn failed(id: u64) -> Event {
        Event::LookUpFailed { id, reason: "connection", detail: String::new() }
    }

    fn pair(id: &str) -> Peer {
        Peer { device_id: device_id(id), name: "x".into(), os: Os::Macos, auto_accept: false, allow_control: false, custom_name: None }
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!("m2w-discovery-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("addresses.json")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_browsed_peer_gets_a_row_once_looked_up() {
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::default());
        let browsed = [service("a._mac2win._tcp.local", A, "e", 7000)];
        assert!(!directory.services(&browsed, &mut core));
        assert_eq!(core.requests.len(), 1);
        assert_eq!((core.requests[0].host.as_str(), core.requests[0].port), ("192.168.1.20", 7000));
        assert_eq!(core.requests[0].advertised_id, A);
        assert!(directory.devices().is_empty(), "no row before the look-up");
        assert!(directory.handle(&looked_up(1, &device_id(A), Trust::Unpaired), &mut core));
        let rows = directory.devices();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].name.as_str(), rows[0].paired), ("Desk", false));
        // A late answer to nothing is ignored.
        assert!(!directory.handle(&looked_up(1, &device_id(A), Trust::Unpaired), &mut core));
        // Gone from the browse: the row goes.
        assert!(directory.services(&[], &mut core));
        assert!(directory.devices().is_empty());
    }

    #[test]
    fn pairing_and_removing_look_the_peer_up_again() {
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::default());
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 7000)], &mut core);
        directory.handle(&looked_up(1, &device_id(A), Trust::Unpaired), &mut core);
        assert!(!directory.devices()[0].paired);

        // Paired now: the row says so only after a new look-up.
        directory.set_paired(&[pair(A)]);
        assert!(directory.look_up_again(A, &mut core));
        assert_eq!(core.requests.len(), 2);
        assert_eq!(core.requests[1].port, 7000);
        assert!(directory.handle(&looked_up(2, &device_id(A), Trust::Paired), &mut core));
        assert!(directory.devices()[0].paired);

        // Removed while a look-up runs: its answer starts the one that counts.
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 7001)], &mut core);
        assert_eq!(core.requests.len(), 3);
        directory.set_paired(&[]);
        assert!(!directory.look_up_again(A, &mut core), "one look-up per device at a time");
        directory.handle(&looked_up(3, &device_id(A), Trust::Paired), &mut core);
        assert_eq!(core.requests.len(), 4, "the outdated answer starts another");
        directory.handle(&looked_up(4, &device_id(A), Trust::Unpaired), &mut core);
        assert!(!directory.devices()[0].paired);

        // A device no browse found has nothing to look up again.
        assert!(!directory.look_up_again(B, &mut core));
    }

    #[test]
    fn an_unpaired_peer_outside_visible_mode_has_no_row() {
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::default());
        directory.services(&[service("a._mac2win._tcp.local", A, "p", 1)], &mut core);
        directory.handle(&looked_up(1, &device_id(A), Trust::Unpaired), &mut core);
        assert!(directory.devices().is_empty());
        assert!(directory.seen(A).is_some());
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 1)], &mut core);
        assert_eq!(directory.devices().len(), 1);
    }

    #[test]
    fn a_change_during_a_look_up_starts_one_more_after_it() {
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::default());
        directory.services(&[service("a._mac2win._tcp.local", A, "p", 1)], &mut core);
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 2)], &mut core);
        assert_eq!(core.requests.len(), 1, "one look-up per device at a time");
        directory.handle(&looked_up(1, &device_id(A), Trust::Unpaired), &mut core);
        assert_eq!(core.requests.len(), 2);
        assert_eq!(core.requests[1].port, 2);
    }

    #[test]
    fn a_look_up_whose_certificate_is_another_device_is_dropped() {
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::default());
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 1)], &mut core);
        assert!(!directory.handle(&looked_up(1, &device_id(B), Trust::Unpaired), &mut core));
        assert!(directory.devices().is_empty());
    }

    #[test]
    fn a_failed_look_up_is_tried_again_when_the_panel_opens() {
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::default());
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 1)], &mut core);
        assert!(!directory.handle(&failed(1), &mut core));
        assert_eq!(core.requests.len(), 1, "no retry without the panel");
        assert_eq!(directory.panel_opened(&mut core), 1);
        assert_eq!(directory.panel_opened(&mut core), 0, "one try per failure");
        directory.handle(&looked_up(2, &device_id(A), Trust::Unpaired), &mut core);
        assert_eq!(directory.devices().len(), 1);
        assert_eq!(directory.panel_opened(&mut core), 0, "a named peer is left alone");
        // A refused look-up waits for the next open too.
        let mut refusing = FakeCore { refuse: true, ..FakeCore::default() };
        let mut other = Directory::new(OWN, KnownAddresses::default());
        other.services(&[service("a._mac2win._tcp.local", A, "e", 1)], &mut refusing);
        refusing.refuse = false;
        assert_eq!(other.panel_opened(&mut refusing), 1);
    }

    #[test]
    fn a_paired_peer_is_tried_once_per_open_at_its_last_known_address() {
        let scratch = Scratch::new("paired-retry");
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::open(scratch.file()).unwrap());
        directory.set_paired(&[pair(A)]);
        assert_eq!(directory.panel_opened(&mut core), 0, "no address known yet");

        // Found through the browse once: the look-up proves it and its address is kept.
        directory.services(&[service("a._mac2win._tcp.local", A, "p", 7000)], &mut core);
        assert!(directory.handle(&looked_up(1, &device_id(A), Trust::Paired), &mut core));
        assert!(directory.devices()[0].paired);
        let reopened = KnownAddresses::open(scratch.file()).unwrap();
        assert_eq!(reopened.get(&device_id(A)), Some(&Target::new("192.168.1.20", 7000).unwrap()));
        assert_eq!(directory.panel_opened(&mut core), 0, "a browsed peer needs no direct try");

        // Multicast stops reaching this device: the browse loses it.
        directory.services(&[], &mut core);
        assert!(directory.devices().is_empty());
        assert_eq!(directory.panel_opened(&mut core), 1);
        assert_eq!(core.requests.last().unwrap().port, 7000);
        assert_eq!(directory.panel_opened(&mut core), 0, "one at a time");
        assert!(directory.handle(&looked_up(2, &device_id(A), Trust::Paired), &mut core));
        assert_eq!(directory.devices().len(), 1, "found at the last address");
        assert!(directory.devices()[0].paired);

        // Each open checks it again, and a failure takes the row away.
        assert_eq!(directory.panel_opened(&mut core), 1);
        assert!(directory.handle(&failed(3), &mut core));
        assert!(directory.devices().is_empty());
        assert_eq!(core.requests.len(), 3, "a failure does not retry by itself");
    }

    #[test]
    fn a_direct_answer_from_another_device_is_dropped() {
        let mut core = FakeCore::default();
        let mut known = KnownAddresses::default();
        known.remember(&device_id(A), &Target::new("10.0.0.9", 9).unwrap()).unwrap();
        let mut directory = Directory::new(OWN, known);
        directory.set_paired(&[pair(A)]);
        assert_eq!(directory.panel_opened(&mut core), 1);
        // Same advertised id, different certificate: the prefix check alone would pass it.
        let impostor = format!("{A}{}", "2".repeat(48));
        assert!(!directory.handle(&looked_up(1, &impostor, Trust::Unpaired), &mut core));
        assert!(directory.devices().is_empty());
    }

    #[test]
    fn unpairing_drops_the_address_and_the_direct_row() {
        let scratch = Scratch::new("unpair");
        let mut core = FakeCore::default();
        let mut known = KnownAddresses::open(scratch.file()).unwrap();
        known.remember(&device_id(A), &Target::new("10.0.0.9", 9).unwrap()).unwrap();
        known.remember(&device_id(B), &Target::new("10.0.0.8", 8).unwrap()).unwrap();
        let mut directory = Directory::new(OWN, known);
        directory.set_paired(&[pair(A), pair(B)]);
        assert_eq!(directory.panel_opened(&mut core), 2);
        directory.handle(&looked_up(1, &device_id(A), Trust::Paired), &mut core);
        assert_eq!(directory.devices().len(), 1);
        assert!(directory.set_paired(&[pair(B)]));
        assert!(directory.devices().is_empty());
        let reopened = KnownAddresses::open(scratch.file()).unwrap();
        assert_eq!(reopened.get(&device_id(A)), None);
        assert!(reopened.get(&device_id(B)).is_some());
    }

    #[test]
    fn an_unpaired_answer_records_no_address() {
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::default());
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 1)], &mut core);
        directory.handle(&looked_up(1, &device_id(A), Trust::Unpaired), &mut core);
        assert_eq!(directory.known().get(&device_id(A)), None);
        // A peer that claims pairing but is not in the store gets no address either.
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 2)], &mut core);
        directory.handle(&looked_up(2, &device_id(A), Trust::Paired), &mut core);
        assert_eq!(directory.known().get(&device_id(A)), None);
        assert!(!directory.devices()[0].paired);
    }

    #[test]
    fn a_browse_finding_a_direct_device_takes_over_its_row() {
        let mut core = FakeCore::default();
        let mut known = KnownAddresses::default();
        known.remember(&device_id(A), &Target::new("10.0.0.9", 9).unwrap()).unwrap();
        let mut directory = Directory::new(OWN, known);
        directory.set_paired(&[pair(A)]);
        directory.panel_opened(&mut core);
        directory.handle(&looked_up(1, &device_id(A), Trust::Paired), &mut core);
        assert_eq!(directory.devices()[0].target.port, 9);
        assert!(directory.services(&[service("a._mac2win._tcp.local", A, "p", 7000)], &mut core));
        assert_eq!(directory.devices()[0].target.port, 9, "until the browsed record is proven");
        directory.handle(&looked_up(2, &device_id(A), Trust::Paired), &mut core);
        assert_eq!(directory.devices()[0].target.port, 7000);
        assert_eq!(directory.panel_opened(&mut core), 0, "a proven record needs no direct try");
    }

    #[test]
    fn a_browse_during_a_direct_look_up_is_looked_up_after_it() {
        for (case, answer) in [("found", looked_up(1, &device_id(A), Trust::Paired)), ("failed", failed(1))] {
            let mut core = FakeCore::default();
            let mut known = KnownAddresses::default();
            known.remember(&device_id(A), &Target::new("10.0.0.9", 9).unwrap()).unwrap();
            let mut directory = Directory::new(OWN, known);
            directory.set_paired(&[pair(A)]);
            directory.panel_opened(&mut core);
            directory.services(&[service("a._mac2win._tcp.local", A, "p", 7000)], &mut core);
            assert_eq!(core.requests.len(), 1, "one look-up per device at a time");
            directory.handle(&answer, &mut core);
            assert_eq!(core.requests.len(), 2, "{case}: the browsed record is looked up next");
            assert_eq!(core.requests[1].port, 7000);
            assert!(directory.handle(&looked_up(2, &device_id(A), Trust::Paired), &mut core));
            let rows = directory.devices();
            assert_eq!(rows.len(), 1, "{case}");
            assert_eq!(rows[0].target.port, 7000);
            assert!(rows[0].paired);
        }
    }

    #[test]
    fn a_change_during_a_look_up_of_another_device_is_still_looked_up() {
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::default());
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 1)], &mut core);
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 2)], &mut core);
        // The first answer's certificate is another device's: dropped, but the change stands.
        assert!(!directory.handle(&looked_up(1, &device_id(B), Trust::Unpaired), &mut core));
        assert_eq!(core.requests.len(), 2);
        assert_eq!(core.requests[1].port, 2);
    }

    fn identity_failed(id: u64) -> Event {
        Event::LookUpFailed { id, reason: "identity", detail: String::new() }
    }

    #[test]
    fn a_strangers_record_with_a_paired_id_does_not_stop_the_direct_try() {
        let mut core = FakeCore::default();
        let mut known = KnownAddresses::default();
        known.remember(&device_id(A), &Target::new("10.0.0.9", 9).unwrap()).unwrap();
        let mut directory = Directory::new(OWN, known);
        directory.set_paired(&[pair(A)]);
        // A stranger advertises the paired device's id under its exact instance name.
        let stranger = service(&format!("{A}._mac2win._tcp.local"), A, "p", 6000);
        directory.services(std::slice::from_ref(&stranger), &mut core);
        assert_eq!(core.requests[0].port, 6000);
        assert!(!directory.handle(&identity_failed(1), &mut core));
        directory.panel_opened(&mut core);
        assert_eq!(core.requests[1].port, 9, "the direct try runs first");
        assert!(directory.handle(&looked_up(2, &device_id(A), Trust::Paired), &mut core));
        let rows = directory.devices();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].target.port, rows[0].paired), (9, true));
        // The stranger's record is looked up once more after the direct answer, and failing
        // again leaves the row alone.
        assert_eq!(core.requests[2].port, 6000);
        assert!(!directory.handle(&identity_failed(3), &mut core));
        assert_eq!(directory.devices()[0].target.port, 9);
        // The stranger's record going away leaves the row too.
        directory.services(&[], &mut core);
        assert_eq!(directory.devices().len(), 1);
    }

    #[test]
    fn a_record_that_keeps_changing_does_not_starve_the_direct_try() {
        let mut core = FakeCore::default();
        let mut known = KnownAddresses::default();
        known.remember(&device_id(A), &Target::new("10.0.0.9", 9).unwrap()).unwrap();
        let mut directory = Directory::new(OWN, known);
        directory.set_paired(&[pair(A)]);
        // A stranger's record with the paired id toggles `vis`, so a browsed look-up of the id
        // is always running: each change marks it outdated, and each answer starts the next.
        let fake = |vis| [service("a._mac2win._tcp.local", A, vis, 6000)];
        directory.services(&fake("p"), &mut core);
        directory.services(&fake("e"), &mut core);
        assert!(!directory.handle(&identity_failed(1), &mut core));
        assert_eq!(core.requests.len(), 2, "the change is looked up");
        directory.services(&fake("p"), &mut core);
        assert_eq!(directory.panel_opened(&mut core), 1, "the direct try runs beside it");
        assert_eq!(core.requests[2].port, 9);
        directory.services(&fake("e"), &mut core);
        assert_eq!(directory.panel_opened(&mut core), 0, "one direct try per device at a time");
        assert_eq!(core.requests.len(), 3);
        assert!(directory.handle(&looked_up(3, &device_id(A), Trust::Paired), &mut core));
        let rows = directory.devices();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].target.port, rows[0].paired), (9, true));
        assert_eq!(core.requests.len(), 3, "the browsed look-up still runs");
        // Its answer leaves the direct row, and the change during it is looked up next.
        assert!(!directory.handle(&identity_failed(2), &mut core));
        assert_eq!(core.requests.len(), 4);
        assert_eq!(core.requests[3].port, 6000);
        assert_eq!(directory.devices()[0].target.port, 9);
        // The next open tries the last known address again, beside the browsed look-up.
        assert_eq!(directory.panel_opened(&mut core), 1);
        assert_eq!(core.requests[4].port, 9);
    }

    #[test]
    fn a_change_held_back_by_a_direct_try_is_looked_up_once_after_it() {
        let mut core = FakeCore::default();
        let mut known = KnownAddresses::default();
        known.remember(&device_id(A), &Target::new("10.0.0.9", 9).unwrap()).unwrap();
        let mut directory = Directory::new(OWN, known);
        directory.set_paired(&[pair(A)]);
        directory.services(&[service("a._mac2win._tcp.local", A, "p", 6000)], &mut core);
        assert_eq!(directory.panel_opened(&mut core), 1);
        directory.services(&[service("a._mac2win._tcp.local", A, "e", 6000)], &mut core);
        assert!(!directory.handle(&identity_failed(1), &mut core));
        assert_eq!(core.requests.len(), 2, "the change waits for the direct try");
        assert!(directory.handle(&looked_up(2, &device_id(A), Trust::Paired), &mut core));
        assert_eq!(core.requests[2].port, 6000, "and follows its answer");
        // That follow-up stood for the failure, so the next open has no retry to add.
        assert_eq!(directory.panel_opened(&mut core), 1);
        assert_eq!(core.requests[3].port, 9);
        assert!(!directory.handle(&identity_failed(3), &mut core));
        assert_eq!(core.requests.len(), 4, "no look-up after it");
    }

    #[test]
    fn a_browsed_proof_during_a_direct_try_keeps_the_row() {
        for (case, answer) in [("found", looked_up(2, &device_id(A), Trust::Paired)), ("failed", failed(2))] {
            let mut core = FakeCore::default();
            let mut known = KnownAddresses::default();
            known.remember(&device_id(A), &Target::new("10.0.0.9", 9).unwrap()).unwrap();
            let mut directory = Directory::new(OWN, known);
            directory.set_paired(&[pair(A)]);
            directory.services(&[service("a._mac2win._tcp.local", A, "p", 7000)], &mut core);
            assert_eq!(directory.panel_opened(&mut core), 1, "{case}");
            assert_eq!(core.requests[1].port, 9);
            assert!(directory.handle(&looked_up(1, &device_id(A), Trust::Paired), &mut core));
            // The direct answer comes after the browsed proof, which stands for the device.
            assert!(!directory.handle(&answer, &mut core), "{case}");
            let rows = directory.devices();
            assert_eq!(rows.len(), 1, "{case}");
            assert_eq!((rows[0].target.port, rows[0].paired), (7000, true), "{case}");
            assert_eq!(directory.known().get(&device_id(A)).unwrap().port, 7000, "{case}");
            assert_eq!(directory.panel_opened(&mut core), 0, "{case}: a proven record needs none");
            assert_eq!(core.requests.len(), 2, "{case}");
        }
    }

    #[test]
    fn a_failed_identity_check_unproves_a_browsed_row() {
        let mut core = FakeCore::default();
        let mut known = KnownAddresses::default();
        known.remember(&device_id(A), &Target::new("10.0.0.9", 9).unwrap()).unwrap();
        let mut directory = Directory::new(OWN, known);
        directory.set_paired(&[pair(A)]);
        directory.services(&[service("a._mac2win._tcp.local", A, "p", 7000)], &mut core);
        directory.handle(&looked_up(1, &device_id(A), Trust::Paired), &mut core);
        assert_eq!(directory.panel_opened(&mut core), 0, "a proven record needs no direct try");
        // The record now points somewhere else, and that place is not the device.
        directory.services(&[service("a._mac2win._tcp.local", A, "p", 6000)], &mut core);
        assert!(directory.handle(&identity_failed(2), &mut core), "the row goes");
        assert!(directory.devices().is_empty());
        assert_eq!(directory.panel_opened(&mut core), 1, "the direct try; the retry follows it");
        assert_eq!(core.requests[2].port, 7000, "where the look-up last found it");
    }

    #[test]
    fn of_two_instances_with_one_id_the_one_named_for_it_wins() {
        let mut table = PeerTable::new(OWN);
        // DNS-SD renames the second instance that wants a name, so the real device can be
        // the renamed one, and a space sorts before the dot.
        let renamed = service(&format!("{A} (2)._mac2win._tcp.local"), A, "p", 1);
        let exact = service(&format!("{A}._mac2win._tcp.local"), A, "p", 2);
        table.update(&[renamed.clone(), exact.clone()]);
        assert_eq!(table.peers()[A].instance, exact.instance);
        // The first label must be the whole id.
        let longer = service(&format!("{A}0._mac2win._tcp.local"), A, "p", 3);
        let mut table = PeerTable::new(OWN);
        table.update(&[longer, renamed.clone()]);
        assert_eq!(table.peers()[A].instance, renamed.instance);
    }

    #[test]
    fn of_two_instances_with_one_id_the_proven_one_stays() {
        let mut core = FakeCore::default();
        let mut directory = Directory::new(OWN, KnownAddresses::default());
        let real = service("a2._mac2win._tcp.local", A, "e", 2);
        directory.services(std::slice::from_ref(&real), &mut core);
        directory.handle(&looked_up(1, &device_id(A), Trust::Unpaired), &mut core);
        // A stranger's instance that sorts first by name does not take the place.
        let stranger = service("a1._mac2win._tcp.local", A, "e", 1);
        directory.services(&[stranger, real], &mut core);
        assert_eq!(core.requests.len(), 1, "nothing changed");
        assert_eq!(directory.devices()[0].target.port, 2);
    }

    #[test]
    fn the_address_file_is_strict_and_never_overwritten_when_broken() {
        let scratch = Scratch::new("strict");
        fs::write(scratch.file(), "not json").unwrap();
        assert!(matches!(KnownAddresses::open(scratch.file()), Err(StoreError::Format(_))));
        assert_eq!(fs::read_to_string(scratch.file()).unwrap(), "not json");
        fs::write(scratch.file(), r#"{"version":2,"addresses":{}}"#).unwrap();
        assert!(KnownAddresses::open(scratch.file()).is_err());
        let bad_port = format!(r#"{{"version":1,"addresses":{{"{}":{{"host":"h","port":0}}}}}}"#, device_id(A));
        fs::write(scratch.file(), bad_port).unwrap();
        assert!(KnownAddresses::open(scratch.file()).is_err());
        fs::write(scratch.file(), r#"{"version":1,"addresses":{"ab":{"host":"h","port":1}}}"#).unwrap();
        assert!(KnownAddresses::open(scratch.file()).is_err());
        fs::remove_file(scratch.file()).unwrap();
        let mut empty = KnownAddresses::open(scratch.file()).unwrap();
        assert!(!scratch.file().exists(), "opening writes nothing");
        assert!(empty.remember("short", &Target::new("h", 1).unwrap()).is_err());
        empty.remember(&device_id(A), &Target::new("h", 1).unwrap()).unwrap();
        assert!(scratch.file().exists());
        assert!(!scratch.0.join("addresses.json.tmp").exists());
    }

    use AdvertiseAction::{Deregister, Register};

    const E: Visibility = Visibility::Everyone;
    const P: Visibility = Visibility::Paired;

    #[test]
    fn advertiser_registers_at_start_and_goes_live_on_the_answer() {
        let mut ad = Advertiser::new(P);
        assert_eq!(ad.start(0), Some(Register { number: 1, visibility: P }));
        assert_eq!(ad.current(), Some(1));
        assert_eq!(ad.live(), None);
        assert_eq!(ad.answered(1, true, 900), None);
        assert_eq!(ad.live(), Some(P));
    }

    #[test]
    fn advertiser_changes_the_record_one_request_at_a_time() {
        let mut ad = Advertiser::new(P);
        ad.start(0);
        ad.answered(1, true, 900);
        assert_eq!(ad.want(E, 1000), Some(Deregister { number: 1 }));
        assert_eq!(ad.current(), None);
        // The deregistration's answer carries the same number.
        assert_eq!(ad.answered(1, true, 1100), Some(Register { number: 2, visibility: E }));
        assert_eq!(ad.answered(2, true, 2000), None);
        assert_eq!(ad.live(), Some(E));
    }

    #[test]
    fn advertiser_quick_flips_end_with_one_record_matching_the_switch() {
        let mut ad = Advertiser::new(P);
        ad.start(0);
        ad.answered(1, true, 900);
        let mut actions = Vec::new();
        let mut now = 1000;
        // Six flips 0.7 s apart, each before any answer: only the first acts.
        for flip in 0..6 {
            let wanted = if flip % 2 == 0 { E } else { P };
            actions.extend(ad.want(wanted, now));
            now += 700;
        }
        assert_eq!(actions, vec![Deregister { number: 1 }]);
        // The switch ended Off, as it started, so the deregistration's answer registers `p`.
        assert_eq!(ad.answered(1, true, now), Some(Register { number: 2, visibility: P }));
        assert_eq!(ad.answered(2, true, now + 900), None);
        assert_eq!(ad.live(), Some(P));
        assert_eq!(ad.current(), Some(2));
    }

    #[test]
    fn advertiser_a_change_during_a_registration_waits_for_its_answer() {
        let mut ad = Advertiser::new(P);
        ad.start(0);
        assert_eq!(ad.want(E, 100), None);
        assert_eq!(ad.answered(1, true, 900), Some(Deregister { number: 1 }));
        assert_eq!(ad.answered(1, true, 1000), Some(Register { number: 2, visibility: E }));
    }

    #[test]
    fn advertiser_ignores_old_answers() {
        let mut ad = Advertiser::new(P);
        ad.start(0);
        ad.answered(1, true, 900);
        ad.want(E, 1000);
        ad.answered(1, true, 1100);
        // A late or repeated answer for request 1 changes nothing.
        assert_eq!(ad.answered(1, true, 1200), None);
        assert_eq!(ad.answered(1, false, 1200), None);
        assert_eq!(ad.refused(1, 1200), None);
        assert_eq!(ad.answered(7, true, 1200), None);
        assert_eq!(ad.answered(2, true, 1300), None);
        assert_eq!(ad.live(), Some(E));
    }

    #[test]
    fn advertiser_a_failure_waits_for_the_panel_unless_the_switch_moved() {
        let mut ad = Advertiser::new(P);
        ad.start(0);
        assert_eq!(ad.answered(1, false, 900), None);
        assert_eq!(ad.current(), None);
        assert_eq!(ad.panel_opened(5000), Some(Register { number: 2, visibility: P }));

        let mut ad = Advertiser::new(P);
        ad.start(0);
        ad.want(E, 100);
        assert_eq!(ad.answered(1, false, 900), Some(Register { number: 2, visibility: E }));

        let mut ad = Advertiser::new(P);
        assert_eq!(ad.start(0), Some(Register { number: 1, visibility: P }));
        assert_eq!(ad.refused(1, 0), None);
        assert_eq!(ad.want(E, 100), Some(Register { number: 2, visibility: E }));
    }

    #[test]
    fn advertiser_a_live_record_the_os_dropped_is_registered_again_on_open() {
        let mut ad = Advertiser::new(P);
        ad.start(0);
        ad.answered(1, true, 900);
        assert_eq!(ad.answered(1, false, 5000), None);
        assert_eq!(ad.live(), None);
        assert_eq!(ad.panel_opened(6000), Some(Register { number: 2, visibility: P }));
    }

    #[test]
    fn advertiser_a_refused_deregistration_registers_at_once() {
        let mut ad = Advertiser::new(P);
        ad.start(0);
        ad.answered(1, true, 900);
        ad.want(E, 1000);
        assert_eq!(ad.refused(1, 1000), Some(Register { number: 2, visibility: E }));
    }

    #[test]
    fn advertiser_missing_answers_are_given_up_on_a_late_enough_open() {
        let mut ad = Advertiser::new(P);
        ad.start(0);
        // Not late yet: keep waiting.
        assert_eq!(ad.panel_opened(ADVERTISE_PATIENCE_MS - 1), None);
        // A registration that never answered may be on the network, so it goes off first.
        assert_eq!(ad.panel_opened(ADVERTISE_PATIENCE_MS), Some(Deregister { number: 1 }));
        let now = ADVERTISE_PATIENCE_MS;
        assert_eq!(ad.panel_opened(now + 1), None);
        assert_eq!(
            ad.panel_opened(now + ADVERTISE_PATIENCE_MS),
            Some(Register { number: 2, visibility: P })
        );
        assert_eq!(ad.answered(1, true, now + ADVERTISE_PATIENCE_MS + 1), None);
        assert_eq!(ad.answered(2, true, now + ADVERTISE_PATIENCE_MS + 2), None);
        assert_eq!(ad.live(), Some(P));
    }

    #[test]
    fn advertiser_open_changes_nothing_when_all_is_well() {
        let mut ad = Advertiser::new(E);
        ad.start(0);
        ad.answered(1, true, 900);
        assert_eq!(ad.panel_opened(100_000), None);
        assert_eq!(ad.live(), Some(E));
    }

    fn mac(name: &str, id: char, paired: bool, control: bool) -> Seen {
        Seen {
            id: id.to_string().repeat(16),
            device_id: id.to_string().repeat(64),
            name: name.into(),
            model: "MacBook".into(),
            os: Os::Macos,
            paired,
            heif: true,
            accepting: true,
            control,
            target: Target::new("mac.local.", 1).expect("target"),
        }
    }

    #[test]
    fn the_toggle_controls_a_paired_mac_that_takes_it_first() {
        let pick = |devices: Vec<Seen>| control_target(&devices).cloned();
        assert_eq!(pick(Vec::new()), None);
        let stranger = mac("A", 'a', false, true);
        let refuses = mac("B", 'b', true, false);
        let takes = mac("C", 'c', true, true);
        let mut pc = mac("D", 'd', true, true);
        pc.os = Os::Windows;
        assert_eq!(pick(vec![stranger.clone(), pc.clone()]), None);
        assert_eq!(pick(vec![stranger.clone(), refuses.clone()]), Some(refuses.clone()));
        assert_eq!(pick(vec![refuses.clone(), takes.clone(), pc]), Some(takes.clone()));
        let also = mac("B", 'e', true, true);
        assert_eq!(pick(vec![takes, also.clone(), refuses]), Some(also));
    }
}
