//! The name a Windows program gives itself: ProductName, else FileDescription, from its version
//! resource (VS_VERSIONINFO: nested blocks of length, value length, type, a UTF-16 key, the value
//! and the blocks inside, each starting on 4 bytes).

use crate::icon::Resources;

const RT_VERSION: u32 = 16;

struct Block<'a> {
    b: &'a [u8],
    key: String,
    /// where the value starts
    value: usize,
    value_len: usize,
}

fn aligned(n: usize) -> usize {
    n.div_ceil(4) * 4
}

fn utf16_to_nul(b: &[u8]) -> (String, usize) {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    (String::from_utf16_lossy(&units), (units.len() + 1) * 2)
}

fn block(b: &[u8]) -> Option<Block<'_>> {
    let len = u16::from_le_bytes([*b.first()?, *b.get(1)?]) as usize;
    let value_len = u16::from_le_bytes([*b.get(2)?, *b.get(3)?]) as usize;
    let b = b.get(..len)?;
    let (key, key_len) = utf16_to_nul(b.get(6..)?);
    Some(Block {
        b,
        key,
        value: aligned(6 + key_len),
        value_len,
    })
}

/// The blocks inside `parent`, from `at`.
fn children<'a>(parent: &Block<'a>, mut at: usize) -> Vec<Block<'a>> {
    let mut out = Vec::new();
    while let Some(child) = parent.b.get(at..).and_then(block) {
        if child.b.len() < 6 {
            break;
        }
        at += aligned(child.b.len());
        out.push(child);
    }
    out
}

pub fn program_name(file: &[u8]) -> Option<String> {
    let r = Resources::open(file)?;
    let (_, _, dir, is_dir) = *r.entries(r.type_dir(RT_VERSION)?).first()?;
    let root = block(r.data(dir, is_dir)?)?;
    // the root's value is the binary VS_FIXEDFILEINFO
    let info = children(&root, aligned(root.value + root.value_len))
        .into_iter()
        .find(|c| c.key == "StringFileInfo")?;
    let strings: Vec<(String, String)> = children(&info, info.value)
        .iter()
        .flat_map(|table| children(table, table.value))
        .filter_map(|s| {
            let text = utf16_to_nul(s.b.get(s.value..)?).0;
            Some((s.key, text.trim().to_string()))
        })
        .collect();
    ["ProductName", "FileDescription"].iter().find_map(|want| {
        strings
            .iter()
            .find(|(key, text)| key == want && !text.is_empty())
            .map(|(_, text)| text.clone())
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn put(key: &str, value: &[u8], value_len: usize, children: &[Vec<u8>]) -> Vec<u8> {
        let mut b = vec![0, 0];
        b.extend((value_len as u16).to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(key.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        b.resize(aligned(b.len()), 0);
        b.extend(value);
        for c in children {
            b.resize(aligned(b.len()), 0);
            b.extend(c);
        }
        let len = b.len() as u16;
        b[..2].copy_from_slice(&len.to_le_bytes());
        b
    }

    /// A version resource with these strings.
    pub fn version_resource(strings: &[(&str, &str)]) -> Vec<u8> {
        let strings: Vec<_> = strings
            .iter()
            .map(|(k, v)| {
                let value: Vec<u8> = v
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect();
                put(k, &value, value.len() / 2, &[])
            })
            .collect();
        let table = put("040904b0", &[], 0, &strings);
        let info = put("StringFileInfo", &[], 0, &[table]);
        put("VS_VERSION_INFO", &[0; 52], 52, &[info])
    }

    #[test]
    fn product_name_comes_before_the_description() {
        use crate::icon::tests::{dib32, program_with};
        let pictures = [(2, 32, dib32())];
        let both = version_resource(&[
            ("FileDescription", "Setup program"),
            ("ProductName", "Paint Box"),
        ]);
        let exe = program_with(&pictures, Some(&both));
        assert_eq!(program_name(&exe).as_deref(), Some("Paint Box"));
        let one = version_resource(&[("ProductName", " "), ("FileDescription", "Viewer")]);
        let exe = program_with(&pictures, Some(&one));
        assert_eq!(program_name(&exe).as_deref(), Some("Viewer"));
        assert_eq!(program_name(&program_with(&pictures, None)), None);
        assert_eq!(program_name(b"MZ"), None);
    }
}
