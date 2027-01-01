//! Freedesktop Thumbnail Spec 0.8.0 disk cache (`~/.cache/thumbnails/normal/<md5>.png`, 128x128
//! max, mode 0600 atomic write), inline RFC 1321 MD5, bounded RAM LRU cache (cap 128), and
//! background thumbnail decoder using the existing `image` and `png` crates.

use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

pub const THUMB_MAX_DIM: u32 = 128;
pub const DEFAULT_THUMB_CACHE_CAP: usize = 128;

const MAX_IMAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 64_000_000;
const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_IMAGE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

static THUMB_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/* ---- Inline RFC 1321 MD5 ---- */

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
    21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

/// Computes the 128-bit RFC 1321 MD5 digest of `data` (used only for Freedesktop Thumbnail Spec
/// cache filenames, never for security).
pub fn md5(data: &[u8]) -> [u8; 16] {
    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(MD5_S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

pub fn md5_hex(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = md5(data);
    let mut s = String::with_capacity(32);
    for b in digest {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

/* ---- Freedesktop Thumbnail Spec 0.8.0 URI & disk cache ---- */

/// Encodes an absolute path as a canonical `file://` URI per RFC 3986 / Freedesktop Thumbnail Spec.
pub fn file_uri_for_thumb(path: &Path) -> String {
    let bytes = path.as_os_str().as_bytes();
    let mut out = String::with_capacity(7 + bytes.len() * 2);
    out.push_str("file://");
    for &b in bytes {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn default_thumb_cache_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("thumbnails/normal"));
    }
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".cache/thumbnails/normal"))
}

pub fn thumbnail_cache_path(cache_dir: &Path, path: &Path) -> PathBuf {
    let uri = file_uri_for_thumb(path);
    cache_dir.join(format!("{}.png", md5_hex(uri.as_bytes())))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThumbImage {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA8 bytes matching Cairo's `Format::ARgb32` on little-endian Linux.
    pub bgra: Vec<u8>,
}

fn rgba_to_premul_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let a = px[3] as u16;
        let r = ((px[0] as u16 * a + 127) / 255) as u8;
        let g = ((px[1] as u16 * a + 127) / 255) as u8;
        let b = ((px[2] as u16 * a + 127) / 255) as u8;
        bgra.push(b);
        bgra.push(g);
        bgra.push(r);
        bgra.push(px[3]);
    }
    bgra
}

/// Reads a cached Freedesktop PNG thumbnail if it exists and its `Thumb::MTime` matches
/// `source_mtime`.
pub fn read_cached_thumb(cache_path: &Path, source_mtime: i64) -> Option<ThumbImage> {
    let file = File::open(cache_path).ok()?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.width == 0
        || info.height == 0
        || info.width > THUMB_MAX_DIM
        || info.height > THUMB_MAX_DIM
    {
        return None;
    }
    let cached_mtime = info
        .uncompressed_latin1_text
        .iter()
        .find(|t| t.keyword == "Thumb::MTime")
        .and_then(|t| t.text.trim().parse::<i64>().ok())?;
    if cached_mtime != source_mtime {
        return None;
    }

    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..frame.buffer_size()];
    let rgba: Vec<u8> = match frame.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((frame.width * frame.height * 4) as usize);
            for px in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((frame.width * frame.height * 4) as usize);
            for px in bytes.as_chunks::<2>().0 {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((frame.width * frame.height * 4) as usize);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };

    Some(ThumbImage {
        width: frame.width,
        height: frame.height,
        bgra: rgba_to_premul_bgra(&rgba),
    })
}

