//! The Secret Service on the session bus (org.freedesktop.secrets, the API libsecret, browsers and most apps use).
//!
//! Stage 1 serves one collection, "login" (also the "default" alias), from one keyring file (store.rs):
//!
//! ```text
//! /org/freedesktop/secrets                       Service: sessions, search, lock/unlock, secrets
//! /org/freedesktop/secrets/collection/login      Collection (and /org/freedesktop/secrets/aliases/default)
//! /org/freedesktop/secrets/collection/login/<n>  Item, one per stored secret
//! /org/freedesktop/secrets/session/s<n>          Session: how secrets cross the bus (plain or dh, dh.rs)
//! /org/freedesktop/secrets/prompt/p<n>           Prompt: asks the owner for the password (`infynitae-edge ask`)
//! ```
//!
//! Every method takes `&self` and the state sits behind one mutex, never held across an await: zbus holds an
//! object's lock while its method runs, so a `&mut self` method that touched its own object would wait on itself.
//! A secret leaves this process only to the app that opened the session it is asked through.

use crate::access::{self, Use};
use crate::dh;
use crate::store::{self, Contents, Item, Keyring};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::io::AsyncReadExt;
use tokio::sync::Notify;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Type, Value};
use zbus::{interface, Connection};
use zeroize::{Zeroize, Zeroizing};

pub const BUS_NAME: &str = "org.freedesktop.secrets";
pub const SERVICE_PATH: &str = "/org/freedesktop/secrets";
pub const LOGIN_PATH: &str = "/org/freedesktop/secrets/collection/login";
pub const ALIAS_PATH: &str = "/org/freedesktop/secrets/aliases/default";
const SESSION_PREFIX: &str = "/org/freedesktop/secrets/session/s";
const PROMPT_PREFIX: &str = "/org/freedesktop/secrets/prompt/p";
const LABEL_KEY: &str = "org.freedesktop.Secret.Item.Label";
const ATTRS_KEY: &str = "org.freedesktop.Secret.Item.Attributes";
/// wrong passwords in one prompt before it gives up (the app can ask again)
const TRIES: usize = 3;

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.freedesktop")]
pub enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    #[zbus(name = "Secret.Error.IsLocked")]
    IsLocked(String),
    #[zbus(name = "Secret.Error.NoSession")]
    NoSession(String),
    #[zbus(name = "Secret.Error.NoSuchObject")]
    NoSuchObject(String),
    #[zbus(name = "DBus.Error.NotSupported")]
    NotSupported(String),
    #[zbus(name = "DBus.Error.AccessDenied")]
    AccessDenied(String),
    #[zbus(name = "DBus.Error.InvalidArgs")]
    InvalidArgs(String),
    #[zbus(name = "DBus.Error.Failed")]
    Failed(String),
}

fn locked_error() -> Error {
    Error::IsLocked("the keyring is locked".into())
}

fn fdo(e: Error) -> zbus::fdo::Error {
    match e {
        Error::IsLocked(m) | Error::NoSuchObject(m) | Error::Failed(m) | Error::NoSession(m) => {
            zbus::fdo::Error::Failed(m)
        }
        Error::NotSupported(m) => zbus::fdo::Error::NotSupported(m),
        Error::AccessDenied(m) => zbus::fdo::Error::AccessDenied(m),
        Error::InvalidArgs(m) => zbus::fdo::Error::InvalidArgs(m),
        Error::ZBus(e) => zbus::fdo::Error::Failed(e.to_string()),
    }
}

/// A secret as it crosses the bus: (session, parameters, value, content type). With a dh session the parameters are
/// the IV and the value is encrypted; with a plain one the parameters are empty and the value is the secret.
#[derive(Serialize, Deserialize, Type)]
pub struct Secret {
    pub session: OwnedObjectPath,
    pub parameters: Vec<u8>,
    pub value: Vec<u8>,
    pub content_type: String,
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

struct Session {
    /// the unique bus name of the app that opened it: only that app can use it
    owner: String,
    /// None: plain
    key: Option<Zeroizing<[u8; 16]>>,
}

pub struct State {
    pub path: PathBuf,
    /// None until the keyring file exists (the first unlock asks for a new password and makes it)
    pub keyring: Option<Keyring>,
    sessions: HashMap<String, Session>,
    next: u64,
    items_served: BTreeSet<u64>,
    /// prompt path -> the unique bus name that asked for it: only that app may run or dismiss it
    prompts: HashMap<String, String>,
}

pub struct Shared {
    pub state: Mutex<State>,
    /// the program that asks the owner: `ask... --secret TITLE` for a password, `ask... TITLE` with choices on
    /// standard input for a choice; prints the answer, fails when dismissed
    pub ask: Vec<String>,
    pub access: crate::access::Access,
    /// woken when the keyring is unlocked another way (the lock screen's password): open prompts finish as unlocked
    pub unlocked_elsewhere: Notify,
    /// one password card at a time: a second prompt waits, then finds the keyring open (or made) and asks nothing
    unlocking: tokio::sync::Mutex<()>,
}

impl Shared {
    pub fn new(path: PathBuf, keyring: Option<Keyring>, ask: Vec<String>) -> Arc<Shared> {
        Arc::new(Shared {
            state: Mutex::new(State {
                path,
                keyring,
                sessions: HashMap::new(),
                next: 1,
                items_served: BTreeSet::new(),
                prompts: HashMap::new(),
            }),
            ask,
            access: crate::access::Access::default(),
            unlocked_elsewhere: Notify::new(),
            unlocking: tokio::sync::Mutex::new(()),
        })
    }

