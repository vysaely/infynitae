//! The keyring file: every secret, label and attribute encrypted with a key made from the
//! owner's password; next to them, in clear, only what finding items while locked needs.
//!
//! ```text
//! "IKR1"  version (1)
//! Argon2id cost: memory KiB, passes, lanes (u32 each)   salt (16)   nonce (24)
//! attribute salt (16)   item count (u32), then per item: id (u64), hash count (u32), hashes (32 each)
//! ciphertext length (u32), ciphertext (XChaCha20-Poly1305, the header above as associated data)
//! ```
//!
//! The clear part is one SHA-256 per attribute of each item, of the attribute salt, its name, a
//! zero byte and its value: enough to answer "which items match these attributes" while locked
//! (apps ask before they unlock, and an answer of "none" made some forget their data), and only
//! that. It shows which items share an attribute value, not the value; a guessable value (an
//! app's own name) can be confirmed by someone holding the file, as with gnome-keyring.
//! Everything else, secrets, labels and the attributes themselves, is in the ciphertext.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use zeroize::{Zeroize, Zeroizing};

const MAGIC: &[u8; 4] = b"IKR1";
const VERSION: u8 = 1;
/// Argon2id at 64 MiB, 3 passes, 1 lane: about half a second on a desktop, once per unlock.
pub const KDF: Kdf = Kdf {
    memory_kib: 64 * 1024,
    passes: 3,
    lanes: 1,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kdf {
    pub memory_kib: u32,
    pub passes: u32,
    pub lanes: u32,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct Item {
    pub id: u64,
    pub label: String,
    pub attributes: BTreeMap<String, String>,
    pub secret: Vec<u8>,
    pub content_type: String,
    pub created: u64,
    pub modified: u64,
    /// the program that saved it (access.rs); None: imported, or saved before this was kept
    #[serde(default)]
    pub app: Option<String>,
    /// programs the owner allowed always
    #[serde(default)]
    pub allowed: Vec<String>,
}

impl Drop for Item {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug, Default)]
pub struct Contents {
    pub label: String,
    pub created: u64,
    pub modified: u64,
    pub next_id: u64,
    pub items: Vec<Item>,
}

/// What the file says in clear: enough to find items while locked.
#[derive(Clone, Debug, PartialEq)]
pub struct Index {
    pub attr_salt: [u8; 16],
    pub items: Vec<(u64, Vec<[u8; 32]>)>,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    /// the password does not open the file (or the file was changed)
    WrongPassword,
    /// not a keyring file this version can read
    Format,
    Io(String),
    /// the contents are over a limit the file format keeps (`Limits`); nothing was written
    TooLarge(&'static str),
}

/// What one keyring may hold. The file parser refuses more than its own (wider) bounds, so these are checked
/// before every write: a request over them is refused instead of leaving a file that no longer opens.
pub mod limits {
    pub const ITEMS: usize = 100_000;
    pub const ATTRIBUTES: usize = 64;
    pub const ATTRIBUTE_BYTES: usize = 1024;
    pub const LABEL_BYTES: usize = 4096;
    pub const SECRET_BYTES: usize = 1024 * 1024;
    /// the whole contents as written (JSON): every write re-encrypts all of it under the state lock, so it is kept
    /// small enough that a write stays quick for other apps (review 2026-11-11 b, 4)
    pub const CONTENTS_BYTES: usize = 32 * 1024 * 1024;
}

/// The first limit `c` is over, if any.
pub fn over_limit(c: &Contents) -> Option<&'static str> {
    if c.items.len() > limits::ITEMS {
        return Some("too many items");
    }
    for it in &c.items {
        if it.attributes.len() > limits::ATTRIBUTES {
            return Some("too many attributes");
        }
        if it
            .attributes
            .iter()
            .any(|(n, v)| n.len() > limits::ATTRIBUTE_BYTES || v.len() > limits::ATTRIBUTE_BYTES)
        {
            return Some("an attribute is too long");
        }
        if it.label.len() > limits::LABEL_BYTES {
            return Some("the label is too long");
        }
        if it.secret.len() > limits::SECRET_BYTES {
            return Some("the secret is too large");
        }
    }
    None
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::WrongPassword => write!(f, "the password does not open the keyring"),
            Error::Format => write!(f, "not a keyring file this version can read"),
            Error::Io(e) => write!(f, "{e}"),
            Error::TooLarge(what) => write!(f, "{what}"),
        }
    }
}

