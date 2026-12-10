//! Cryptographic building blocks. Only standard primitives are used:
//! Argon2id, HKDF-SHA256, XChaCha20-Poly1305, X25519 and SHA-256.
//!
//! Key hierarchy (details in `docs/SECURITY-MODEL.md`):
//!
//! ```text
//! password ──Argon2id──▶ master ──HKDF──▶ auth key (only its SHA-256 is stored)
//!                                  └─HKDF──▶ KEK ──encrypts──▶ user X25519 secret key
//! company key (DEK, random) ──sealed to──▶ each member's X25519 public key
//!                           ──sealed to──▶ the company recovery public key
//! DEK ──encrypts──▶ every company record (AAD binds ciphertext to its table and row id)
//! ```

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

/// A 256-bit secret that is wiped from memory when dropped.
pub type Secret32 = Zeroizing<[u8; 32]>;

#[derive(Debug)]
pub struct CryptoError;

const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("OS random number generator unavailable");
    buf
}

pub fn random_key() -> Secret32 {
    Zeroizing::new(random_bytes())
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub fn hkdf32(ikm: &[u8], salt: &[u8], info: &[u8]) -> Secret32 {
    let mut out = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(salt), ikm).expand(info, out.as_mut()).expect("32 bytes is a valid HKDF output length");
    out
}

/// Authenticated encryption. Output layout: `nonce (24) || ciphertext || tag (16)`.
/// Random 192-bit nonces make nonce reuse a non-issue for the lifetime of a key.
pub fn encrypt(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let cipher = XChaCha20Poly1305::new(&Key::from(*key));
    let nonce: [u8; NONCE_LEN] = random_bytes();
    let ciphertext = cipher
        .encrypt(&XNonce::from(nonce), Payload { msg: plaintext, aad })
        .expect("XChaCha20-Poly1305 encryption is infallible for in-memory buffers");
    [nonce.as_slice(), &ciphertext].concat()
}

pub fn decrypt(key: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if data.len() < NONCE_LEN + TAG_LEN {
        return Err(CryptoError);
    }
    let (nonce, ciphertext) = data.split_at(NONCE_LEN);
    let nonce = XNonce::try_from(nonce).map_err(|_| CryptoError)?;
    XChaCha20Poly1305::new(&Key::from(*key))
        .decrypt(&nonce, Payload { msg: ciphertext, aad })
        .map(Zeroizing::new)
        .map_err(|_| CryptoError)
}

/// Decrypts a ciphertext that must contain exactly a 32-byte key.
pub fn decrypt_key(key: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Secret32, CryptoError> {
    to_key(&decrypt(key, aad, data)?)
}

fn to_key(bytes: &[u8]) -> Result<Secret32, CryptoError> {
    let arr: [u8; 32] = bytes.try_into().map_err(|_| CryptoError)?;
    Ok(Zeroizing::new(arr))
}

// ---------------------------------------------------------------------------
// Password-derived keys
// ---------------------------------------------------------------------------

/// Argon2id cost parameters; stored per user so they can be raised later.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KdfParams {
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

impl KdfParams {
    pub fn encode(&self) -> String {
        format!("m={},t={},p={}", self.m_kib, self.t, self.p)
    }

    pub fn decode(s: &str) -> Option<Self> {
        let mut m = None;
        let mut t = None;
        let mut p = None;
        for part in s.split(',') {
            let (k, v) = part.split_once('=')?;
            let v: u32 = v.parse().ok()?;
            match k {
                "m" => m = Some(v),
                "t" => t = Some(v),
                "p" => p = Some(v),
                _ => return None,
            }
        }
        Some(Self { m_kib: m?, t: t?, p: p? })
    }
}

pub struct PasswordKeys {
    /// SHA-256 of the auth key. Stored in the database and compared in constant time.
    pub auth_hash: [u8; 32],
    /// Key-encryption key protecting the user's private key and TOTP secret. Never stored.
    pub kek: Secret32,
}

/// One Argon2id run, split with HKDF into an authentication verifier and a KEK.
/// CPU and memory heavy: call it from `spawn_blocking`.
pub fn derive_password_keys(password: &str, salt: &[u8], params: KdfParams) -> PasswordKeys {
    let argon = Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(params.m_kib, params.t, params.p, Some(32)).expect("valid Argon2 parameters"),
    );
    let mut master = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(password.as_bytes(), salt, master.as_mut())
        .expect("Argon2id with valid parameters and salt");
    let auth = hkdf32(master.as_ref(), b"", b"einv/auth/v1");
    PasswordKeys { auth_hash: sha256(auth.as_ref()), kek: hkdf32(master.as_ref(), b"", b"einv/kek/v1") }
}

// ---------------------------------------------------------------------------
// Public-key sealing (ECIES: X25519 + HKDF-SHA256 + XChaCha20-Poly1305)
// ---------------------------------------------------------------------------

pub fn public_key(secret: &[u8; 32]) -> [u8; 32] {
    PublicKey::from(&StaticSecret::from(*secret)).to_bytes()
}