    pub(crate) fn st(&self) -> MutexGuard<'_, State> {
        // a panic while holding the lock leaves nothing half-written that matters: the file is the truth
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn path(s: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(s.to_string()).expect("a valid object path")
}

fn root() -> OwnedObjectPath {
    path("/")
}

pub fn item_path(id: u64) -> OwnedObjectPath {
    path(&format!("{LOGIN_PATH}/{id}"))
}

fn item_id(p: &str) -> Option<u64> {
    let rest = p.strip_prefix(LOGIN_PATH)?.strip_prefix('/')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

fn is_collection(p: &str) -> bool {
    p == LOGIN_PATH || p == ALIAS_PATH
}

fn sender(hdr: &Header<'_>) -> Result<String, Error> {
    hdr.sender()
        .map(|s| s.to_string())
        .ok_or_else(|| Error::Failed("a call without a sender".into()))
}

impl State {
    pub fn locked(&self) -> bool {
        self.keyring.as_ref().is_none_or(|k| k.locked())
    }

    fn ids(&self) -> BTreeSet<u64> {
        self.keyring
            .as_ref()
            .map(|k| k.index.items.iter().map(|(id, _)| *id).collect())
            .unwrap_or_default()
    }

    /// Items with all of `attrs` (all items for none), from the clear index: works while locked.
    fn search(&self, attrs: &HashMap<String, String>) -> Vec<u64> {
        let Some(k) = &self.keyring else {
            return Vec::new();
        };
        let want: Vec<[u8; 32]> = attrs
            .iter()
            .map(|(n, v)| store::attr_hash(&k.index.attr_salt, n, v))
            .collect();
        k.index
            .items
            .iter()
            .filter(|(_, hashes)| want.iter().all(|w| hashes.contains(w)))
            .map(|(id, _)| *id)
            .collect()
    }

    fn contents(&self) -> Result<&Contents, Error> {
        match self.keyring.as_ref().and_then(|k| k.unlocked.as_ref()) {
            Some((_, c)) => Ok(c),
            None => Err(locked_error()),
        }
    }

    fn item(&self, id: u64) -> Result<&Item, Error> {
        self.contents()?
            .items
            .iter()
            .find(|i| i.id == id)
            .ok_or_else(|| Error::NoSuchObject(format!("no item {id}")))
    }

    /// Changes the contents and writes the file; when writing fails, the change is undone in memory too.
    fn change<T>(&mut self, f: impl FnOnce(&mut Contents) -> Result<T, Error>) -> Result<T, Error> {
        let k = self.keyring.as_mut().ok_or_else(locked_error)?;
        let (_, c) = k.unlocked.as_mut().ok_or_else(locked_error)?;
        let before = c.clone();
        let out = f(c);
        let out = match out {
            Ok(v) => v,
            Err(e) => {
                *c = before;
                return Err(e);
            }
        };
        c.modified = now();
        if let Err(e) = k.save() {
            if let Some((_, c)) = k.unlocked.as_mut() {
                *c = before;
            }
            return Err(match e {
                crate::store::Error::TooLarge(what) => Error::InvalidArgs(what.into()),
                e => Error::Failed(format!("the keyring file could not be written: {e}")),
            });
        }
        Ok(out)
    }

    fn session(&self, session: &str, caller: &str) -> Result<&Session, Error> {
        match self.sessions.get(session) {
            Some(s) if s.owner == caller => Ok(s),
            _ => Err(Error::NoSession(format!(
                "no session {session} of this app"
            ))),
        }
    }

    /// `plain` packed for the caller's session.
    fn wrap(
        &self,
        session: &str,
        caller: &str,
        plain: &[u8],
        content_type: &str,
    ) -> Result<Secret, Error> {
        let s = self.session(session, caller)?;
        let (parameters, value) = match &s.key {
            Some(key) => dh::encrypt(key, plain),
            None => (Vec::new(), plain.to_vec()),
        };
        Ok(Secret {
            session: path(session),
            parameters,
            value,
            content_type: content_type.to_string(),
        })
    }

    /// The plain secret out of what the caller sent through its session.
    fn unwrap(&self, secret: &Secret, caller: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        let s = self.session(secret.session.as_str(), caller)?;
        match &s.key {
            Some(key) => dh::decrypt(key, &secret.parameters, &secret.value).map_err(|_| {
                Error::InvalidArgs("the secret does not decrypt with its session".into())
            }),
            None => Ok(Zeroizing::new(secret.value.clone())),
        }
    }

    /// The item, when unlocked (for the access check).
    pub fn item_for_access(&self, id: u64) -> Option<&Item> {
        self.item(id).ok()
    }

    /// Remembers that `exe` may use these items always.
    pub fn allow_always(
        &mut self,
        ids: &std::collections::HashSet<u64>,
        exe: &str,
    ) -> Result<(), Error> {
        self.change(|c| {
            for it in c.items.iter_mut().filter(|i| ids.contains(&i.id)) {
                if !it.allowed.iter().any(|a| a == exe) {
                    it.allowed.push(exe.to_string());
                }
            }
            Ok(())
        })
    }

    /// The item a create with `replace` would overwrite: the one with the very same attributes.
    fn replace_target(&self, attrs: &BTreeMap<String, String>) -> Option<u64> {
        self.contents()
            .ok()?
            .items
            .iter()
            .find(|i| &i.attributes == attrs)
            .map(|i| i.id)
    }

    /// Stores a new item, or with `replace` overwrites the one with the very same attributes (its saver stays).
    fn create_item(&mut self, new: NewItem, replace: bool) -> Result<u64, Error> {
        self.change(|c| {
            let t = now();
            if replace {
                if let Some(it) = c.items.iter_mut().find(|i| i.attributes == new.attributes) {
                    it.secret.zeroize();
                    it.secret = new.secret.to_vec();
                    it.label = new.label;
                    it.content_type = new.content_type;
                    it.modified = t;
                    return Ok(it.id);
                }
            }
            let id = c.next_id;
            c.next_id += 1;
            c.items.push(Item {
                id,
                label: new.label,
                attributes: new.attributes,
                secret: new.secret.to_vec(),
                content_type: new.content_type,
                created: t,
                modified: t,
                app: new.app,
                allowed: Vec::new(),
            });
            Ok(id)
        })
    }

    /// Drops the prompts of an app that left the bus; their paths, to remove the objects.
    pub fn forget_prompts(&mut self, owner: &str) -> Vec<String> {
        let gone: Vec<String> = self
            .prompts
            .iter()
            .filter(|(_, o)| *o == owner)
            .map(|(p, _)| p.clone())
            .collect();
        for p in &gone {
            self.prompts.remove(p);
        }
        gone
    }

    /// Installs a keyring opened from the file, unless it was opened another way meanwhile (then the one in use
    /// is newer: replacing it would lose what was saved since). Wakes the other open prompts.
    pub(crate) fn install(&mut self, k: Keyring) -> bool {
        if !self.locked() {
            return false;
        }
        self.keyring = Some(k);
        true
    }

    /// Drops the sessions of an app that left the bus.
    pub fn forget_owner(&mut self, owner: &str) -> Vec<String> {
        let gone: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.owner == owner)
            .map(|(p, _)| p.clone())
            .collect();
        for p in &gone {
            self.sessions.remove(p);
        }
        gone
    }
}

struct NewItem {
    /// the program saving it
    app: Option<String>,
    label: String,
    attributes: BTreeMap<String, String>,
    secret: Zeroizing<Vec<u8>>,
    content_type: String,
}

fn new_item(
    props: &HashMap<String, OwnedValue>,
    secret: Zeroizing<Vec<u8>>,
    content_type: &str,
) -> Result<NewItem, Error> {
    let bad = |what: &str| Error::InvalidArgs(format!("{what} has the wrong type"));
    let label = match props.get(LABEL_KEY) {
        Some(v) => String::try_from(v.try_clone().map_err(|_| bad(LABEL_KEY))?)
            .map_err(|_| bad(LABEL_KEY))?,
        None => String::new(),
    };
    let attributes: BTreeMap<String, String> = match props.get(ATTRS_KEY) {
        Some(v) => HashMap::<String, String>::try_from(v.try_clone().map_err(|_| bad(ATTRS_KEY))?)
            .map_err(|_| bad(ATTRS_KEY))?
            .into_iter()
            .collect(),
        None => BTreeMap::new(),
    };
    Ok(NewItem {
        app: None,
        label,
        attributes,
        secret,
        content_type: if content_type.is_empty() {
            "text/plain".into()
        } else {
            content_type.into()
        },
    })
}

/// Stores `new`; with `replace` and an item of the same attributes saved by another program, only when the owner
/// allows the caller to change it.
async fn store_new(
    sh: &Arc<Shared>,
    conn: &Connection,
    caller: &str,
    new: NewItem,
    replace: bool,
) -> Result<u64, Error> {
    if replace {
        let target = sh.st().replace_target(&new.attributes);
        if let Some(id) = target {
            if access::permit(sh, conn, caller, &[id], Use::Change)
                .await
                .is_empty()
            {
                return Err(Error::AccessDenied(
                    "the owner did not allow this app to replace that item".into(),
                ));
            }
        }
    }
    sh.st().create_item(new, replace)
}

/// Serves an Item object for every item in the file and only those, and says so on the collection.
pub async fn sync_items(sh: &Arc<Shared>, conn: &Connection) -> zbus::Result<()> {
    let (add, remove) = {
        let mut st = sh.st();
        let now = st.ids();
        let add: Vec<u64> = now.difference(&st.items_served).copied().collect();
        let remove: Vec<u64> = st.items_served.difference(&now).copied().collect();
        st.items_served = now;
        (add, remove)
    };
    let server = conn.object_server();
    let emitter = SignalEmitter::new(conn, LOGIN_PATH)?;
    for id in add {
        server
            .at(item_path(id), ItemObject { sh: sh.clone(), id })
            .await?;
        CollectionObject::item_created(&emitter, item_path(id).as_ref()).await?;
    }
    for id in remove {
        server.remove::<ItemObject, _>(item_path(id)).await?;
        CollectionObject::item_deleted(&emitter, item_path(id).as_ref()).await?;
    }
    Ok(())
}

/// Tells watchers that Locked changed, on the collection (both paths) and every item.
pub(crate) async fn locked_changed(sh: &Arc<Shared>, conn: &Connection) {
    let server = conn.object_server();
    for p in [LOGIN_PATH, ALIAS_PATH] {
        if let Ok(r) = server.interface::<_, CollectionObject>(p).await {
            let _ = r.get().await.locked_changed(r.signal_emitter()).await;
        }
    }
    let ids: Vec<u64> = sh.st().items_served.iter().copied().collect();
    for id in ids {
        if let Ok(r) = server.interface::<_, ItemObject>(item_path(id)).await {
            let _ = r.get().await.locked_changed(r.signal_emitter()).await;
        }
    }
}

async fn item_changed(conn: &Connection, id: u64) {
    if let Ok(e) = SignalEmitter::new(conn, LOGIN_PATH) {
        let _ = CollectionObject::item_changed(&e, item_path(id).as_ref()).await;
    }
}

pub struct ServiceObject {
    pub sh: Arc<Shared>,
}

#[interface(name = "org.freedesktop.Secret.Service")]
impl ServiceObject {
    async fn open_session(
        &self,
        algorithm: &str,
        input: Value<'_>,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(OwnedValue, OwnedObjectPath), Error> {
        let owner = sender(&hdr)?;
        let (output, key) = match algorithm {
            "plain" => (Value::from(""), None),
            dh::ALGORITHM => {
                let peer = Vec::<u8>::try_from(input)
                    .map_err(|_| Error::InvalidArgs("the dh input is not a byte array".into()))?;
                let (ours, key) = dh::agree(&peer)
                    .map_err(|_| Error::InvalidArgs("unusable dh public key".into()))?;
                (Value::from(ours), Some(key))
            }
            other => {
                return Err(Error::NotSupported(format!(
                    "algorithm {other} is not supported"
                )))
            }
        };
        let p = {
            let mut st = self.sh.st();
            if st.sessions.values().filter(|x| x.owner == owner).count() >= MAX_SESSIONS_PER_APP {
                return Err(Error::Failed("too many sessions open for this app".into()));
            }
            let p = format!("{SESSION_PREFIX}{}", st.next);
            st.next += 1;
            st.sessions.insert(p.clone(), Session { owner, key });
            p
        };
        conn.object_server()
            .at(
                p.as_str(),
                SessionObject {
                    sh: self.sh.clone(),
                    path: p.clone(),
                },
            )
            .await?;
        let output = OwnedValue::try_from(output).map_err(|e| Error::Failed(e.to_string()))?;
        Ok((output, path(&p)))
    }