fn io(e: std::io::Error) -> Error {
    Error::Io(e.to_string())
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("the system's random source");
    b
}

/// One attribute's clear hash (see the module text).
pub fn attr_hash(salt: &[u8; 16], name: &str, value: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(salt);
    h.update(name.as_bytes());
    h.update([0u8]);
    h.update(value.as_bytes());
    h.finalize().into()
}

/// The key from the password: Argon2id with the file's salt and cost.
pub fn derive_key(password: &[u8], salt: &[u8; 16], kdf: Kdf) -> Zeroizing<[u8; 32]> {
    let params = argon2::Params::new(kdf.memory_kib, kdf.passes, kdf.lanes, Some(32))
        .expect("Argon2 parameters");
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    a.hash_password_into(password, salt, key.as_mut())
        .expect("Argon2 output");
    key
}

/// An open keyring file: its clear part, and while unlocked its key and contents.
pub struct Keyring {
    pub path: PathBuf,
    pub kdf: Kdf,
    pub salt: [u8; 16],
    pub index: Index,
    pub unlocked: Option<(Zeroizing<[u8; 32]>, Contents)>,
}

impl Keyring {
    /// A new, unlocked keyring for `password` (written at once).
    pub fn create(path: &Path, password: &[u8], label: &str, now: u64) -> Result<Keyring, Error> {
        if path.exists() {
            return Err(Error::Io(format!("{} already exists", path.display())));
        }
        let salt = random::<16>();
        let key = derive_key(password, &salt, KDF);
        let mut k = Keyring {
            path: path.to_path_buf(),
            kdf: KDF,
            salt,
            index: Index {
                attr_salt: random::<16>(),
                items: Vec::new(),
            },
            unlocked: Some((
                key,
                Contents {
                    label: label.to_string(),
                    created: now,
                    modified: now,
                    next_id: 1,
                    items: Vec::new(),
                },
            )),
        };
        k.save()?;
        Ok(k)
    }

    /// The file at `path`, locked.
    pub fn open(path: &Path) -> Result<Keyring, Error> {
        let data = std::fs::read(path).map_err(io)?;
        let (kdf, salt, _nonce, index, _ct, _aad) = parse(&data)?;
        Ok(Keyring {
            path: path.to_path_buf(),
            kdf,
            salt,
            index,
            unlocked: None,
        })
    }

    pub fn locked(&self) -> bool {
        self.unlocked.is_none()
    }

    /// Opens the contents with `password` (the file is read again: it is the truth).
    pub fn unlock(&mut self, password: &[u8]) -> Result<(), Error> {
        let data = std::fs::read(&self.path).map_err(io)?;
        let (kdf, salt, nonce, index, ct, aad) = parse(&data)?;
        let key = derive_key(password, &salt, kdf);
        let cipher = XChaCha20Poly1305::new(key.as_ref().into());
        let plain = Zeroizing::new(
            cipher
                .decrypt(XNonce::from_slice(&nonce), Payload { msg: ct, aad })
                .map_err(|_| Error::WrongPassword)?,
        );
        let contents: Contents = serde_json::from_slice(&plain).map_err(|_| Error::Format)?;
        self.kdf = kdf;
        self.salt = salt;
        self.index = index;
        self.unlocked = Some((key, contents));
        Ok(())
    }

    /// Forgets the key and the contents (they are zeroed as they drop).
    pub fn lock(&mut self) {
        self.unlocked = None;
    }

