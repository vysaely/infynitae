//! `SurfaceKey ↔ WlSurface` registry (OBJ-06). The adapter mints keys; core only ever sees keys.

use std::collections::HashMap;
use std::num::NonZeroU64;

use infynitae_core::snapshot::SurfaceKey;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

#[derive(Debug, Default)]
pub struct SurfaceRegistry {
    last: u64,
    entries: Vec<(SurfaceKey, WlSurface)>,
    by_id: HashMap<ObjectId, SurfaceKey>,
}

impl SurfaceRegistry {
    /// The key of a surface, minted on first sight and never reused.
    pub(crate) fn key_for(&mut self, surface: &WlSurface) -> SurfaceKey {
        let id = surface.id();
        if let Some(&k) = self.by_id.get(&id) {
            return k;
        }
        self.last += 1;
        let key = SurfaceKey::from_raw(NonZeroU64::new(self.last).expect("keys start at 1"));
        self.entries.push((key, surface.clone()));
        self.by_id.insert(id, key);
        key
    }

    /// Looks up a registered surface by key. Keys are minted monotonically and `remove` preserves
    /// order, so `entries` is strictly ascending by `SurfaceKey`.
    pub fn surface(&self, key: SurfaceKey) -> Option<&WlSurface> {
        self.entries
            .binary_search_by_key(&key, |(k, _)| *k)
            .ok()
            .map(|i| &self.entries[i].1)
    }

    pub fn key(&self, surface: &WlSurface) -> Option<SurfaceKey> {
        self.by_id.get(&surface.id()).copied()
    }

    /// Role/surface destruction ends the association.
    pub(crate) fn remove(&mut self, surface: &WlSurface) {
        if let Some(key) = self.by_id.remove(&surface.id())
            && let Ok(i) = self.entries.binary_search_by_key(&key, |(k, _)| *k)
        {
            self.entries.remove(i);
        }
    }
}
