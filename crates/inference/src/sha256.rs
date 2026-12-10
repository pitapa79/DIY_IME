//! Windows 標準の BCrypt による SHA-256（ファイルを少しずつ読む）。

use std::{fs::File, io::Read, path::Path, ptr};

use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider,
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    BCryptOpenAlgorithmProvider,
};

struct Algorithm(BCRYPT_ALG_HANDLE);
impl Drop for Algorithm {
    fn drop(&mut self) {
        unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
    }
}

struct Hash(BCRYPT_HASH_HANDLE);
impl Drop for Hash {
    fn drop(&mut self) {
        unsafe { BCryptDestroyHash(self.0) };
    }
}

/// ファイル全体の SHA-256 を小文字16進で返す。
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let failed = || std::io::Error::other("BCrypt SHA-256 failed");
    let mut algorithm = ptr::null_mut();
    if unsafe {
        BCryptOpenAlgorithmProvider(&mut algorithm, BCRYPT_SHA256_ALGORITHM, ptr::null(), 0)
    } != 0
    {
        return Err(failed());
    }
    let algorithm = Algorithm(algorithm);
    let mut hash = ptr::null_mut();
    if unsafe {
        BCryptCreateHash(
            algorithm.0,
            &mut hash,
            ptr::null_mut(),
            0,
            ptr::null(),
            0,
            0,
        )
    } != 0
    {
        return Err(failed());
    }
    let hash = Hash(hash);
    let mut file = File::open(path)?;
    let mut buffer = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if unsafe { BCryptHashData(hash.0, buffer.as_ptr(), read as u32, 0) } != 0 {
            return Err(failed());
        }
    }
    let mut digest = [0u8; 32];
    if unsafe { BCryptFinishHash(hash.0, digest.as_mut_ptr(), 32, 0) } != 0 {
        return Err(failed());
    }
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_digest() {
        let path = std::env::temp_dir().join(format!("diy-ime-sha-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let digest = super::sha256_file(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
