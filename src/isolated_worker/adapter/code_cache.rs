//! Optional cross-process cache of the pinned official compiled module (#233).
//!
//! Off unless the trusted Host configuration names a directory. Each entry is
//! one file written by rename after a successful compile-only Worker run:
//! magic, an HMAC-SHA256 over the identity and the code, then the code. The
//! HMAC key is random and stored under current-user DPAPI. A load returns code
//! only when the identity and the HMAC match; anything else is a miss and the
//! caller compiles as before.
//!
//! Trust: this detects other users' and offline modification and corruption.
//! A process running as the same user can use the same DPAPI key; such a
//! process can already change this user's IME installation and configuration.
use super::{fail, sha256};
use crate::node::CoreError;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"DIYCC001";
const KEY_FILE: &str = "cache-key.dpapi";
const MAX_KEY_FILE: u64 = 4096;
/// Compiled official module bound; larger entries are never written or read.
pub(super) const MAX_CODE: usize = 64 * 1024 * 1024;

pub(in crate::isolated_worker) struct PersistentCodeCache {
    root: PathBuf,
}

impl PersistentCodeCache {
    pub(in crate::isolated_worker) fn open(root: &Path) -> Result<Self, CoreError> {
        if !root.is_absolute() {
            return Err(fail("code-cache", "cache directory must be absolute"));
        }
        fs::create_dir_all(root).map_err(|_| fail("code-cache", "cache directory unavailable"))?;
        let root = fs::canonicalize(root)
            .map_err(|_| fail("code-cache", "cache directory unavailable"))?;
        Ok(Self { root })
    }

    fn entry(&self, identity: &str) -> Result<PathBuf, CoreError> {
        Ok(self
            .root
            .join(format!("{}.cwasm", sha256(identity.as_bytes())?)))
    }

