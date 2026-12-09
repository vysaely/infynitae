//! A program's icon as a PNG file: the largest picture of an icon group inside a Windows program
//! (.exe, .dll: the PE format's resources) or of an .ico file. Windows Vista and later store the
//! 256 px picture as PNG already; the others are bitmaps (DIB) with an AND mask, turned into RGBA
//! here.

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// One picture of an icon group: its size (0 means 256), colour depth and where its data is
/// (a resource id in a program, a file offset and length in an .ico).
struct Picture {
    size: u32,
    bits: u16,
    id_or_offset: u32,
    len: u32,
}

/// The pictures of an icon group (GRPICONDIR in a program, ICONDIR in an .ico file; entries of
/// 14 or 16 bytes).
fn pictures(dir: &[u8], entry_len: usize) -> Vec<Picture> {
    let count = u16_at(dir, 4).unwrap_or(0) as usize;
    (0..count)
        .filter_map(|i| {
            let e = dir.get(6 + i * entry_len..6 + (i + 1) * entry_len)?;
            let w = e[0] as u32;
            Some(Picture {
                size: if w == 0 { 256 } else { w },
                bits: u16_at(e, 6)?,
                len: u32_at(e, 8)?,
                id_or_offset: if entry_len == 14 {
                    u16_at(e, 12)? as u32
                } else {
                    u32_at(e, 12)?
                },
            })
        })
        .collect()
}

/// The biggest picture, the deepest colours among the biggest.
fn best(mut p: Vec<Picture>) -> Option<Picture> {
    p.sort_by_key(|x| (x.size, x.bits));
    p.pop()
}

/// A program file's resource section, readable by resource address.
pub struct Resources<'a> {
    b: &'a [u8],
    /// file offset of the resource directory's root
    root: usize,
    /// (virtual address, virtual size, file offset, raw size) of each section
    sections: Vec<(u32, u32, u32, u32)>,
}

impl<'a> Resources<'a> {
    pub fn open(b: &'a [u8]) -> Option<Resources<'a>> {
        if b.get(0..2)? != b"MZ" {
            return None;
        }
        let pe = u32_at(b, 0x3c)? as usize;
        if b.get(pe..pe + 4)? != b"PE\0\0" {
            return None;
        }
        let coff = pe + 4;
        let nsections = u16_at(b, coff + 2)? as usize;
        let opt_size = u16_at(b, coff + 16)? as usize;
        let opt = coff + 20;
        let (count_at, dirs_at) = match u16_at(b, opt)? {
            0x10b => (opt + 92, opt + 96),
            0x20b => (opt + 108, opt + 112),
            _ => return None,
        };
        if u32_at(b, count_at)? <= 2 {
            return None;
        }
        let res_rva = u32_at(b, dirs_at + 2 * 8)?;
        let sec = opt + opt_size;
        let sections = (0..nsections)
            .filter_map(|i| {
                let s = sec + i * 40;
                Some((
                    u32_at(b, s + 12)?,
                    u32_at(b, s + 8)?,
                    u32_at(b, s + 20)?,
                    u32_at(b, s + 16)?,
                ))
            })
            .collect();
        let mut r = Resources {
            b,
            root: 0,
            sections,
        };
        r.root = r.offset(res_rva)?;
        Some(r)
    }

    /// The file offset of a virtual address
    fn offset(&self, rva: u32) -> Option<usize> {
        self.sections.iter().find_map(|&(va, vsize, ptr, raw)| {
            let span = vsize.max(raw);
            if rva >= va && rva - va < span {
                ptr.checked_add(rva - va).map(|off| off as usize)
            } else {
                None
            }
        })
    }

    /// The entries of the directory at `dir` (an offset from the root): (name or id, is_id,
    /// offset of the child from the root, child is a directory)
    pub fn entries(&self, dir: usize) -> Vec<(u32, bool, usize, bool)> {
        let at = self.root + dir;
        let n = u16_at(self.b, at + 12).unwrap_or(0) as usize
            + u16_at(self.b, at + 14).unwrap_or(0) as usize;
        (0..n)
            .filter_map(|i| {
                let e = at + 16 + i * 8;
                let name = u32_at(self.b, e)?;
                let child = u32_at(self.b, e + 4)?;
                Some((
                    name & 0x7fff_ffff,
                    name & 0x8000_0000 == 0,
                    (child & 0x7fff_ffff) as usize,
                    child & 0x8000_0000 != 0,
                ))
            })
            .collect()
    }

    /// The data of a resource under its name directory: the first language's
    pub fn data(&self, name_dir: usize, is_dir: bool) -> Option<&'a [u8]> {
        let leaf = if is_dir {
            let (_, _, child, child_dir) = *self.entries(name_dir).first()?;
            if child_dir {
                return None;
            }
            child
        } else {
            name_dir
        };
        let rva = u32_at(self.b, self.root + leaf)?;
        let len = u32_at(self.b, self.root + leaf + 4)? as usize;
        let off = self.offset(rva)?;
        self.b.get(off..off.checked_add(len)?)
    }

