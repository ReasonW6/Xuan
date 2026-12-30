//! Encryption of the history: AES-256-GCM with a random key that Windows protects for the
//! current user account (DPAPI).

use std::fs::File;
use std::io::{ErrorKind::NotFound, Write};
use std::path::Path;
use std::sync::Mutex;

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::*;
use windows::core::w;

use crate::win::{Result, persist};

const KEY_LENGTH: usize = 32;
const NONCE_LENGTH: usize = 12;
const TAG_LENGTH: usize = 16;
/// How much longer encrypted data is.
pub const OVERHEAD: usize = NONCE_LENGTH + TAG_LENGTH;

/// What a key is encrypted as.
const WRAPPED: &[u8] = b"history key";

/// The error of a key that Windows does not decrypt for this account, or that is damaged.
pub const FOREIGN: &str = "历史的密钥无法解密";

/// Tells whether two copies are the same without revealing what they are.
pub type Fingerprint = [u8; 32];

/// The file with a key and the key that was in it last. Windows asks another process for that,
/// which takes longer than everything else that a small copy needs.
static LAST: Mutex<Option<(Vec<u8>, [u8; KEY_LENGTH])>> = Mutex::new(None);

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

    #[cfg(test)]
    pub fn for_tests() -> Self {
        Self::new(std::array::from_fn(|index| index as u8)).unwrap()
    }

    /// Reads the protected key from `path`, creating it if the file does not exist yet. The error is
    /// [`FOREIGN`] if the key is there but of no use.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let file = match persist(|| std::fs::read(path), |error| error.kind() != NotFound) {
            Ok(file) => file,
            Err(error) if error.kind() == NotFound => return Self::create(path),
            Err(error) => return Err(error.into()),
        };
        let mut last = LAST.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((_, secret)) = last.as_ref().filter(|(known, _)| *known == file) {
            return Self::new(*secret);
        }
        let secret = persist(|| unprotect(&file), |_| true).map_err(|_| FOREIGN)?;
        let secret = secret.try_into().map_err(|_| FOREIGN)?;
        *last = Some((file, secret));
        Self::new(secret)
    }

    fn create(path: &Path) -> Result<Self> {
        let mut secret = [0; KEY_LENGTH];
        random(&mut secret)?;
        let protected = protect(&secret)?;
        // Never in place of one that is there after all: nothing else opens the history.
        let mut file = File::create_new(path)?;
        file.write_all(&protected)?;
        Self::new(secret)
    }

    /// A key that only this password leads to. Making it takes a moment, so that nobody can try
    /// many passwords.
    pub fn from_password(password: &str, salt: &[u8], rounds: u64) -> Result<Self> {
        let mut secret = [0; KEY_LENGTH];
        unsafe {
            BCryptDeriveKeyPBKDF2(
                BCRYPT_HMAC_SHA256_ALG_HANDLE,
                Some(password.as_bytes()),
                Some(salt),
                rounds,
                &mut secret,
                0,
            )
            .ok()?
        };
        Self::new(secret)
    }

    /// Encrypts this key with another one.
    pub fn wrap(&self, with: &Self) -> Result<Vec<u8>> {
        with.encrypt_as(WRAPPED, &self.secret)
    }

    /// The key that [`Self::wrap`] was called for, if this is the right other one.
    pub fn unwrap(wrapped: &[u8], with: &Self) -> Result<Self> {
        let secret = with.decrypt_as(WRAPPED, wrapped)?;
        Self::new(secret.try_into().map_err(|_| "密钥长度不正确")?)
    }

    pub fn is_same(&self, other: &Self) -> bool {
        self.secret == other.secret
    }

    /// Output layout: nonce, tag, ciphertext.
    pub fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>> {
        self.encrypt_as(&[], plain)
    }

    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        self.decrypt_as(&[], data)
    }

    /// Encrypts something that can only be decrypted as the same `role`, which tells what it is.
    pub fn encrypt_as(&self, role: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
        let mut output = vec![0; OVERHEAD + plain.len()];
        let (nonce, rest) = output.split_at_mut(NONCE_LENGTH);
        let (tag, body) = rest.split_at_mut(TAG_LENGTH);
        random(nonce)?;
        let info = cipher_info(role, nonce, tag);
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

    pub fn decrypt_as(&self, role: &[u8], data: &[u8]) -> Result<Vec<u8>> {
        if data.len() < OVERHEAD {
            return Err("加密数据不完整".into());
        }
        let mut nonce = data[..NONCE_LENGTH].to_vec();
        let mut tag = data[NONCE_LENGTH..OVERHEAD].to_vec();
        let body = &data[OVERHEAD..];
        let info = cipher_info(role, &mut nonce, &mut tag);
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

    /// Keyed fingerprint of everything in `content`, one after another.
    pub fn fingerprint(&self, content: &[&[u8]]) -> Result<Fingerprint> {
        let mut output = [0; 32];
        let mut hash = BCRYPT_HASH_HANDLE::default();
        let (algorithm, secret) = (BCRYPT_HMAC_SHA256_ALG_HANDLE, Some(self.secret.as_slice()));
        unsafe {
            BCryptCreateHash(algorithm, &mut hash, None, secret, 0).ok()?;
            let hashed = content
                .iter()
                .try_for_each(|data| BCryptHashData(hash, data, 0).ok())
                .and_then(|()| BCryptFinishHash(hash, &mut output, 0).ok());
            let _ = BCryptDestroyHash(hash);
            hashed?;
        }
        Ok(output)
    }
}

impl Clone for Key {
    /// The new key has a handle of its own, because threads must not share one.
    fn clone(&self) -> Self {
        Self::new(self.secret).expect("no memory for a key")
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(self.handle);
        }
    }
}