    /// Stage 1 has one collection: asked for a new one, it gives "login".
    async fn create_collection(
        &self,
        _properties: HashMap<String, OwnedValue>,
        _alias: &str,
    ) -> (OwnedObjectPath, OwnedObjectPath) {
        (path(LOGIN_PATH), root())
    }

    async fn search_items(
        &self,
        attributes: HashMap<String, String>,
    ) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
        let st = self.sh.st();
        let found: Vec<OwnedObjectPath> =
            st.search(&attributes).into_iter().map(item_path).collect();
        if st.locked() {
            (Vec::new(), found)
        } else {
            (found, Vec::new())
        }
    }

    async fn unlock(
        &self,
        objects: Vec<OwnedObjectPath>,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(Vec<OwnedObjectPath>, OwnedObjectPath), Error> {
        let caller = sender(&hdr)?;
        let ours: Vec<OwnedObjectPath> = objects
            .into_iter()
            .filter(|p| is_collection(p.as_str()) || item_id(p.as_str()).is_some())
            .collect();
        if ours.is_empty() {
            return Ok((Vec::new(), root()));
        }
        if !self.sh.st().locked() {
            return Ok((ours, root()));
        }
        let prompt = new_prompt(&self.sh, conn, &caller, Action::Unlock { objects: ours }).await?;
        Ok((Vec::new(), prompt))
    }

    async fn lock(
        &self,
        objects: Vec<OwnedObjectPath>,
        #[zbus(connection)] conn: &Connection,
    ) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
        let ours: Vec<OwnedObjectPath> = objects
            .into_iter()
            .filter(|p| is_collection(p.as_str()) || item_id(p.as_str()).is_some())
            .collect();
        if !ours.is_empty() {
            if let Some(k) = self.sh.st().keyring.as_mut() {
                k.lock();
            }
            self.sh.access.clear_once();
            locked_changed(&self.sh, conn).await;
        }
        (ours, root())
    }

