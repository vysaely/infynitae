//! The transfer encryption of the Secret Service: `dh-ietf1024-sha256-aes128-cbc-pkcs7`, what libsecret asks for
//! first. The two sides agree on a key with Diffie-Hellman in the 1024-bit group of RFC 2409 (the "second Oakley
//! group"), HKDF-SHA256 makes 16 bytes of it (no salt, no info), and each secret crosses the bus as AES-128-CBC with
//! PKCS#7 padding and a fresh 16-byte IV.
//!
//! The specification fixes this choice, not this project; it only keeps a secret out of plain sight of whoever reads
//! the session bus (bus monitors). It is not the protection of the secrets at rest (store.rs). The group arithmetic
//! is num-bigint's, which is not constant-time; a timing attack would need to time this process's replies over the
//! local bus during the one exchange of a session, against a key that lives only as long as that session.

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use num_bigint::BigUint;
use sha2::Sha256;
use zeroize::Zeroizing;

pub const ALGORITHM: &str = "dh-ietf1024-sha256-aes128-cbc-pkcs7";

/// RFC 2409, section 6.2, the 1024-bit MODP group; the generator is 2.
const PRIME_HEX: &str = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1\
29024E088A67CC74020BBEA63B139B22514A08798E3404DD\
EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245\
E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381\
FFFFFFFFFFFFFFFF";
const PRIME_BYTES: usize = 128;

fn prime() -> BigUint {
    BigUint::parse_bytes(PRIME_HEX.as_bytes(), 16).expect("the RFC 2409 prime")
}

/// `n` as big-endian bytes, left-padded with zeros to the prime's length (as libsecret pads the shared secret).
fn padded(n: &BigUint) -> Zeroizing<Vec<u8>> {
    let b = n.to_bytes_be();
    let mut out = Zeroizing::new(vec![0u8; PRIME_BYTES - b.len()]);
    out.extend_from_slice(&b);
    out
}

#[derive(Debug, PartialEq)]
pub struct BadKey;

/// One side's private number and public key for one exchange.
pub struct KeyPair {
    x: BigUint,
    pub public: Vec<u8>,
}

pub fn keypair() -> KeyPair {
    let p = prime();
    let secret_bytes = Zeroizing::new(crate::store::random::<PRIME_BYTES>());
    let x = BigUint::from_bytes_be(secret_bytes.as_ref()) % (&p - 3u8) + 2u8;
    let public = padded(&BigUint::from(2u8).modpow(&x, &p)).to_vec();
    KeyPair { x, public }
}

/// The 16-byte session key from our pair and the other side's public key.
pub fn derive(ours: &KeyPair, peer_public: &[u8]) -> Result<Zeroizing<[u8; 16]>, BadKey> {
    let p = prime();
    let y = BigUint::from_bytes_be(peer_public);
    // 2..p-2 only: 0, 1 and p-1 would give a key anyone can work out
    if peer_public.len() > PRIME_BYTES || y <= BigUint::from(1u8) || y >= &p - 1u8 {
        return Err(BadKey);
    }
    let shared = padded(&y.modpow(&ours.x, &p));
    let mut key = Zeroizing::new([0u8; 16]);
    hkdf::Hkdf::<Sha256>::new(None, &shared)
        .expand(&[], key.as_mut())
        .expect("16 bytes from HKDF");
    Ok(key)
}

/// The service's side, for the app's public key: (our public key, the session key).
pub fn agree(peer_public: &[u8]) -> Result<(Vec<u8>, Zeroizing<[u8; 16]>), BadKey> {
    let ours = keypair();
    let key = derive(&ours, peer_public)?;
    Ok((ours.public.clone(), key))
}

/// (IV, ciphertext) of `plain` under the session key.
pub fn encrypt(key: &[u8; 16], plain: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let iv = crate::store::random::<16>();
    let ct = cbc::Encryptor::<aes::Aes128>::new(key.into(), &iv.into())
        .encrypt_padded_vec_mut::<Pkcs7>(plain);
    (iv.to_vec(), ct)
}

#[derive(Debug, PartialEq)]
pub struct BadSecret;

/// The plain secret from (IV, ciphertext); the padding is checked, nothing more can be (CBC has no tag).
pub fn decrypt(key: &[u8; 16], iv: &[u8], ct: &[u8]) -> Result<Zeroizing<Vec<u8>>, BadSecret> {
    let iv: [u8; 16] = iv.try_into().map_err(|_| BadSecret)?;
    cbc::Decryptor::<aes::Aes128>::new(key.into(), &iv.into())
        .decrypt_padded_vec_mut::<Pkcs7>(ct)
        .map(Zeroizing::new)
        .map_err(|_| BadSecret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prime_is_the_rfc_one() {
        let p = prime();
        assert_eq!(p.bits(), 1024);
        // RFC 2409: p = 2^1024 - 2^960 - 1 + 2^64 * floor(2^894 pi + 129093); its ends are 64 one bits
        let ones = (BigUint::from(1u8) << 64) - 1u8;
        assert_eq!(&p & &ones, ones);
        assert_eq!(&p >> 960, ones);
        // a safe prime: (p-1)/2 passes a Fermat test to base 2, as p does
        let q = (&p - 1u8) >> 1;
        assert_eq!(
            BigUint::from(2u8).modpow(&(&p - 1u8), &p),
            BigUint::from(1u8)
        );
        assert_eq!(
            BigUint::from(2u8).modpow(&(&q - 1u8), &q),
            BigUint::from(1u8)
        );
    }

    #[test]
    fn both_sides_reach_the_same_key() {
        // the app's side done by hand with the group, so a mistake shared by keypair and derive still shows
        let p = prime();
        let a = BigUint::from_bytes_be(&crate::store::random::<128>()) % (&p - 3u8) + 2u8;
        let app_public = BigUint::from(2u8).modpow(&a, &p).to_bytes_be();
        let (ours, key) = agree(&app_public).unwrap();
        let shared = padded(&BigUint::from_bytes_be(&ours).modpow(&a, &p));
        let mut app_key = [0u8; 16];
        hkdf::Hkdf::<Sha256>::new(None, &shared)
            .expand(&[], &mut app_key)
            .unwrap();
        assert_eq!(*key, app_key);
        let (iv, ct) = encrypt(&key, b"hunter2");
        assert_eq!(decrypt(&app_key, &iv, &ct).unwrap().as_slice(), b"hunter2");
        // and two pairs of ours agree with each other (the import is a client)
        let (x, y) = (keypair(), keypair());
        assert_eq!(
            *derive(&x, &y.public).unwrap(),
            *derive(&y, &x.public).unwrap()
        );
    }

    #[test]
    fn weak_public_keys_are_refused() {
        let p = prime();
        for y in [BigUint::from(0u8), BigUint::from(1u8), &p - 1u8, p.clone()] {
            assert_eq!(agree(&y.to_bytes_be()), Err(BadKey));
        }
        assert_eq!(agree(&[1u8; 129]), Err(BadKey));
    }

    #[test]
    fn a_wrong_key_or_iv_does_not_decrypt_cleanly() {
        let key = [7u8; 16];
        let (iv, ct) = encrypt(&key, b"a secret of some length");
        assert!(decrypt(&key, &iv[..15], &ct).is_err());
        let mut other = key;
        other[0] ^= 1;
        assert_ne!(
            decrypt(&other, &iv, &ct).ok().map(|v| v.to_vec()),
            Some(b"a secret of some length".to_vec())
        );
    }
}
