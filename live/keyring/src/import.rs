//! `infynitae-keyring import`: copies every item from the keyring serving the bus now (gnome-keyring, before the
//! switch) into this keyring's file. It reads through the Secret Service like any app, over an encrypted (dh)
//! session, so it sees what the running keyring shows: items of unlocked collections only.

use crate::dh;
use crate::service::{Secret, BUS_NAME, SERVICE_PATH};
use std::collections::{BTreeMap, HashMap};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};
use zeroize::Zeroizing;

pub struct Imported {
    pub label: String,
    pub attributes: BTreeMap<String, String>,
    pub secret: Zeroizing<Vec<u8>>,
    pub content_type: String,
    pub created: u64,
    pub modified: u64,
}

pub struct Read {
    pub items: Vec<Imported>,
    pub collections: usize,
    /// items left out because their collection is locked
    pub locked: usize,
}

fn e(err: zbus::Error) -> String {
    err.to_string()
}

async fn proxy<'a>(conn: &Connection, path: &'a str, iface: &'a str) -> Result<Proxy<'a>, String> {
    Proxy::new(conn, BUS_NAME, path, iface).await.map_err(e)
}

/// Every item of every unlocked collection of the service on `conn`.
pub async fn read_all(conn: &Connection) -> Result<Read, String> {
    let service = proxy(conn, SERVICE_PATH, "org.freedesktop.Secret.Service").await?;
    let ours = dh::keypair();
    let (output, session): (OwnedValue, OwnedObjectPath) = service
        .call(
            "OpenSession",
            &(dh::ALGORITHM, Value::from(ours.public.clone())),
        )
        .await
        .map_err(|err| format!("the running keyring refused an encrypted session: {err}"))?;
    let theirs = Vec::<u8>::try_from(output)
        .map_err(|_| "the running keyring sent no dh key".to_string())?;
    let key = dh::derive(&ours, &theirs)
        .map_err(|_| "the running keyring sent an unusable dh key".to_string())?;

    let collections: Vec<OwnedObjectPath> = service.get_property("Collections").await.map_err(e)?;
    let mut out = Read {
        items: Vec::new(),
        collections: 0,
        locked: 0,
    };
    for c in &collections {
        let coll = proxy(conn, c.as_str(), "org.freedesktop.Secret.Collection").await?;
        let items: Vec<OwnedObjectPath> = coll.get_property("Items").await.map_err(e)?;
        if coll.get_property::<bool>("Locked").await.map_err(e)? {
            out.locked += items.len();
            continue;
        }
        out.collections += 1;
        if items.is_empty() {
            continue;
        }
        let secrets: HashMap<OwnedObjectPath, Secret> = service
            .call("GetSecrets", &(&items, &session))
            .await
            .map_err(e)?;
        for p in &items {
            let Some(s) = secrets.get(p) else {
                out.locked += 1; // locked on its own
                continue;
            };
            let item = proxy(conn, p.as_str(), "org.freedesktop.Secret.Item").await?;
            let plain = dh::decrypt(&key, &s.parameters, &s.value)
                .map_err(|_| format!("the secret of {} did not decrypt", p.as_str()))?;
            let attributes: HashMap<String, String> =
                item.get_property("Attributes").await.map_err(e)?;
            out.items.push(Imported {
                label: item.get_property("Label").await.map_err(e)?,
                attributes: attributes.into_iter().collect(),
                secret: plain,
                content_type: s.content_type.clone(),
                created: item.get_property("Created").await.unwrap_or(0),
                modified: item.get_property("Modified").await.unwrap_or(0),
            });
        }
    }
    let close = proxy(conn, session.as_str(), "org.freedesktop.Secret.Session").await?;
    let _: Result<(), _> = close.call("Close", &()).await;
    Ok(out)
}
