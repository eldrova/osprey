//! Device identity: a self-signed Ed25519 certificate and the device id derived from it.
//!
//! The private key and the certificate DER are both kept in a `SecretStore`. The
//! certificate is stored, not rebuilt on load, so the device id cannot change when
//! rcgen changes its encoding. docs/protocol.md section 1 gives the advertised id.

use std::fmt::{self, Write as _};

use rcgen::{Certificate, CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ED25519, SerialNumber};
use sha2::{Digest, Sha256};

use crate::store::{SecretStore, StoreError};

/// Secret store name for the PKCS#8 DER private key.
pub const PRIVATE_KEY_NAME: &str = "identity.key";
/// Secret store name for the certificate DER.
pub const CERTIFICATE_NAME: &str = "identity.cert";

/// Length of the advertised device id, the prefix of `device_id`.
pub const ADVERTISED_ID_LEN: usize = 16;

/// Errors from loading or creating the identity.
#[derive(Debug)]
pub enum IdentityError {
    /// The secret store failed.
    Store(StoreError),
    /// rcgen could not generate, parse or sign with the key.
    Certificate(rcgen::Error),
    /// A private key is stored but its certificate is not. The identity is not
    /// replaced, because that would change the device id silently.
    MissingCertificate,
    /// The stored private key is not PKCS#8 DER.
    InvalidKey,
    /// The stored private key is not Ed25519.
    NotEd25519,
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IdentityError::Store(err) => write!(f, "{err}"),
            IdentityError::Certificate(err) => write!(f, "certificate operation failed: {err}"),
            IdentityError::MissingCertificate => {
                write!(f, "identity private key is stored without its certificate")
            }
            IdentityError::InvalidKey => write!(f, "identity private key is not PKCS#8 DER"),
            IdentityError::NotEd25519 => write!(f, "identity private key is not Ed25519"),
        }
    }
}

impl std::error::Error for IdentityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            IdentityError::Store(err) => Some(err),
            IdentityError::Certificate(err) => Some(err),
            IdentityError::MissingCertificate
            | IdentityError::InvalidKey
            | IdentityError::NotEd25519 => None,
        }
    }
}

impl From<StoreError> for IdentityError {
    fn from(err: StoreError) -> Self {
        IdentityError::Store(err)
    }
}

impl From<rcgen::Error> for IdentityError {
    fn from(err: rcgen::Error) -> Self {
        IdentityError::Certificate(err)
    }
}

/// This device's TLS identity.
pub struct Identity {
    private_key_der: Vec<u8>,
    cert_der: Vec<u8>,
    device_id: String,
}

impl Identity {
    /// Loads the identity from `secrets`, or creates and saves a new one when no key is stored.
    ///
    /// The certificate is saved before the key. A crash between the two writes leaves
    /// no key, so the next call creates a fresh identity; the unused certificate is replaced.
    pub fn load_or_create(secrets: &mut dyn SecretStore) -> Result<Self, IdentityError> {
        if let Some(private_key_der) = secrets.get(PRIVATE_KEY_NAME)? {
            let cert_der = secrets
                .get(CERTIFICATE_NAME)?
                .ok_or(IdentityError::MissingCertificate)?;
            return Self::from_parts(private_key_der, cert_der);
        }

        let key = KeyPair::generate_for(&PKCS_ED25519)?;
        let cert = build_certificate(&key)?;
        let cert_der: Vec<u8> = cert.der().to_vec();
        let private_key_der = key.serialize_der();
        secrets.set(CERTIFICATE_NAME, &cert_der)?;
        secrets.set(PRIVATE_KEY_NAME, &private_key_der)?;
        Self::from_parts(private_key_der, cert_der)
    }

    fn from_parts(private_key_der: Vec<u8>, cert_der: Vec<u8>) -> Result<Self, IdentityError> {
        let key_input = private_key_der
            .as_slice()
            .try_into()
            .map_err(|_| IdentityError::InvalidKey)?;
        let key = KeyPair::from_der_and_sign_algo(&key_input, &PKCS_ED25519)?;
        if key.algorithm() != &PKCS_ED25519 {
            return Err(IdentityError::NotEd25519);
        }
        let device_id = device_id_of_certificate(&cert_der);
        Ok(Self {
            private_key_der,
            cert_der,
            device_id,
        })
    }

    /// The device id: 64 lowercase hex characters, the SHA-256 of the certificate DER.
    ///
    /// This is the certificate fingerprint that US-005 compares against pinned peers.
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// The first 16 hex characters of `device_id`, used in the TXT `id` key.
    pub fn advertised_id(&self) -> &str {
        &self.device_id[..ADVERTISED_ID_LEN]
    }