    pub fn type_dir(&self, kind: u32) -> Option<usize> {
        self.entries(0)
            .into_iter()
            .find(|&(id, is_id, _, d)| is_id && id == kind && d)
            .map(|(_, _, off, _)| off)
    }
}

/// The picture data (PNG or DIB) of icon group `index` in a program: index n >= 0 is the n-th
/// group, a negative one the group whose resource id is -n (as a shortcut's icon index says).
fn from_program(b: &[u8], index: i32) -> Option<&[u8]> {
    let r = Resources::open(b)?;
    let groups = r.entries(r.type_dir(RT_GROUP_ICON)?);
    let group = if index >= 0 {
        groups.get(index as usize).or_else(|| groups.first())?
    } else {
        let want = index.unsigned_abs();
        groups.iter().find(|g| g.1 && g.0 == want)?
    };
    let dir = r.data(group.2, group.3)?;
    let pic = best(pictures(dir, 14))?;
    let icons = r.entries(r.type_dir(RT_ICON)?);
    let icon = icons.iter().find(|i| i.1 && i.0 == pic.id_or_offset)?;
    r.data(icon.2, icon.3)
}

fn from_ico(b: &[u8]) -> Option<&[u8]> {
    if u16_at(b, 0)? != 0 || u16_at(b, 2)? != 1 {
        return None;
    }
    let pic = best(pictures(b, 16))?;
    let start = pic.id_or_offset as usize;
    b.get(start..start.checked_add(pic.len as usize)?)
}

/// A DIB icon picture (BITMAPINFOHEADER, then the colour rows, then the 1-bit AND mask, rows
/// bottom-up) as width, height and RGBA bytes. 1, 4, 8, 24 and 32 bits per pixel, uncompressed.
fn dib_to_rgba(d: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let header = u32_at(d, 0)? as usize;
    let w = u32_at(d, 4)? as i32;
    let h2 = u32_at(d, 8)? as i32;
    let bits = u16_at(d, 14)? as usize;
    if u32_at(d, 16)? != 0 || w <= 0 || h2 < 2 || w > 1024 || h2 > 2048 {
        return None;
    }
    let (w, h) = (w as usize, (h2 / 2) as usize);
    let colours = match u32_at(d, 32)? as usize {
        0 if bits <= 8 => 1 << bits,
        n if bits <= 8 => n.min(256),
        _ => 0,
    };
    let palette = d.get(header..header.checked_add(colours * 4)?)?;
    let pixels = header.checked_add(colours * 4)?;
    let stride = (w.checked_mul(bits)?).div_ceil(32).checked_mul(4)?;
    let mask = pixels.checked_add(stride.checked_mul(h)?)?;
    let mask_stride = w.div_ceil(32).checked_mul(4)?;
    let mut out = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
    let mut any_alpha = false;
    for y in 0..h {
        let row = d.get(pixels + (h - 1 - y) * stride..pixels + (h - y) * stride)?;
        for x in 0..w {
            let (b, g, r, a) = match bits {
                32 => (row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]),
                24 => (row[x * 3], row[x * 3 + 1], row[x * 3 + 2], 255),
                1 | 4 | 8 => {
                    let bit = x * bits;
                    let byte = row[bit / 8];
                    let idx = (byte >> (8 - bits - bit % 8)) & ((1u16 << bits) - 1) as u8;
                    let p = palette.get(idx as usize * 4..idx as usize * 4 + 3)?;
                    (p[0], p[1], p[2], 255)
                }
                _ => return None,
            };
            any_alpha |= bits == 32 && a != 0;
            out[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[r, g, b, a]);
        }
    }
    // below 32 bits, and in 32-bit pictures that leave alpha empty, the AND mask says which
    // pixels are transparent
    if !any_alpha {
        for y in 0..h {
            let Some(row) = d.get(mask + (h - 1 - y) * mask_stride..mask + (h - y) * mask_stride)
            else {
                break;
            };
            for x in 0..w {
                let transparent = row[x / 8] & (0x80 >> (x % 8)) != 0;
                out[(y * w + x) * 4 + 3] = if transparent { 0 } else { 255 };
            }
        }
    }
    Some((w as u32, h as u32, out))
}

fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().ok()?;
    writer.write_image_data(rgba).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// The PNG bytes of the icon in `file` (a program or an .ico), group `index` for a program.
pub fn png_from(file: &[u8], index: i32) -> Option<Vec<u8>> {
    let pic = from_ico(file).or_else(|| from_program(file, index))?;
    if pic.starts_with(PNG_MAGIC) {
        return Some(pic.to_vec());
    }
    let (w, h, rgba) = dib_to_rgba(pic)?;
    encode_png(w, h, &rgba)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A 2x2 32-bit DIB: top-left red, top-right green opaque; bottom row blue, half-transparent.
    pub fn dib32() -> Vec<u8> {
        let mut d = Vec::new();
        for v in [40u32, 2, 4] {
            d.extend(v.to_le_bytes());
        }
        d.extend(1u16.to_le_bytes());
        d.extend(32u16.to_le_bytes());
        d.extend([0u8; 24]);
        // bottom row first
        d.extend([255, 0, 0, 128, 255, 0, 0, 128]);
        d.extend([0, 0, 255, 255, 0, 255, 0, 255]);
        // AND mask: 2 rows of 4 bytes
        d.extend([0u8; 8]);
        d
    }

    /// A program (PE32) with one icon group (id 101) holding `pictures` (width, bits, data) as
    /// icons 1, 2, ...
    pub fn program(pictures: &[(u8, u16, Vec<u8>)]) -> Vec<u8> {
        program_with(pictures, None)
    }

    /// `program` with a version resource (type 16, id 1) when `version` holds one.
    pub fn program_with(pictures: &[(u8, u16, Vec<u8>)], version: Option<&[u8]>) -> Vec<u8> {
        const SEC_VA: u32 = 0x1000;
        const SEC_OFF: usize = 0x200;
        // resource section: root (2 or 3 types), RT_ICON dir, its name dirs and leaves,
        // RT_GROUP_ICON, the version resource
        let n = pictures.len();
        let v = usize::from(version.is_some());
        let mut res = Vec::new();
        let dir = |res: &mut Vec<u8>, entries: &[(u32, u32)]| {
            res.extend([0u8; 12]);
            res.extend(0u16.to_le_bytes());
            res.extend((entries.len() as u16).to_le_bytes());
            for (name, child) in entries {
                res.extend(name.to_le_bytes());
                res.extend(child.to_le_bytes());
            }
        };
        let dir_len = |k: usize| 16 + 8 * k;
        // layout offsets
        let root = 0;
        let icon_dir = root + dir_len(2 + v);
        let icon_langs = icon_dir + dir_len(n);
        let group_dir = icon_langs + n * dir_len(1);
        let group_lang = group_dir + dir_len(1);
        let version_dir = group_lang + dir_len(1);
        let version_lang = version_dir + v * dir_len(1);
        let leaves = version_lang + v * dir_len(1);
        let data_start = leaves + (n + 1 + v) * 16;
        const D: u32 = 0x8000_0000;
        let mut types = vec![
            (RT_ICON, D | icon_dir as u32),
            (RT_GROUP_ICON, D | group_dir as u32),
        ];
        if version.is_some() {
            types.push((16, D | version_dir as u32));
        }
        dir(&mut res, &types);
        dir(
            &mut res,
            &(0..n)
                .map(|i| (i as u32 + 1, D | (icon_langs + i * dir_len(1)) as u32))
                .collect::<Vec<_>>(),
        );
        for i in 0..n {
            dir(&mut res, &[(0, (leaves + i * 16) as u32)]);
        }
        dir(&mut res, &[(101, D | group_lang as u32)]);
        dir(&mut res, &[(0, (leaves + n * 16) as u32)]);
        if version.is_some() {
            dir(&mut res, &[(1, D | version_lang as u32)]);
            dir(&mut res, &[(0, (leaves + (n + 1) * 16) as u32)]);
        }
        // group data
        let mut group = vec![0, 0, 1, 0];
        group.extend((n as u16).to_le_bytes());
        for (i, (w, bits, data)) in pictures.iter().enumerate() {
            group.extend([*w, *w, 0, 0]);
            group.extend(1u16.to_le_bytes());
            group.extend(bits.to_le_bytes());
            group.extend((data.len() as u32).to_le_bytes());
            group.extend((i as u16 + 1).to_le_bytes());
        }
        let mut data: Vec<u8> = Vec::new();
        let mut leaf = Vec::new();
        for (_, _, d) in pictures {
            leaf.push((data_start + data.len(), d.len()));
            data.extend(d);
        }
        leaf.push((data_start + data.len(), group.len()));
        data.extend(&group);
        if let Some(version) = version {
            leaf.push((data_start + data.len(), version.len()));
            data.extend(version);
        }
        for (off, len) in leaf {
            res.extend((SEC_VA + off as u32).to_le_bytes());
            res.extend((len as u32).to_le_bytes());
            res.extend([0u8; 8]);
        }
        assert_eq!(res.len(), data_start);
        res.extend(data);

        let mut b = vec![0u8; SEC_OFF];
        b[0..2].copy_from_slice(b"MZ");
        b[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        let coff = 0x44;
        b[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        b[coff + 16..coff + 18].copy_from_slice(&0xe0u16.to_le_bytes());
        let opt = coff + 20;
        b[opt..opt + 2].copy_from_slice(&0x10bu16.to_le_bytes());
        b[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
        b[opt + 96 + 16..opt + 96 + 20].copy_from_slice(&SEC_VA.to_le_bytes());
        b[opt + 96 + 20..opt + 96 + 24].copy_from_slice(&(res.len() as u32).to_le_bytes());
        let sec = opt + 0xe0;
        b[sec..sec + 5].copy_from_slice(b".rsrc");
        b[sec + 8..sec + 12].copy_from_slice(&(res.len() as u32).to_le_bytes());
        b[sec + 12..sec + 16].copy_from_slice(&SEC_VA.to_le_bytes());
        b[sec + 16..sec + 20].copy_from_slice(&(res.len() as u32).to_le_bytes());
        b[sec + 20..sec + 24].copy_from_slice(&(SEC_OFF as u32).to_le_bytes());
        b.extend(res);
        b
    }

    fn decode(png_bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let mut r = png::Decoder::new(std::io::Cursor::new(png_bytes))
            .read_info()
            .unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        (info.width, info.height, buf[..info.buffer_size()].to_vec())
    }

    #[test]
    fn bitmap_icon_from_a_program() {
        let exe = program(&[(2, 32, dib32())]);
        let (w, h, px) = decode(&png_from(&exe, 0).unwrap());
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            px,
            [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 128, 0, 0, 255, 128]
        );
        // by resource id, as a negative shortcut icon index
        assert!(png_from(&exe, -101).is_some());
        assert!(png_from(&exe, -7).is_none());
    }

    #[test]
    fn the_biggest_picture_and_stored_png_kept() {
        let big = encode_png(3, 3, &[7u8; 36]).unwrap();
        let exe = program(&[(2, 32, dib32()), (0, 32, big.clone())]);
        assert_eq!(png_from(&exe, 0).unwrap(), big);
    }

    #[test]
    fn paletted_bitmap_uses_the_and_mask() {
        // 2x1... icons are square; 2x2 at 1 bit: palette black, white; mask hides top-left
        let mut d = Vec::new();
        for v in [40u32, 2, 4] {
            d.extend(v.to_le_bytes());
        }
        d.extend(1u16.to_le_bytes());
        d.extend(1u16.to_le_bytes());
        d.extend([0u8; 24]);
        d.extend([0, 0, 0, 0, 255, 255, 255, 0]);
        // rows bottom-up, 4 bytes each: bottom row white black, top row black white
        d.extend([0b1000_0000, 0, 0, 0, 0b0100_0000, 0, 0, 0]);
        // mask bottom-up: bottom row none, top row the first pixel
        d.extend([0, 0, 0, 0, 0b1000_0000, 0, 0, 0]);
        let (w, h, px) = dib_to_rgba(&d).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            px,
            [0, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 255]
        );
    }

    #[test]
    fn ico_files_and_non_icons() {
        let pic = dib32();
        let mut ico = vec![0, 0, 1, 0, 1, 0, 2, 2, 0, 0, 1, 0, 32, 0];
        ico.extend((pic.len() as u32).to_le_bytes());
        ico.extend(22u32.to_le_bytes());
        ico.extend(&pic);
        assert_eq!(decode(&png_from(&ico, 0).unwrap()).0, 2);
        assert!(png_from(b"not a program", 0).is_none());
        let mut no_res = program(&[(2, 32, dib32())]);
        no_res[0x40] = b'X';
        assert!(png_from(&no_res, 0).is_none());
    }
}