    async fn get_secrets(
        &self,
        items: Vec<OwnedObjectPath>,
        session: ObjectPath<'_>,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<HashMap<OwnedObjectPath, Secret>, Error> {
        let caller = sender(&hdr)?;
        let ids: Vec<u64> = {
            let st = self.sh.st();
            st.session(session.as_str(), &caller)?;
            if st.locked() {
                return Ok(HashMap::new()); // locked items are left out, as the specification says
            }
            items
                .iter()
                .filter_map(|p| item_id(p.as_str()))
                .filter(|&id| st.item(id).is_ok())
                .collect()
        };
        // items the owner does not allow are left out, as locked ones are
        let ok = access::permit(&self.sh, conn, &caller, &ids, Use::Read).await;
        let st = self.sh.st();
        let mut out = HashMap::new();
        for id in ok {
            let Ok(it) = st.item(id) else { continue };
            out.insert(
                item_path(id),
                st.wrap(session.as_str(), &caller, &it.secret, &it.content_type)?,
            );
        }
        Ok(out)
    }

    async fn read_alias(&self, name: &str) -> OwnedObjectPath {
        if name == "default" || name == "login" {
            path(LOGIN_PATH)
        } else {
            root()
        }
    }

    async fn set_alias(&self, name: &str, collection: ObjectPath<'_>) -> Result<(), Error> {
        if name == "default" && is_collection(collection.as_str()) {
            Ok(())
        } else {
            Err(Error::NotSupported(
                "stage 1 has only the default alias, on login".into(),
            ))
        }
    }

    #[zbus(property)]
    async fn collections(&self) -> Vec<OwnedObjectPath> {
        vec![path(LOGIN_PATH)]
    }

    #[zbus(signal)]
    async fn collection_created(
        e: &SignalEmitter<'_>,
        collection: ObjectPath<'_>,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn collection_deleted(
        e: &SignalEmitter<'_>,
        collection: ObjectPath<'_>,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn collection_changed(
        e: &SignalEmitter<'_>,
        collection: ObjectPath<'_>,
    ) -> zbus::Result<()>;
}

pub struct CollectionObject {
    pub sh: Arc<Shared>,
}

#[interface(name = "org.freedesktop.Secret.Collection")]
impl CollectionObject {
    /// Not offered: deleting every password at an app's request, with no way back, is not something to serve.
    async fn delete(&self) -> Result<OwnedObjectPath, Error> {
        Err(Error::NotSupported(
            "the login keyring cannot be deleted over the bus".into(),
        ))
    }

