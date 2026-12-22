//! Encryption of the history: AES-256-GCM with a random key that Windows protects for the
//! current user account (DPAPI).

use std::path::Path;

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::*;
use windows::core::w;

use crate::win::Result;

const KEY_LENGTH: usize = 32;
const NONCE_LENGTH: usize = 12;
const TAG_LENGTH: usize = 16;

pub struct Key {
    secret: [u8; KEY_LENGTH],
    handle: BCRYPT_KEY_HANDLE,
}

// SAFETY: key handles belong to the process, not to a thread.
unsafe impl Send for Key {}

impl Key {
    fn new(secret: [u8; KEY_LENGTH]) -> Result<Self> {
        let mut handle = BCRYPT_KEY_HANDLE::default();
        unsafe {
            BCryptGenerateSymmetricKey(BCRYPT_AES_GCM_ALG_HANDLE, &mut handle, None, &secret, 0)
                .ok()?
        };
        Ok(Self { secret, handle })
    }

    /// Reads the protected key from `path`, creating it if the file does not exist yet.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let secret = unprotect(&std::fs::read(path)?)?;
            return Self::new(secret.try_into().map_err(|_| "密钥长度不正确")?);
        }
        let mut secret = [0; KEY_LENGTH];
        random(&mut secret)?;
        std::fs::write(path, protect(&secret)?)?;
        Self::new(secret)
    }

    /// Output layout: nonce, tag, ciphertext.
    pub fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let mut output = vec![0; NONCE_LENGTH + TAG_LENGTH + plain.len()];
        let (nonce, rest) = output.split_at_mut(NONCE_LENGTH);
        let (tag, body) = rest.split_at_mut(TAG_LENGTH);
        random(nonce)?;
        let info = cipher_info(nonce, tag);
        let mut written = 0;
        unsafe {
            BCryptEncrypt(
                self.handle,
                Some(plain),
                Some((&raw const info).cast()),
                None,
                Some(body),
                &mut written,
                BCRYPT_FLAGS(0),
            )
            .ok()?
        };
        Ok(output)
    }

    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        if data.len() < NONCE_LENGTH + TAG_LENGTH {
            return Err("加密数据不完整".into());
        }
        let mut nonce = data[..NONCE_LENGTH].to_vec();
        let mut tag = data[NONCE_LENGTH..NONCE_LENGTH + TAG_LENGTH].to_vec();
        let body = &data[NONCE_LENGTH + TAG_LENGTH..];
        let info = cipher_info(&mut nonce, &mut tag);
        let mut output = vec![0; body.len()];
        let mut written = 0;
        unsafe {
            BCryptDecrypt(
                self.handle,
                Some(body),
                Some((&raw const info).cast()),
                None,
                Some(&mut output),
                &mut written,
                BCRYPT_FLAGS(0),
            )
            .ok()?
        };
        Ok(output)
    }

    /// Keyed fingerprint, so equal content can be found without revealing what it is.
    pub fn fingerprint(&self, content: &[u8]) -> Result<[u8; 32]> {
        let mut output = [0; 32];
        unsafe {
            BCryptHash(
                BCRYPT_HMAC_SHA256_ALG_HANDLE,
                Some(&self.secret),
                content,
                &mut output,
            )
            .ok()?
        };
        Ok(output)
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(self.handle);
        }
    }
}

fn cipher_info(nonce: &mut [u8], tag: &mut [u8]) -> BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
    BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
        cbSize: size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
        dwInfoVersion: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
        pbNonce: nonce.as_mut_ptr(),
        cbNonce: nonce.len() as u32,
        pbTag: tag.as_mut_ptr(),
        cbTag: tag.len() as u32,
        ..Default::default()
    }
}

fn random(buffer: &mut [u8]) -> Result<()> {
    unsafe { BCryptGenRandom(None, buffer, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok()? };
    Ok(())
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    }
}

unsafe fn take(output: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(output.pbData.cast())));
        data
    }
}

fn protect(data: &[u8]) -> Result<Vec<u8>> {
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &blob(data),
            w!("Xuan"),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )?;
        Ok(take(output))
    }
}

fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &blob(data),
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )?;
        Ok(take(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::test_dir;

    #[test]
    fn round_trip_survives_reloading_the_key() {
        let dir = test_dir("crypt");
        let path = dir.join("key");
        let sealed = Key::load_or_create(&path)
            .unwrap()
            .encrypt("密码 123".as_bytes())
            .unwrap();
        assert!(!sealed.windows(3).any(|part| part == b"123"));
        let key = Key::load_or_create(&path).unwrap();
        assert_eq!(key.decrypt(&sealed).unwrap(), "密码 123".as_bytes());
        assert_eq!(key.decrypt(&key.encrypt(b"").unwrap()).unwrap(), b"");
    }

    #[test]
    fn tampered_data_is_rejected() {
        let dir = test_dir("crypt-tamper");
        let key = Key::load_or_create(&dir.join("key")).unwrap();
        let mut sealed = key.encrypt(b"hello").unwrap();
        *sealed.last_mut().unwrap() ^= 1;
        assert!(key.decrypt(&sealed).is_err());
    }
}