pub fn keypair() -> (Secret32, [u8; 32]) {
    let secret = random_key();
    let public = public_key(&secret);
    (secret, public)
}

fn seal_key(shared: &[u8], eph_pub: &[u8], recipient: &[u8]) -> Secret32 {
    hkdf32(shared, &[eph_pub, recipient].concat(), b"einv/seal/v1")
}

/// Encrypts `plaintext` so only the holder of the secret key matching `recipient` can read it.
/// Output layout: `ephemeral public key (32) || encrypt(...)`.
pub fn seal(recipient: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let eph = StaticSecret::from(random_bytes::<32>());
    let eph_pub = PublicKey::from(&eph);
    let shared = eph.diffie_hellman(&PublicKey::from(*recipient));
    if !shared.was_contributory() {
        return Err(CryptoError); // low-order public key: refuse to produce a guessable key
    }
    let key = seal_key(shared.as_bytes(), eph_pub.as_bytes(), recipient);
    Ok([eph_pub.as_bytes().as_slice(), &encrypt(&key, aad, plaintext)].concat())
}

pub fn open_sealed(secret: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if data.len() < 32 {
        return Err(CryptoError);
    }
    let (eph, rest) = data.split_at(32);
    let eph: [u8; 32] = eph.try_into().map_err(|_| CryptoError)?;
    let sk = StaticSecret::from(*secret);
    let shared = sk.diffie_hellman(&PublicKey::from(eph));
    if !shared.was_contributory() {
        return Err(CryptoError);
    }
    let key = seal_key(shared.as_bytes(), &eph, PublicKey::from(&sk).as_bytes());
    decrypt(&key, aad, rest)
}

pub fn open_sealed_key(secret: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Secret32, CryptoError> {
    to_key(&open_sealed(secret, aad, data)?)
}

// ---------------------------------------------------------------------------
// Recovery keys: 256 random bits shown to the owner once, RFC 4648 base32 in groups of 4
// ---------------------------------------------------------------------------

pub fn format_recovery_key(raw: &[u8; 32]) -> String {
    let encoded = data_encoding::BASE32_NOPAD.encode(raw);
    encoded.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-")
}

pub fn parse_recovery_key(s: &str) -> Option<Secret32> {
    let cleaned: String =
        s.chars().filter(|c| !c.is_whitespace() && *c != '-').map(|c| c.to_ascii_uppercase()).collect();
    let bytes = Zeroizing::new(data_encoding::BASE32_NOPAD.decode(cleaned.as_bytes()).ok()?);
    to_key(&bytes).ok()
}

/// The recovery key seeds an X25519 key pair; the company key is sealed to its public half.
pub fn recovery_secret(raw: &[u8; 32]) -> Secret32 {
    hkdf32(raw, b"", b"einv/recovery/v1")
}

// ---------------------------------------------------------------------------
// Encoding helpers
// ---------------------------------------------------------------------------

pub fn b64u(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

pub fn b64u_decode(s: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok()
}

pub fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aead_roundtrip_and_aad_binding() {
        let key = random_key();
        let ct = encrypt(&key, b"invoices:1", b"secret");
        assert_eq!(&decrypt(&key, b"invoices:1", &ct).unwrap()[..], b"secret");
        assert!(decrypt(&key, b"invoices:2", &ct).is_err(), "ciphertext must not move between rows");
        let mut tampered = ct.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(decrypt(&key, b"invoices:1", &tampered).is_err());
    }

    #[test]
    fn seal_roundtrip() {
        let (sk, pk) = keypair();
        let sealed = seal(&pk, b"dek", b"company key").unwrap();
        assert_eq!(&open_sealed(&sk, b"dek", &sealed).unwrap()[..], b"company key");
        let (other, _) = keypair();
        assert!(open_sealed(&other, b"dek", &sealed).is_err());
        assert!(seal(&[0u8; 32], b"", b"x").is_err(), "low-order point rejected");
    }

    #[test]
    fn password_keys_are_deterministic_and_distinct() {
        let p = KdfParams { m_kib: 64, t: 1, p: 1 };
        let a = derive_password_keys("correct horse battery", b"0123456789abcdef", p);
        let b = derive_password_keys("correct horse battery", b"0123456789abcdef", p);
        let c = derive_password_keys("correct horse batterY", b"0123456789abcdef", p);
        assert_eq!(a.auth_hash, b.auth_hash);
        assert_eq!(*a.kek, *b.kek);
        assert_ne!(a.auth_hash, c.auth_hash);
        assert_ne!(sha256(a.kek.as_ref()), a.auth_hash);
        assert_eq!(KdfParams::decode(&p.encode()), Some(p));
    }

    #[test]
    fn recovery_key_format() {
        let raw: [u8; 32] = random_bytes();
        let shown = format_recovery_key(&raw);
        assert_eq!(shown.len(), 52 + 12);
        assert_eq!(*parse_recovery_key(&shown.to_lowercase()).unwrap(), raw);
        assert!(parse_recovery_key("ABCD-EFGH").is_none());
    }
}