    /// Returns verified code for exactly this identity, or None (a miss).
    pub(in crate::isolated_worker) fn load(&self, identity: &str) -> Option<Vec<u8>> {
        let key = self.key(false).ok()??;
        let mut bytes = Vec::new();
        File::open(self.entry(identity).ok()?)
            .ok()?
            .take((MAGIC.len() + 32 + MAX_CODE + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() <= MAGIC.len() + 32
            || bytes.len() > MAGIC.len() + 32 + MAX_CODE
            || &bytes[..MAGIC.len()] != MAGIC
        {
            return None;
        }
        let (mac, code) = bytes[MAGIC.len()..].split_at(32);
        let expected = mac_for(&key, identity, code).ok()?;
        // Constant-time comparison of the stored and computed MACs.
        let difference = mac
            .iter()
            .zip(expected.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        (difference == 0).then(|| code.to_vec())
    }

    /// Best effort: a failed store leaves any previous entry or none.
    pub(in crate::isolated_worker) fn store(&self, identity: &str, code: &[u8]) {
        let _ = self.try_store(identity, code);
    }

    fn try_store(&self, identity: &str, code: &[u8]) -> Result<(), CoreError> {
        if code.is_empty() || code.len() > MAX_CODE {
            return Err(fail("code-cache", "compiled code outside cache bound"));
        }
        let key = self
            .key(true)?
            .ok_or_else(|| fail("code-cache", "cache key unavailable"))?;
        let mac = mac_for(&key, identity, code)?;
        let entry = self.entry(identity)?;
        let temporary = entry.with_extension(format!("tmp-{}", super::super::nonce_hex()?));
        let written = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|_| fail("code-cache", "cache entry unavailable"))?;
            file.write_all(MAGIC)
                .and_then(|()| file.write_all(&mac))
                .and_then(|()| file.write_all(code))
                .and_then(|()| file.sync_all())
                .map_err(|_| fail("code-cache", "cache entry write failed"))?;
            drop(file);
            fs::rename(&temporary, &entry)
                .map_err(|_| fail("code-cache", "cache entry publish failed"))
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }

    /// The DPAPI-protected random key; created once when `create` is set.
    fn key(&self, create: bool) -> Result<Option<[u8; 32]>, CoreError> {
        let path = self.root.join(KEY_FILE);
        match File::open(&path) {
            Ok(file) => {
                let mut sealed = Vec::new();
                file.take(MAX_KEY_FILE + 1)
                    .read_to_end(&mut sealed)
                    .map_err(|_| fail("code-cache", "cache key unreadable"))?;
                if sealed.len() as u64 > MAX_KEY_FILE {
                    return Err(fail("code-cache", "cache key too large"));
                }
                let key = dpapi(&sealed, false)?;
                <[u8; 32]>::try_from(key.as_slice())
                    .map(Some)
                    .map_err(|_| fail("code-cache", "invalid cache key"))
            }
            Err(_) if !create => Ok(None),
            Err(_) => {
                let key = super::super::random_bytes::<32>()?;
                let sealed = dpapi(&key, true)?;
                match OpenOptions::new().write(true).create_new(true).open(&path) {
                    Ok(mut file) => {
                        file.write_all(&sealed)
                            .and_then(|()| file.sync_all())
                            .map_err(|_| fail("code-cache", "cache key write failed"))?;
                        Ok(Some(key))
                    }
                    // Another Host created it first: use that key.
                    Err(_) => self.key(false),
                }
            }
        }
    }
}

fn mac_for(key: &[u8; 32], identity: &str, code: &[u8]) -> Result<[u8; 32], CoreError> {
    let mut input = Vec::with_capacity(identity.len() + 1 + code.len());
    input.extend_from_slice(identity.as_bytes());
    input.push(0);
    input.extend_from_slice(code);
    hmac_sha256(key, &input)
}

fn hmac_sha256(key: &[u8], input: &[u8]) -> Result<[u8; 32], CoreError> {
    use windows_sys::Win32::Security::Cryptography::*;
    struct Algorithm(BCRYPT_ALG_HANDLE);
    impl Drop for Algorithm {
        fn drop(&mut self) {
            unsafe {
                BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
    let mut algorithm = std::ptr::null_mut();
    let name = super::super::wide(std::ffi::OsStr::new("SHA256"));
    // SAFETY: valid out-pointer and NUL-terminated algorithm name.
    if unsafe {
        BCryptOpenAlgorithmProvider(
            &mut algorithm,
            name.as_ptr(),
            std::ptr::null(),
            BCRYPT_ALG_HANDLE_HMAC_FLAG,
        )
    } < 0
    {
        return Err(fail("code-cache", "HMAC provider unavailable"));
    }
    let algorithm = Algorithm(algorithm);
    let mut output = [0u8; 32];
    let key_length =
        u32::try_from(key.len()).map_err(|_| fail("code-cache", "HMAC key too large"))?;
    let length =
        u32::try_from(input.len()).map_err(|_| fail("code-cache", "HMAC input too large"))?;
    // SAFETY: the buffers outlive the call and lengths match them exactly.
    if unsafe {
        BCryptHash(
            algorithm.0,
            key.as_ptr(),
            key_length,
            input.as_ptr(),
            length,
            output.as_mut_ptr(),
            32,
        )
    } < 0
    {
        return Err(fail("code-cache", "HMAC failed"));
    }
    Ok(output)
}

fn dpapi(bytes: &[u8], protect: bool) -> Result<Vec<u8>, CoreError> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let entropy = b"DIYIME2.CompiledCodeCache.v1";
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(|_| fail("code-cache", "key too large"))?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let salt = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: valid input blobs; DPAPI allocates the output with LocalAlloc.
    let result = unsafe {
        if protect {
            CryptProtectData(
                &input,
                std::ptr::null(),
                &salt,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &salt,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if result == 0 || output.pbData.is_null() || output.cbData as u64 > MAX_KEY_FILE {
        if !output.pbData.is_null() {
            // SAFETY: allocated by DPAPI.
            unsafe { LocalFree(output.pbData.cast()) };
        }
        return Err(fail("code-cache", "current-user key protection failed"));
    }
    // SAFETY: DPAPI returned cbData valid bytes at pbData.
    let value =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    // SAFETY: allocated by DPAPI.
    unsafe { LocalFree(output.pbData.cast()) };
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache() -> (PersistentCodeCache, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "diyime-code-cache-test-{}",
            super::super::super::nonce_hex().unwrap()
        ));
        (PersistentCodeCache::open(&root).unwrap(), root)
    }

    #[test]
    fn stored_code_round_trips_only_for_the_same_identity() {
        let (cache, root) = cache();
        assert!(cache.load("identity-a").is_none(), "empty cache is a miss");
        cache.store("identity-a", b"compiled code");
        assert_eq!(
            cache.load("identity-a").as_deref(),
            Some(&b"compiled code"[..])
        );
        assert!(cache.load("identity-b").is_none());
        // A reopened cache uses the same DPAPI-protected key.
        let reopened = PersistentCodeCache::open(&root).unwrap();
        assert_eq!(
            reopened.load("identity-a").as_deref(),
            Some(&b"compiled code"[..])
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn modified_moved_or_truncated_entries_are_misses() {
        let (cache, root) = cache();
        cache.store("identity-a", b"compiled code");
        let entry = cache.entry("identity-a").unwrap();
        let original = fs::read(&entry).unwrap();

        let mut modified = original.clone();
        *modified.last_mut().unwrap() ^= 1;
        fs::write(&entry, &modified).unwrap();
        assert!(cache.load("identity-a").is_none(), "modified code");

        fs::write(&entry, &original[..original.len() - 1]).unwrap();
        assert!(cache.load("identity-a").is_none(), "truncated code");

        // Another identity's valid entry copied under this identity's name.
        cache.store("identity-b", b"other code");
        fs::copy(cache.entry("identity-b").unwrap(), &entry).unwrap();
        assert!(cache.load("identity-a").is_none(), "moved entry");

        // A different key (e.g. another user's cache) never verifies.
        fs::write(&entry, &original).unwrap();
        fs::write(root.join(KEY_FILE), dpapi(&[7u8; 32], true).unwrap()).unwrap();
        assert!(cache.load("identity-a").is_none(), "different key");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn out_of_bound_code_is_never_written() {
        let (cache, root) = cache();
        cache.store("identity-a", b"");
        assert!(cache.load("identity-a").is_none());
        assert!(!cache.entry("identity-a").unwrap().exists());
        fs::remove_dir_all(root).unwrap();
    }
}