    /// The certificate in DER form.
    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    /// The private key in PKCS#8 DER form. Secret: pass it only to the TLS layer.
    pub fn private_key_der(&self) -> &[u8] {
        &self.private_key_der
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

/// Derives a device id from a certificate in DER form: the lowercase hex SHA-256 of the bytes.
pub fn device_id_of_certificate(cert_der: &[u8]) -> String {
    let digest = Sha256::digest(cert_der);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Builds the self-signed certificate. It carries a fixed common name and a serial
/// derived from the public key, and no device name.
fn build_certificate(key: &KeyPair) -> Result<Certificate, rcgen::Error> {
    let mut subject = DistinguishedName::new();
    subject.push(DnType::CommonName, "Mac2Windows device");

    let serial = Sha256::digest(key.public_key_raw());
    let mut serial_bytes = serial[..16].to_vec();
    serial_bytes[0] &= 0x7f;

    let mut params = CertificateParams::default();
    params.distinguished_name = subject;
    params.serial_number = Some(SerialNumber::from_slice(&serial_bytes));
    params.self_signed(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemorySecretStore;

    fn is_lower_hex(text: &str) -> bool {
        text.bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    #[test]
    fn device_id_is_sha256_of_the_certificate_der() {
        // SHA-256 of "abc" from FIPS 180-4.
        assert_eq!(
            device_id_of_certificate(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn new_identity_has_64_hex_device_id_and_16_char_advertised_id() {
        let identity = Identity::load_or_create(&mut MemorySecretStore::default()).unwrap();
        assert_eq!(identity.device_id().len(), 64);
        assert!(is_lower_hex(identity.device_id()));
        assert_eq!(identity.device_id(), device_id_of_certificate(identity.cert_der()));
        assert_eq!(identity.advertised_id(), &identity.device_id()[..16]);
    }

    #[test]
    fn certificate_is_ed25519_self_signed_with_its_own_key() {
        let identity = Identity::load_or_create(&mut MemorySecretStore::default()).unwrap();
        // OID 1.3.101.112 (id-Ed25519) as DER: 06 03 2B 65 70. It appears in both the
        // signature algorithm and the subject public key info.
        let ed25519_oid = [0x06, 0x03, 0x2b, 0x65, 0x70];
        let occurrences = identity
            .cert_der()
            .windows(ed25519_oid.len())
            .filter(|window| *window == ed25519_oid)
            .count();
        assert!(occurrences >= 2, "expected Ed25519 OID in signature and key fields");

        let key_input = identity.private_key_der().try_into().unwrap();
        let key = KeyPair::from_der_and_sign_algo(&key_input, &PKCS_ED25519).unwrap();
        assert_eq!(key.algorithm(), &PKCS_ED25519);
    }

    #[test]
    fn identity_loaded_twice_keeps_the_same_device_id() {
        let mut store = MemorySecretStore::default();
        let created = Identity::load_or_create(&mut store).unwrap();

        // Each load starts from a copy of the saved store, as a restarted app would.
        let first = Identity::load_or_create(&mut store.clone()).unwrap();
        let second = Identity::load_or_create(&mut store.clone()).unwrap();

        assert_eq!(created.device_id(), first.device_id());
        assert_eq!(first.device_id(), second.device_id());
        assert_eq!(created.cert_der(), second.cert_der());
        assert_eq!(created.private_key_der(), second.private_key_der());
    }

    #[test]
    fn separate_stores_get_different_device_ids() {
        let first = Identity::load_or_create(&mut MemorySecretStore::default()).unwrap();
        let second = Identity::load_or_create(&mut MemorySecretStore::default()).unwrap();
        assert_ne!(first.device_id(), second.device_id());
    }

    #[test]
    fn private_key_without_certificate_is_an_error() {
        let mut full = MemorySecretStore::default();
        let created = Identity::load_or_create(&mut full).unwrap();

        let mut partial = MemorySecretStore::default();
        partial
            .set(PRIVATE_KEY_NAME, created.private_key_der())
            .unwrap();
        assert!(matches!(
            Identity::load_or_create(&mut partial),
            Err(IdentityError::MissingCertificate)
        ));
        // Nothing was replaced, so the stored key is still the original one.
        assert_eq!(
            partial.get(PRIVATE_KEY_NAME).unwrap().as_deref(),
            Some(created.private_key_der())
        );
    }

    /// Takes the first write and refuses the rest, as a store whose disk filled up.
    #[derive(Default)]
    struct OneWrite(MemorySecretStore, usize);

    impl SecretStore for OneWrite {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
            self.0.get(name)
        }

        fn set(&mut self, name: &str, value: &[u8]) -> Result<(), StoreError> {
            self.1 += 1;
            if self.1 > 1 {
                return Err(StoreError::Platform("full".to_owned()));
            }
            self.0.set(name, value)
        }
    }

    #[test]
    fn a_failed_second_write_leaves_no_key_so_the_next_start_works() {
        let mut store = OneWrite::default();
        assert!(Identity::load_or_create(&mut store).is_err());
        assert_eq!(store.get(PRIVATE_KEY_NAME).unwrap(), None, "the key goes last");
        // A later start with a working store makes an identity over the lone certificate.
        let mut next = store.0.clone();
        let identity = Identity::load_or_create(&mut next).unwrap();
        assert_eq!(Identity::load_or_create(&mut next).unwrap().device_id(), identity.device_id());
    }

    #[test]
    fn corrupt_private_key_is_an_error_and_is_not_replaced() {
        let mut store = MemorySecretStore::default();
        store.set(PRIVATE_KEY_NAME, b"not a key").unwrap();
        store.set(CERTIFICATE_NAME, b"not a certificate").unwrap();
        assert!(Identity::load_or_create(&mut store).is_err());
        assert_eq!(
            store.get(PRIVATE_KEY_NAME).unwrap().as_deref(),
            Some(&b"not a key"[..])
        );
    }

    #[test]
    fn debug_output_does_not_include_key_bytes() {
        let identity = Identity::load_or_create(&mut MemorySecretStore::default()).unwrap();
        let text = format!("{identity:?}");
        assert!(text.contains(identity.device_id()));
        let key_hex: String = identity.private_key_der()[16..32]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(!text.contains(&key_hex));
    }
}