    /// Writes the file: the index from the contents, a fresh nonce, the contents encrypted; to
    /// a temporary file in the same folder, synced, then renamed over the old one (a crash
    /// leaves the old file or the new one, never half of one). Only while unlocked.
    pub fn save(&mut self) -> Result<(), Error> {
        let Some((key, contents)) = self.unlocked.as_ref() else {
            return Err(Error::Io("locked".into()));
        };
        if let Some(what) = over_limit(contents) {
            return Err(Error::TooLarge(what));
        }
        self.index.items = contents
            .items
            .iter()
            .map(|it| {
                (
                    it.id,
                    it.attributes
                        .iter()
                        .map(|(n, v)| attr_hash(&self.index.attr_salt, n, v))
                        .collect(),
                )
            })
            .collect();
        let nonce = random::<24>();
        let mut head = Vec::new();
        head.extend_from_slice(MAGIC);
        head.push(VERSION);
        for v in [self.kdf.memory_kib, self.kdf.passes, self.kdf.lanes] {
            head.extend_from_slice(&v.to_le_bytes());
        }
        head.extend_from_slice(&self.salt);
        head.extend_from_slice(&nonce);
        head.extend_from_slice(&self.index.attr_salt);
        head.extend_from_slice(&(self.index.items.len() as u32).to_le_bytes());
        for (id, hashes) in &self.index.items {
            head.extend_from_slice(&id.to_le_bytes());
            head.extend_from_slice(&(hashes.len() as u32).to_le_bytes());
            for h in hashes {
                head.extend_from_slice(h);
            }
        }
        let plain = Zeroizing::new(serde_json::to_vec(contents).map_err(|_| Error::Format)?);
        if plain.len() > limits::CONTENTS_BYTES {
            return Err(Error::TooLarge("the keyring is too large"));
        }
        let cipher = XChaCha20Poly1305::new(key.as_ref().into());
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &plain,
                    aad: &head,
                },
            )
            .map_err(|_| Error::Format)?;
        let mut out = head;
        out.extend_from_slice(&(ct.len() as u32).to_le_bytes());
        out.extend_from_slice(&ct);
        // never replace a good file with one this version could not read back
        parse(&out).map_err(|_| Error::TooLarge("the keyring would not read back"))?;
        write_private(&self.path, &out)
    }
}

/// `data` written to `path` readable by the owner only, atomically.
fn write_private(path: &Path, data: &[u8]) -> Result<(), Error> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(io)?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(io)?;
    let done = f.write_all(data).and_then(|_| f.sync_all());
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    drop(f);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(e)
    })?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

type Parsed<'a> = (Kdf, [u8; 16], [u8; 24], Index, &'a [u8], &'a [u8]);