/// Atomically writes a Freedesktop PNG thumbnail (mode `0600`) with `Thumb::URI` and
/// `Thumb::MTime` chunks.
pub fn write_cached_thumb(
    cache_path: &Path,
    source_path: &Path,
    source_mtime: i64,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> std::io::Result<()> {
    let parent = cache_path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent dir"))?;
    if !parent.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }

    let seq = THUMB_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".inf-thumb-{}-{seq}.png", std::process::id()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)?;

    let write_res = (|| -> std::io::Result<()> {
        let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .add_text_chunk("Thumb::URI".to_string(), file_uri_for_thumb(source_path))
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        encoder
            .add_text_chunk("Thumb::MTime".to_string(), source_mtime.to_string())
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let mut writer = encoder
            .write_header()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        writer
            .finish()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    if let Err(e) = fs::rename(&tmp_path, cache_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

/// Loads a thumbnail from the Freedesktop disk cache, or decodes the source image, scales it to
/// at most 128x128, writes the disk cache atomically, and returns premultiplied BGRA8 bytes.
pub fn load_or_generate_thumb(
    source_path: &Path,
    source_mtime: i64,
    cache_dir: Option<&Path>,
) -> Option<ThumbImage> {
    let cache_path = cache_dir.map(|dir| thumbnail_cache_path(dir, source_path));
    if let Some(ref cp) = cache_path {
        if let Some(cached) = read_cached_thumb(cp, source_mtime) {
            return Some(cached);
        }
    }

    let meta = fs::metadata(source_path).ok()?;
    if !meta.is_file() || meta.len() > MAX_IMAGE_FILE_BYTES {
        return None;
    }

    let mut reader = ImageReader::open(source_path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);
    reader.limits(limits.clone());

    let mut decoder = reader.into_decoder().ok()?;
    let (orig_w, orig_h) = decoder.dimensions();
    if orig_w == 0 || orig_h == 0 || (orig_w as u64) * (orig_h as u64) > MAX_IMAGE_PIXELS {
        return None;
    }

    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    let dyn_img = DynamicImage::from_decoder(decoder).ok()?;
    let scaled = if orig_w > THUMB_MAX_DIM || orig_h > THUMB_MAX_DIM {
        dyn_img.resize(THUMB_MAX_DIM, THUMB_MAX_DIM, FilterType::Triangle)
    } else {
        dyn_img
    };
    let rgba = scaled.to_rgba8();
    let (w, h) = rgba.dimensions();
    let raw_rgba = rgba.as_raw();

    if let Some(ref cp) = cache_path {
        let _ = write_cached_thumb(cp, source_path, source_mtime, w, h, raw_rgba);
    }

    Some(ThumbImage {
        width: w,
        height: h,
        bgra: rgba_to_premul_bgra(raw_rgba),
    })
}

/* ---- Bounded RAM LRU cache ---- */

pub struct ThumbCache {
    cap: usize,
    tick: u64,
    entries: HashMap<(PathBuf, i64), (u64, Option<ThumbImage>)>,
}

impl ThumbCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            tick: 0,
            entries: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn peek(&self, path: &Path, modified_secs: i64) -> Option<Option<&ThumbImage>> {
        self.entries
            .get(&(path.to_path_buf(), modified_secs))
            .map(|(_, img)| img.as_ref())
    }

    #[cfg(test)]
    pub fn get(&mut self, path: &Path, modified_secs: i64) -> Option<Option<&ThumbImage>> {
        let key = (path.to_path_buf(), modified_secs);
        if !self.entries.contains_key(&key) {
            return None;
        }
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(&key)?;
        entry.0 = tick;
        Some(entry.1.as_ref())
    }

    pub fn insert(&mut self, path: PathBuf, modified_secs: i64, image: Option<ThumbImage>) {
        let key = (path, modified_secs);
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if let Some(slot) = self.entries.get_mut(&key) {
            *slot = (tick, image);
            return;
        }
        if self.entries.len() >= self.cap {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.entries.insert(key, (tick, image));
    }
}

impl Default for ThumbCache {
    fn default() -> Self {
        Self::new(DEFAULT_THUMB_CACHE_CAP)
    }
}

/* ---- Background thumbnail worker ---- */

pub struct ThumbLoaded {
    pub path: PathBuf,
    pub modified_secs: i64,
    pub image: Option<ThumbImage>,
}

struct ThumbQueue {
    pending: VecDeque<(PathBuf, i64)>,
    queued_set: HashSet<(PathBuf, i64)>,
    closed: bool,
}

pub struct ThumbWorker {
    shared: Arc<(Mutex<ThumbQueue>, Condvar)>,
}

impl ThumbWorker {
    pub fn spawn(
        cache_dir: Option<PathBuf>,
        notify: impl Fn(ThumbLoaded) + Send + 'static,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(ThumbQueue {
                pending: VecDeque::new(),
                queued_set: HashSet::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker_count = thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 4))
            .unwrap_or(2);
        let notify = Arc::new(Mutex::new(notify));
        let cache_dir = cache_dir.map(Arc::new);

        for idx in 0..worker_count {
            let worker_shared = Arc::clone(&shared);
            let worker_notify = Arc::clone(&notify);
            let worker_cache = cache_dir.clone();

            thread::Builder::new()
                .name(format!("inf-thumbs-{idx}"))
                .spawn(move || loop {
                    let item = {
                        let (lock, cv) = &*worker_shared;
                        let mut q = match lock.lock() {
                            Ok(g) => g,
                            Err(_) => break,
                        };
                        while q.pending.is_empty() && !q.closed {
                            q = match cv.wait(q) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                        if q.closed {
                            break;
                        }
                        let popped = q.pending.pop_front();
                        if let Some(ref k) = popped {
                            q.queued_set.remove(k);
                        }
                        popped
                    };

                    if let Some((path, modified_secs)) = item {
                        let image = load_or_generate_thumb(
                            &path,
                            modified_secs,
                            worker_cache.as_deref().map(PathBuf::as_path),
                        );
                        if let Ok(cb) = worker_notify.lock() {
                            cb(ThumbLoaded {
                                path,
                                modified_secs,
                                image,
                            });
                        }
                    }
                })
                .expect("spawn thumbnail worker thread");
        }

        Self { shared }
    }

    pub fn request(&self, path: PathBuf, modified_secs: i64) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut q) = lock.lock() {
            let key = (path, modified_secs);
            if q.queued_set.insert(key.clone()) {
                q.pending.push_back(key);
                cv.notify_one();
            }
        }
    }

    pub fn clear_pending(&self) {
        let (lock, _) = &*self.shared;
        if let Ok(mut q) = lock.lock() {
            q.pending.clear();
            q.queued_set.clear();
        }
    }
}

