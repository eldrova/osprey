//! The device's private key and certificate, sealed with DPAPI for the signed-in user.
//!
//! The file rules live in `m2w_core::store::ProtectedFileStore`, tested on the Mac: one file
//! per secret, only a missing file reads as nothing saved, a value that does not open is an
//! error and is never replaced. This module only seals and opens bytes.

use std::path::Path;

use m2w_core::store::{ProtectedFileStore, Protector, StoreError};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::w;

/// Mixed into every seal, so another program of this user that calls DPAPI without it cannot
/// open the key by accident. It is no secret: DPAPI's protection is the user's own key.
const ENTROPY: &[u8] = b"Mac2Windows device identity v1";

/// The folder of sealed files, under the app's data folder.
const FOLDER: &str = "secrets";

/// DPAPI in the user's scope, with no prompt ever.
pub struct Dpapi;

/// The store the engine reads its identity from.
pub fn store(data_dir: &Path) -> ProtectedFileStore<Dpapi> {
    ProtectedFileStore::new(data_dir.join(FOLDER), Dpapi)
}

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        // DPAPI only reads an input blob.
        pbData: bytes.as_ptr().cast_mut(),
    }
}

/// Copies what DPAPI allocated and frees it.
fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if out.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: DPAPI filled `cbData` bytes at `pbData`.
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    // SAFETY: the buffer DPAPI allocated with LocalAlloc, freed once.
    let _ = unsafe { LocalFree(Some(HLOCAL(out.pbData.cast()))) };
    bytes
}

fn too_large() -> StoreError {
    StoreError::Format("secret is too large".to_owned())
}

impl Protector for Dpapi {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, StoreError> {
        u32::try_from(plain.len()).map_err(|_| too_large())?;
        let (input, entropy) = (blob(plain), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: valid input blobs that outlive the call, and an out blob DPAPI fills.
        unsafe {
            CryptProtectData(&input, w!("Mac2Windows"), Some(&entropy), None, None,
                CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
        .map_err(|err| StoreError::Platform(format!("CryptProtectData: {err}")))?;
        Ok(take(out))
    }

    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>, StoreError> {
        u32::try_from(sealed.len()).map_err(|_| too_large())?;
        let (input, entropy) = (blob(sealed), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `protect`; no description is asked for.
        unsafe {
            CryptUnprotectData(&input, None, Some(&entropy), None, None,
                CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
        .map_err(|err| StoreError::Platform(format!("CryptUnprotectData: {err}")))?;
        Ok(take(out))
    }
}