fn parse(data: &[u8]) -> Result<Parsed<'_>, Error> {
    let at = std::cell::Cell::new(0usize);
    let take = |n: usize| -> Result<&[u8], Error> {
        let s = data
            .get(at.get()..at.get().checked_add(n).ok_or(Error::Format)?)
            .ok_or(Error::Format)?;
        at.set(at.get() + n);
        Ok(s)
    };
    if take(4)? != MAGIC || take(1)?[0] != VERSION {
        return Err(Error::Format);
    }
    let u32_at = |s: &[u8]| u32::from_le_bytes(s.try_into().unwrap());
    let kdf = Kdf {
        memory_kib: u32_at(take(4)?),
        passes: u32_at(take(4)?),
        lanes: u32_at(take(4)?),
    };
    // a file asking for an unreasonable cost is not ours (and would stall the unlock)
    if !(8..=4 * 1024 * 1024).contains(&kdf.memory_kib)
        || !(1..=64).contains(&kdf.passes)
        || !(1..=16).contains(&kdf.lanes)
    {
        return Err(Error::Format);
    }
    let salt: [u8; 16] = take(16)?.try_into().unwrap();
    let nonce: [u8; 24] = take(24)?.try_into().unwrap();
    let attr_salt: [u8; 16] = take(16)?.try_into().unwrap();
    let n = u32_at(take(4)?) as usize;
    if n > 1_000_000 {
        return Err(Error::Format);
    }
    let mut items = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        let id = u64::from_le_bytes(take(8)?.try_into().unwrap());
        let k = u32_at(take(4)?) as usize;
        if k > 1024 {
            return Err(Error::Format);
        }
        let mut hashes = Vec::with_capacity(k);
        for _ in 0..k {
            hashes.push(take(32)?.try_into().unwrap());
        }
        items.push((id, hashes));
    }
    let aad_end = at.get();
    let len = u32_at(take(4)?) as usize;
    let ct = take(len)?;
    if at.get() != data.len() {
        return Err(Error::Format);
    }
    Ok((
        kdf,
        salt,
        nonce,
        Index { attr_salt, items },
        ct,
        &data[..aad_end],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ikr-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("login.keyring")
    }

    fn item(id: u64, secret: &[u8]) -> Item {
        Item {
            id,
            label: "Mail".into(),
            attributes: BTreeMap::from([
                ("service".into(), "mael".into()),
                ("user".into(), "me".into()),
            ]),
            secret: secret.to_vec(),
            content_type: "text/plain".into(),
            created: 1,
            modified: 1,
            app: None,
            allowed: Vec::new(),
        }
    }

    #[test]
    fn a_saved_keyring_opens_with_its_password_only() {
        let p = tmp("open");
        let mut k = Keyring::create(&p, b"right horse", "Login", 1).unwrap();
        k.unlocked
            .as_mut()
            .unwrap()
            .1
            .items
            .push(item(1, b"hunter2"));
        k.save().unwrap();
        let mut k2 = Keyring::open(&p).unwrap();
        assert!(k2.locked());
        assert_eq!(k2.unlock(b"wrong horse"), Err(Error::WrongPassword));
        assert!(k2.locked());
        k2.unlock(b"right horse").unwrap();
        assert_eq!(k2.unlocked.as_ref().unwrap().1.items[0].secret, b"hunter2");
        k2.lock();
        assert!(k2.unlocked.is_none());
    }

    #[test]
    fn a_keyring_over_a_limit_is_not_written_and_the_old_file_still_opens() {
        let p = tmp("limits");
        let mut k = Keyring::create(&p, b"pw", "Login", 1).unwrap();
        k.unlocked.as_mut().unwrap().1.items.push(item(1, b"keep"));
        k.save().unwrap();
        let mut big = item(2, b"s");
        for i in 0..1025 {
            big.attributes.insert(format!("a{i}"), "v".into());
        }
        k.unlocked.as_mut().unwrap().1.items.push(big);
        assert_eq!(k.save(), Err(Error::TooLarge("too many attributes")));
        let mut huge = item(3, &vec![0u8; limits::SECRET_BYTES + 1]);
        huge.attributes.clear();
        k.unlocked.as_mut().unwrap().1.items.retain(|i| i.id == 1);
        k.unlocked.as_mut().unwrap().1.items.push(huge);
        assert_eq!(k.save(), Err(Error::TooLarge("the secret is too large")));
        let mut again = Keyring::open(&p).unwrap();
        again.unlock(b"pw").unwrap();
        let items = &again.unlocked.as_ref().unwrap().1.items;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].secret, b"keep");
    }

    #[test]
    fn the_secret_is_not_in_the_file_in_clear() {
        let p = tmp("clear");
        let mut k = Keyring::create(&p, b"pw", "Login", 1).unwrap();
        k.unlocked
            .as_mut()
            .unwrap()
            .1
            .items
            .push(item(1, b"SECRET-MARKER-123"));
        k.save().unwrap();
        let data = std::fs::read(&p).unwrap();
        for needle in [&b"SECRET-MARKER-123"[..], b"mael", b"Mail"] {
            assert!(
                !data.windows(needle.len()).any(|w| w == needle),
                "{needle:?} in clear"
            );
        }
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_changed_byte_anywhere_is_refused() {
        let p = tmp("tamper");
        let mut k = Keyring::create(&p, b"pw", "Login", 1).unwrap();
        k.unlocked.as_mut().unwrap().1.items.push(item(7, b"s"));
        k.save().unwrap();
        let good = std::fs::read(&p).unwrap();
        // a byte of the clear index (the attribute hashes) and one of the ciphertext
        for at in [60usize, good.len() - 5] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            std::fs::write(&p, &bad).unwrap();
            let mut k2 = Keyring::open(&p).unwrap();
            assert_eq!(k2.unlock(b"pw"), Err(Error::WrongPassword), "byte {at}");
        }
    }

    #[test]
    fn items_are_found_by_attributes_while_locked() {
        let p = tmp("index");
        let mut k = Keyring::create(&p, b"pw", "Login", 1).unwrap();
        k.unlocked.as_mut().unwrap().1.items.push(item(3, b"s"));
        k.save().unwrap();
        let k2 = Keyring::open(&p).unwrap();
        let want = attr_hash(&k2.index.attr_salt, "service", "mael");
        assert!(k2.index.items[0].1.contains(&want));
        assert!(!k2.index.items[0]
            .1
            .contains(&attr_hash(&k2.index.attr_salt, "service", "other")));
    }

    #[test]
    fn garbage_and_an_absurd_cost_are_not_read() {
        let p = tmp("garbage");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"not a keyring").unwrap();
        assert!(matches!(Keyring::open(&p), Err(Error::Format)));
        // a new keyring is never made over an existing file, even an unreadable one
        assert!(matches!(
            Keyring::create(&p, b"pw", "Login", 1),
            Err(Error::Io(_))
        ));
        std::fs::remove_file(&p).unwrap();
        let mut k = Keyring::create(&p, b"pw", "Login", 1).unwrap();
        k.save().unwrap();
        let mut data = std::fs::read(&p).unwrap();
        data[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(&p, &data).unwrap();
        assert!(matches!(Keyring::open(&p), Err(Error::Format)));
    }
}