    async fn search_items(&self, attributes: HashMap<String, String>) -> Vec<OwnedObjectPath> {
        self.sh
            .st()
            .search(&attributes)
            .into_iter()
            .map(item_path)
            .collect()
    }

    async fn create_item(
        &self,
        properties: HashMap<String, OwnedValue>,
        secret: Secret,
        replace: bool,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(OwnedObjectPath, OwnedObjectPath), Error> {
        let caller = sender(&hdr)?;
        let (mut new, locked) = {
            let st = self.sh.st();
            let plain = st.unwrap(&secret, &caller)?;
            (
                new_item(&properties, plain, &secret.content_type)?,
                st.locked(),
            )
        };
        new.app = self.sh.access.exe_of(conn, &caller).await;
        if locked {
            // unlock first, then store: the prompt's result is the new item
            let prompt = new_prompt(
                &self.sh,
                conn,
                &caller.clone(),
                Action::Create {
                    new,
                    replace,
                    caller,
                },
            )
            .await?;
            return Ok((root(), prompt));
        }
        let id = store_new(&self.sh, conn, &caller, new, replace).await?;
        sync_items(&self.sh, conn).await?;
        item_changed(conn, id).await;
        Ok((item_path(id), root()))
    }

    #[zbus(property)]
    async fn items(&self) -> Vec<OwnedObjectPath> {
        self.sh.st().ids().into_iter().map(item_path).collect()
    }

    #[zbus(property)]
    async fn label(&self) -> String {
        self.sh
            .st()
            .contents()
            .map(|c| c.label.clone())
            .unwrap_or_else(|_| "Login".into())
    }

    #[zbus(property)]
    async fn set_label(&self, label: String) -> zbus::fdo::Result<()> {
        self.sh
            .st()
            .change(|c| {
                c.label = label;
                Ok(())
            })
            .map_err(fdo)
    }

    #[zbus(property)]
    async fn locked(&self) -> bool {
        self.sh.st().locked()
    }

    #[zbus(property)]
    async fn created(&self) -> u64 {
        self.sh.st().contents().map(|c| c.created).unwrap_or(0)
    }

    #[zbus(property)]
    async fn modified(&self) -> u64 {
        self.sh.st().contents().map(|c| c.modified).unwrap_or(0)
    }

    #[zbus(signal)]
    async fn item_created(e: &SignalEmitter<'_>, item: ObjectPath<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn item_deleted(e: &SignalEmitter<'_>, item: ObjectPath<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn item_changed(e: &SignalEmitter<'_>, item: ObjectPath<'_>) -> zbus::Result<()>;
}

pub struct ItemObject {
    sh: Arc<Shared>,
    id: u64,
}

impl ItemObject {
    /// Err(AccessDenied) unless the caller saved this item, is allowed it, or the owner allows it now.
    async fn allowed(&self, hdr: &Header<'_>, conn: &Connection, what: Use) -> Result<(), Error> {
        let caller = sender(hdr)?;
        if access::permit(&self.sh, conn, &caller, &[self.id], what)
            .await
            .is_empty()
        {
            return Err(Error::AccessDenied(
                "the owner did not allow this app to use that item".into(),
            ));
        }
        Ok(())
    }
}

#[interface(name = "org.freedesktop.Secret.Item")]
impl ItemObject {
    async fn delete(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<OwnedObjectPath, Error> {
        let id = self.id;
        self.allowed(&hdr, conn, Use::Delete).await?;
        self.sh.st().change(|c| {
            c.items.retain(|i| i.id != id);
            Ok(())
        })?;
        // this object is removed after the reply: zbus is inside its method now
        let (sh, conn) = (self.sh.clone(), conn.clone());
        tokio::spawn(async move {
            if let Err(e) = sync_items(&sh, &conn).await {
                eprintln!("infynitae-keyring: serving the items after a delete: {e}");
            }
        });
        Ok(root())
    }

    /// The reply is one argument, the struct `(oayays)`: zbus would send a struct return as its four fields.
    async fn get_secret(
        &self,
        session: ObjectPath<'_>,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(Secret,), Error> {
        let caller = sender(&hdr)?;
        {
            let st = self.sh.st();
            st.session(session.as_str(), &caller)?;
            st.item(self.id)?;
        }
        self.allowed(&hdr, conn, Use::Read).await?;
        let st = self.sh.st();
        let it = st.item(self.id)?;
        Ok((st.wrap(session.as_str(), &caller, &it.secret, &it.content_type)?,))
    }

    async fn set_secret(
        &self,
        secret: Secret,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(), Error> {
        let caller = sender(&hdr)?;
        let id = self.id;
        self.allowed(&hdr, conn, Use::Change).await?;
        {
            let mut st = self.sh.st();
            let plain = st.unwrap(&secret, &caller)?;
            st.change(|c| {
                let it = c
                    .items
                    .iter_mut()
                    .find(|i| i.id == id)
                    .ok_or_else(|| Error::NoSuchObject(format!("no item {id}")))?;
                it.secret.zeroize();
                it.secret = plain.to_vec();
                if !secret.content_type.is_empty() {
                    it.content_type = secret.content_type.clone();
                }
                it.modified = now();
                Ok(())
            })?;
        }
        item_changed(conn, id).await;
        Ok(())
    }

    #[zbus(property)]
    async fn locked(&self) -> bool {
        self.sh.st().locked()
    }

    /// Empty while locked: the attributes are inside the encrypted part of the file.
    #[zbus(property)]
    async fn attributes(&self) -> HashMap<String, String> {
        self.sh
            .st()
            .item(self.id)
            .map(|i| i.attributes.clone().into_iter().collect())
            .unwrap_or_default()
    }

    #[zbus(property)]
    async fn set_attributes(
        &self,
        attributes: HashMap<String, String>,
        #[zbus(header)] hdr: Option<Header<'_>>,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<()> {
        let id = self.id;
        let hdr =
            hdr.ok_or_else(|| zbus::fdo::Error::AccessDenied("a change without a caller".into()))?;
        self.allowed(&hdr, conn, Use::Change).await.map_err(fdo)?;
        self.sh
            .st()
            .change(|c| {
                let it = c
                    .items
                    .iter_mut()
                    .find(|i| i.id == id)
                    .ok_or_else(locked_error)?;
                it.attributes = attributes.into_iter().collect();
                it.modified = now();
                Ok(())
            })
            .map_err(fdo)
    }

    #[zbus(property)]
    async fn label(&self) -> String {
        self.sh
            .st()
            .item(self.id)
            .map(|i| i.label.clone())
            .unwrap_or_default()
    }

    #[zbus(property)]
    async fn set_label(
        &self,
        label: String,
        #[zbus(header)] hdr: Option<Header<'_>>,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<()> {
        let id = self.id;
        let hdr =
            hdr.ok_or_else(|| zbus::fdo::Error::AccessDenied("a change without a caller".into()))?;
        self.allowed(&hdr, conn, Use::Change).await.map_err(fdo)?;
        self.sh
            .st()
            .change(|c| {
                let it = c
                    .items
                    .iter_mut()
                    .find(|i| i.id == id)
                    .ok_or_else(locked_error)?;
                it.label = label;
                it.modified = now();
                Ok(())
            })
            .map_err(fdo)
    }

    #[zbus(property)]
    async fn created(&self) -> u64 {
        self.sh.st().item(self.id).map(|i| i.created).unwrap_or(0)
    }

    #[zbus(property)]
    async fn modified(&self) -> u64 {
        self.sh.st().item(self.id).map(|i| i.modified).unwrap_or(0)
    }
}

pub struct SessionObject {
    sh: Arc<Shared>,
    path: String,
}

#[interface(name = "org.freedesktop.Secret.Session")]
impl SessionObject {
    async fn close(&self, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &Connection) {
        let Ok(caller) = sender(&hdr) else { return };
        {
            let mut st = self.sh.st();
            // only the app that opened it closes it
            if st
                .sessions
                .get(&self.path)
                .map(|s| s.owner != caller)
                .unwrap_or(true)
            {
                return;
            }
            st.sessions.remove(&self.path);
        }
        let (conn, p) = (conn.clone(), self.path.clone());
        tokio::spawn(async move {
            let _ = conn
                .object_server()
                .remove::<SessionObject, _>(p.as_str())
                .await;
        });
    }
}

enum Action {
    Unlock {
        objects: Vec<OwnedObjectPath>,
    },
    Create {
        new: NewItem,
        replace: bool,
        caller: String,
    },
}

pub struct PromptObject {
    sh: Arc<Shared>,
    path: String,
    action: Mutex<Option<Action>>,
    cancel: Arc<Notify>,
}

/// Bounds on what one app can hold open (review 2026-11-11 b, 3).
const MAX_PROMPTS_PER_APP: usize = 16;
const MAX_SESSIONS_PER_APP: usize = 64;

async fn new_prompt(
    sh: &Arc<Shared>,
    conn: &Connection,
    owner: &str,
    action: Action,
) -> Result<OwnedObjectPath, Error> {
    let p = {
        let mut st = sh.st();
        // a locked keyring keeps each pending request (a whole new item) until its app leaves: bounded per app
        if st.prompts.values().filter(|o| *o == owner).count() >= MAX_PROMPTS_PER_APP {
            return Err(Error::Failed(
                "too many prompts waiting for this app".into(),
            ));
        }
        let p = format!("{PROMPT_PREFIX}{}", st.next);
        st.next += 1;
        st.prompts.insert(p.clone(), owner.to_string());
        p
    };
    let prompt = PromptObject {
        sh: sh.clone(),
        path: p.clone(),
        action: Mutex::new(Some(action)),
        cancel: Arc::new(Notify::new()),
    };
    conn.object_server().at(p.as_str(), prompt).await?;
    Ok(path(&p))
}

impl PromptObject {
    fn owned_by(&self, caller: &str) -> Result<(), Error> {
        match self.sh.st().prompts.get(&self.path) {
            Some(o) if o == caller => Ok(()),
            _ => Err(Error::AccessDenied(
                "this prompt belongs to another app".into(),
            )),
        }
    }
}

#[interface(name = "org.freedesktop.Secret.Prompt")]
impl PromptObject {
    async fn prompt(
        &self,
        _window_id: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(), Error> {
        self.owned_by(&sender(&hdr)?)?;
        let action = self
            .action
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| Error::Failed("this prompt has already run".into()))?;
        tokio::spawn(run_prompt(
            self.sh.clone(),
            conn.clone(),
            self.path.clone(),
            action,
            self.cancel.clone(),
        ));
        Ok(())
    }

    async fn dismiss(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(), Error> {
        self.owned_by(&sender(&hdr)?)?;
        // running: it notices the cancel; not started yet: finish it here
        self.cancel.notify_one();
        let pending = self.action.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(action) = pending {
            let create = matches!(action, Action::Create { .. });
            tokio::spawn(finish_prompt(
                self.sh.clone(),
                conn.clone(),
                self.path.clone(),
                create,
                None,
            ));
        }
        Ok(())
    }

    #[zbus(signal)]
    async fn completed(
        e: &SignalEmitter<'_>,
        dismissed: bool,
        result: Value<'_>,
    ) -> zbus::Result<()>;
}

async fn run_prompt(
    sh: Arc<Shared>,
    conn: Connection,
    p: String,
    action: Action,
    cancel: Arc<Notify>,
) {
    let create = matches!(action, Action::Create { .. });
    let unlocked = tokio::select! {
        ok = unlock_by_asking(&sh) => ok,
        _ = cancel.notified() => false,
        // the ask card is closed with the dropped future (kill_on_drop)
        _ = sh.unlocked_elsewhere.notified() => !sh.st().locked(),
    };
    if unlocked {
        let _ = sync_items(&sh, &conn).await;
        locked_changed(&sh, &conn).await;
    }
    let result = if !unlocked {
        None
    } else {
        match action {
            Action::Unlock { objects } => Some(Value::from(objects)),
            Action::Create {
                new,
                replace,
                caller,
            } => {
                let made = store_new(&sh, &conn, &caller, new, replace).await;
                match made {
                    Ok(id) => {
                        let _ = sync_items(&sh, &conn).await;
                        item_changed(&conn, id).await;
                        Some(Value::from(item_path(id)))
                    }
                    Err(e) => {
                        eprintln!("infynitae-keyring: storing after the unlock: {e}");
                        None
                    }
                }
            }
        }
    };
    finish_prompt(sh, conn, p, create, result).await;
}

/// Sends Completed and removes the prompt. Dismissed when `result` is None: then the result is the empty one of
/// its kind, "/" for a create (an object path) and no objects for an unlock.
async fn finish_prompt(
    sh: Arc<Shared>,
    conn: Connection,
    p: String,
    create: bool,
    result: Option<Value<'static>>,
) {
    sh.st().prompts.remove(&p);
    let dismissed = result.is_none();
    let result = result.unwrap_or_else(|| {
        if create {
            Value::from(root())
        } else {
            Value::from(Vec::<OwnedObjectPath>::new())
        }
    });
    if let Ok(e) = SignalEmitter::new(&conn, p.as_str()) {
        if let Err(err) = PromptObject::completed(&e, dismissed, result).await {
            eprintln!("infynitae-keyring: sending a prompt's result: {err}");
        }
    }
    let _ = conn
        .object_server()
        .remove::<PromptObject, _>(p.as_str())
        .await;
}

/// Asks for the password until the keyring opens (or makes the keyring, the first time). False when dismissed,
/// after TRIES wrong passwords, or when the file cannot be read.
async fn unlock_by_asking(sh: &Arc<Shared>) -> bool {
    let _one_card = sh.unlocking.lock().await;
    let (exists, file) = {
        let st = sh.st();
        if !st.locked() {
            return true;
        }
        (st.keyring.is_some(), st.path.clone())
    };
    if !exists {
        return create_by_asking(sh, file).await;
    }
    for attempt in 0..TRIES {
        let title = if attempt == 0 {
            "Password to unlock the keyring"
        } else {
            "Wrong password. Password to unlock the keyring"
        };
        let Some(pw) = ask(sh, title).await else {
            return false;
        };
        let f = file.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let mut k = Keyring::open(&f)?;
            k.unlock(&pw)?;
            Ok::<_, store::Error>(k)
        })
        .await;
        match opened {
            Ok(Ok(k)) => {
                sh.st().install(k);
                sh.unlocked_elsewhere.notify_waiters();
                return true;
            }
            Ok(Err(store::Error::WrongPassword)) => {
                if !sh.st().locked() {
                    return true;
                }
                continue;
            }
            Ok(Err(e)) => {
                eprintln!("infynitae-keyring: {}: {e}", file.display());
                return false;
            }
            Err(e) => {
                eprintln!("infynitae-keyring: the unlock stopped: {e}");
                return false;
            }
        }
    }
    false
}

async fn create_by_asking(sh: &Arc<Shared>, file: PathBuf) -> bool {
    let mut title = "Choose a password for the new keyring";
    for _ in 0..TRIES {
        let Some(pw) = ask(sh, title).await else {
            return false;
        };
        let Some(again) = ask(sh, "Type the same password again").await else {
            return false;
        };
        if *pw != *again {
            title = "The two did not match. Choose a password for the new keyring";
            continue;
        }
        if sh.st().keyring.is_some() {
            // made meanwhile (by `init`, or opened by the lock screen): never make a second one over it
            return !sh.st().locked();
        }
        let made =
            tokio::task::spawn_blocking(move || Keyring::create(&file, &pw, "Login", now())).await;
        return match made {
            Ok(Ok(k)) => {
                let mut st = sh.st();
                if st.keyring.is_none() {
                    st.keyring = Some(k);
                }
                drop(st);
                sh.unlocked_elsewhere.notify_waiters();
                true
            }
            Ok(Err(e)) => {
                eprintln!("infynitae-keyring: making the keyring: {e}");
                false
            }
            Err(e) => {
                eprintln!("infynitae-keyring: making the keyring stopped: {e}");
                false
            }
        };
    }
    false
}

/// Asks for a password.
async fn ask(sh: &Arc<Shared>, title: &str) -> Option<Zeroizing<Vec<u8>>> {
    run_ask(sh, &["--secret"], title, None).await
}

/// Asks the owner to pick one of `choices`; the picked one, or None when dismissed.
/// How long a permission card waits for the owner; unanswered, it counts as Deny (review 2026-11-11 b, 1: a
/// card left open must not hold up other apps).
const CARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

pub async fn ask_choice(sh: &Arc<Shared>, title: &str, choices: &[&str]) -> Option<String> {
    let asked = run_ask(sh, &[], title, Some(choices.join("\n") + "\n"));
    // the card closes with the dropped future (kill_on_drop)
    let picked = tokio::time::timeout(CARD_TIMEOUT, asked).await.ok()??;
    let picked = String::from_utf8_lossy(&picked).into_owned();
    choices
        .iter()
        .find(|c| **c == picked)
        .map(|c| c.to_string())
}

/// Runs the ask program; its answer without the final newline, or None when dismissed or empty. Read into one
/// fixed buffer, so no copy of a password is left behind by a growing vector.
async fn run_ask(
    sh: &Arc<Shared>,
    flags: &[&str],
    title: &str,
    input: Option<String>,
) -> Option<Zeroizing<Vec<u8>>> {
    use tokio::io::AsyncWriteExt;
    let (prog, args) = sh.ask.split_first()?;
    // the title (part of an item's label) goes on standard input, never on the command line, where any user could
    // read it in /proc (review 2026-11-11, second part, 6); the choices follow it there
    let mut child = tokio::process::Command::new(prog)
        .args(args)
        .args(flags)
        .arg("--title-stdin")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| eprintln!("infynitae-keyring: running {prog}: {e}"))
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let title_line = title.replace(['\n', '\r'], " ");
        // a card may answer without reading all of it (and be gone): its answer below is what counts
        if stdin
            .write_all(format!("{title_line}\n").as_bytes())
            .await
            .is_ok()
        {
            if let Some(text) = input {
                let _ = stdin.write_all(text.as_bytes()).await;
            }
        }
        // dropped here: the card reads to the end
    }
    let mut out = child.stdout.take()?;
    let mut buf = Zeroizing::new([0u8; 1024]);
    let mut n = 0;
    while n < buf.len() {
        match out.read(&mut buf[n..]).await {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    if n == buf.len() {
        return None; // longer than any answer the ask card gives
    }
    if !child.wait().await.ok()?.success() {
        return None;
    }
    let mut end = n;
    if end > 0 && buf[end - 1] == b'\n' {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    let mut pw = Zeroizing::new(Vec::with_capacity(end));
    pw.extend_from_slice(&buf[..end]);
    Some(pw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_paths_round_trip_and_reject_lookalikes() {
        assert_eq!(item_id(item_path(42).as_str()), Some(42));
        for p in [
            LOGIN_PATH,
            "/org/freedesktop/secrets/collection/login/",
            "/org/freedesktop/secrets/collection/login/4a",
            "/org/freedesktop/secrets/collection/loginx/4",
            "/org/freedesktop/secrets/collection/login/4/5",
        ] {
            assert_eq!(item_id(p), None, "{p}");
        }
    }

    fn state_with(items: &[(&str, &str)]) -> State {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ikr-svc-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("login.keyring");
        let k = Keyring::create(&p, b"pw", "Login", 1).unwrap();
        let mut st = State {
            path: p,
            keyring: Some(k),
            sessions: HashMap::new(),
            next: 1,
            items_served: BTreeSet::new(),
            prompts: HashMap::new(),
        };
        for (svc, secret) in items {
            st.create_item(
                NewItem {
                    app: Some("/usr/bin/secret-tool".into()),
                    label: svc.to_string(),
                    attributes: BTreeMap::from([("service".to_string(), svc.to_string())]),
                    secret: Zeroizing::new(secret.as_bytes().to_vec()),
                    content_type: "text/plain".into(),
                },
                true,
            )
            .unwrap();
        }
        st
    }

    #[test]
    fn search_works_locked_and_replace_keeps_one_item() {
        let mut st = state_with(&[("mael", "a"), ("web", "b"), ("mael", "c")]);
        assert_eq!(st.ids().len(), 2, "the second mael replaced the first");
        let q = HashMap::from([("service".to_string(), "mael".to_string())]);
        let found = st.search(&q);
        assert_eq!(found.len(), 1);
        assert_eq!(st.item(found[0]).unwrap().secret, b"c");
        st.keyring.as_mut().unwrap().lock();
        assert!(st.locked());
        assert_eq!(st.search(&q), found, "found while locked");
        assert!(matches!(st.item(found[0]), Err(Error::IsLocked(_))));
        assert_eq!(st.search(&HashMap::new()).len(), 2);
    }

    #[test]
    fn a_session_serves_only_the_app_that_opened_it() {
        let mut st = state_with(&[("mael", "s3cret")]);
        st.sessions.insert(
            "/s/1".into(),
            Session {
                owner: ":1.5".into(),
                key: Some(Zeroizing::new([9u8; 16])),
            },
        );
        let sec = st.wrap("/s/1", ":1.5", b"s3cret", "text/plain").unwrap();
        assert_ne!(sec.value, b"s3cret");
        assert_eq!(st.unwrap(&sec, ":1.5").unwrap().as_slice(), b"s3cret");
        assert!(matches!(
            st.wrap("/s/1", ":1.6", b"x", ""),
            Err(Error::NoSession(_))
        ));
        assert!(matches!(st.unwrap(&sec, ":1.6"), Err(Error::NoSession(_))));
        assert_eq!(st.forget_owner(":1.5"), vec!["/s/1".to_string()]);
        assert!(st.wrap("/s/1", ":1.5", b"x", "").is_err());
    }

    #[test]
    fn a_failed_write_leaves_memory_as_the_file() {
        let mut st = state_with(&[("mael", "a")]);
        // a folder where the file should be: the rename over it fails
        std::fs::remove_file(&st.path).unwrap();
        std::fs::create_dir(&st.path).unwrap();
        let r = st.create_item(
            NewItem {
                app: None,
                label: "x".into(),
                attributes: BTreeMap::new(),
                secret: Zeroizing::new(b"y".to_vec()),
                content_type: String::new(),
            },
            false,
        );
        assert!(matches!(r, Err(Error::Failed(_))));
        assert_eq!(st.contents().unwrap().items.len(), 1);
        assert!(
            std::fs::read_dir(st.path.parent().unwrap())
                .unwrap()
                .all(|e| { !e.unwrap().file_name().to_string_lossy().contains(".tmp") }),
            "no temporary file left behind"
        );
    }
}