fn cipher_info(
    role: &[u8],
    nonce: &mut [u8],
    tag: &mut [u8],
) -> BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
    BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
        cbSize: size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
        dwInfoVersion: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
        pbNonce: nonce.as_mut_ptr(),
        cbNonce: nonce.len() as u32,
        pbTag: tag.as_mut_ptr(),
        cbTag: tag.len() as u32,
        pbAuthData: role.as_ptr().cast_mut(),
        cbAuthData: role.len() as u32,
        ..Default::default()
    }
}

pub fn random(buffer: &mut [u8]) -> Result<()> {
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
        let sealed = key.encrypt_as(b"one", b"hello").unwrap();
        assert_eq!(key.decrypt_as(b"one", &sealed).unwrap(), b"hello");
        assert!(key.decrypt_as(b"two", &sealed).is_err() && key.decrypt(&sealed).is_err());
    }

    #[test]
    fn a_key_can_be_kept_with_a_password() {
        // The first test vector for PBKDF2 with HMAC-SHA-256 in RFC 7914.
        let known = Key::from_password("passwd", b"salt", 1).unwrap();
        assert_eq!(
            known.secret[..8],
            [0x55, 0xac, 0x04, 0x6e, 0x56, 0xe3, 0x08, 0x9f]
        );
        let key = Key::for_tests();
        let wrapped = key.wrap(&known).unwrap();
        assert!(Key::unwrap(&wrapped, &known).unwrap().is_same(&key));
        let wrong = Key::from_password("Passwd", b"salt", 1).unwrap();
        assert!(Key::unwrap(&wrapped, &wrong).is_err());
    }

    #[test]
    fn another_key_in_the_same_place_is_noticed() {
        let path = test_dir("crypt-other").join("key");
        let sealed = Key::load_or_create(&path)
            .unwrap()
            .encrypt(b"hello")
            .unwrap();
        assert!(Key::load_or_create(&path).unwrap().decrypt(&sealed).is_ok());
        std::fs::remove_file(&path).unwrap();
        for _ in 0..2 {
            let other = Key::load_or_create(&path).unwrap();
            assert!(other.decrypt(&sealed).is_err());
        }
    }

    #[test]
    fn fingerprints_are_the_same_as_in_older_histories() {
        let key = Key::for_tests();
        // HMAC-SHA-256 of "你好text", as every version has computed it.
        let expected = [
            0x3c, 0xdc, 0x67, 0xf3, 0xad, 0xac, 0x68, 0x8e, 0x98, 0x28, 0xa9, 0xe5, 0xe3, 0x0e,
            0x70, 0xd7, 0x9a, 0xfb, 0x07, 0xa5, 0x4f, 0x84, 0x71, 0x62, 0x7b, 0x66, 0xe4, 0xd0,
            0xff, 0xc8, 0xce, 0x0d,
        ];
        let whole = key.fingerprint(&["你好text".as_bytes()]).unwrap();
        assert_eq!(whole, expected);
        let parts = ["你".as_bytes(), "好".as_bytes(), b"", b"text"];
        assert_eq!(key.fingerprint(&parts).unwrap(), expected);
    }
}