impl Drop for ThumbWorker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut q) = lock.lock() {
            q.closed = true;
            q.pending.clear();
            q.queued_set.clear();
            cv.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn md5_matches_rfc1321_test_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        assert_eq!(
            md5_hex(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
            "d174ab98d277d9f5a5611c2c9f419d9f"
        );
    }

    #[test]
    fn freedesktop_cache_path_and_disk_roundtrip_with_0600_mode() {
        let dir =
            std::env::temp_dir().join(format!("infynitae-thumbs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let src_path = dir.join("my photo #1.png");
        let cache_dir = dir.join("thumbnails/normal");

        // URI percent-encoding for Freedesktop Thumbnail Spec 0.8.0
        let uri = file_uri_for_thumb(&src_path);
        assert!(uri.starts_with("file:///"));
        assert!(uri.ends_with("/my%20photo%20%231.png"));
        let expected_cache = cache_dir.join(format!("{}.png", md5_hex(uri.as_bytes())));
        assert_eq!(thumbnail_cache_path(&cache_dir, &src_path), expected_cache);

        // Save a 240x120 PNG and verify generation scales to 128x64 and writes mode 0600.
        let img = image::RgbaImage::from_fn(240, 120, |_, _| image::Rgba([80, 140, 220, 255]));
        img.save(&src_path).unwrap();

        let generated = load_or_generate_thumb(&src_path, 1_700_000_000, Some(&cache_dir))
            .expect("generate thumb");
        assert_eq!((generated.width, generated.height), (128, 64));
        assert_eq!(generated.bgra.len(), 128 * 64 * 4);
        assert!(expected_cache.is_file());

        let mode = fs::metadata(&expected_cache).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // Disk cache hit with matching mtime succeeds without re-decoding source.
        let from_disk =
            read_cached_thumb(&expected_cache, 1_700_000_000).expect("read cached thumb");
        assert_eq!(from_disk, generated);

        // Stale mtime invalidates the cached thumbnail.
        assert!(read_cached_thumb(&expected_cache, 1_700_000_999).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ram_lru_cache_evicts_least_recently_used_entry() {
        let mut cache = ThumbCache::new(3);
        let mk = |w: u32| {
            Some(ThumbImage {
                width: w,
                height: w,
                bgra: vec![0u8; (w * w * 4) as usize],
            })
        };

        cache.insert(PathBuf::from("/a.png"), 1, mk(1));
        cache.insert(PathBuf::from("/b.png"), 1, mk(2));
        cache.insert(PathBuf::from("/c.png"), 1, mk(3));
        assert_eq!(cache.len(), 3);

        // Touch /a.png so /b.png becomes the least recently used entry.
        assert_eq!(cache.get(Path::new("/a.png"), 1).unwrap().unwrap().width, 1);

        cache.insert(PathBuf::from("/d.png"), 1, mk(4));
        assert_eq!(cache.len(), 3);
        assert!(cache.peek(Path::new("/a.png"), 1).is_some());
        assert!(cache.peek(Path::new("/b.png"), 1).is_none());
        assert!(cache.peek(Path::new("/c.png"), 1).is_some());
        assert!(cache.peek(Path::new("/d.png"), 1).is_some());
    }
}
