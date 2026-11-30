//! Windows shortcut files (.lnk, the Shell Link format, [MS-SHLLINK]): the parts a launcher entry
//! needs. Wine writes the target into the LinkInfo structure when an installer calls
//! IShellLink::SetPath; a shortcut made on Windows has it there too, or in the environment
//! variable block. The ID list (the Explorer item path) is skipped: when it is the only path a
//! shortcut has, the shortcut is left out.

use std::path::{Path, PathBuf};

const HEADER_SIZE: usize = 0x4c;
const CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];
const HAS_ID_LIST: u32 = 1 << 0;
const HAS_LINK_INFO: u32 = 1 << 1;
const HAS_NAME: u32 = 1 << 2;
const HAS_RELATIVE_PATH: u32 = 1 << 3;
const HAS_WORKING_DIR: u32 = 1 << 4;
const HAS_ARGUMENTS: u32 = 1 << 5;
const HAS_ICON_LOCATION: u32 = 1 << 6;
const IS_UNICODE: u32 = 1 << 7;
const ENVIRONMENT_BLOCK: u32 = 0xa000_0001;

/// What a shortcut says, as Windows text (paths with `\`).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// the full target path from LinkInfo or the environment block, e.g. `C:\Games\x.exe`
    pub target: Option<String>,
    /// the target relative to the shortcut's folder, e.g. `..\..\x.exe`
    pub relative_path: Option<String>,
    pub working_dir: Option<String>,
    pub arguments: Option<String>,
    /// the description (the "Comment" Explorer shows)
    pub description: Option<String>,
    pub icon_location: Option<String>,
    pub icon_index: i32,
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn u16(&mut self) -> Option<u16> {
        let v = u16_at(self.b, self.pos)?;
        self.pos += 2;
        Some(v)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        let end = self.pos.checked_add(n)?;
        (end <= self.b.len()).then(|| self.pos = end)
    }
    /// A StringData field: a count of characters, then UTF-16LE or bytes in the system's code page
    fn string(&mut self, unicode: bool) -> Option<String> {
        let n = self.u16()? as usize;
        let len = if unicode { n * 2 } else { n };
        let raw = self.b.get(self.pos..self.pos.checked_add(len)?)?;
        self.pos += len;
        Some(if unicode { utf16(raw) } else { ansi(raw) })
    }
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn utf16(raw: &[u8]) -> String {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Code-page text: ASCII is the same in every code page; other bytes are read as UTF-8 where they
/// are, else replaced (the code page the shortcut was made with is not in the file)
fn ansi(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

/// Text up to its NUL from `at`; None when there is no NUL.
fn c_string(b: &[u8], at: usize) -> Option<String> {
    let rest = b.get(at..)?;
    let end = rest.iter().position(|&c| c == 0)?;
    Some(ansi(&rest[..end]))
}

fn c_string16(b: &[u8], at: usize) -> Option<String> {
    let rest = b.get(at..)?;
    let end = rest.as_chunks::<2>().0.iter().position(|c| *c == [0, 0])?;
    Some(utf16(&rest[..end * 2]))
}

/// The target path in a LinkInfo structure: the local base path (its Unicode copy when there is
/// one) and the common path suffix.
fn link_info_target(info: &[u8]) -> Option<String> {
    let header_size = u32_at(info, 4)? as usize;
    let flags = u32_at(info, 8)?;
    if flags & 1 == 0 {
        // a network path only: no local file to run
        return None;
    }
    let base_off = u32_at(info, 16)? as usize;
    let suffix_off = u32_at(info, 24)? as usize;
    let (base, suffix) = if header_size >= 0x24 {
        let bu = u32_at(info, 28)? as usize;
        let su = u32_at(info, 32)? as usize;
        (
            c_string16(info, bu)?,
            c_string16(info, su).unwrap_or_default(),
        )
    } else {
        (
            c_string(info, base_off)?,
            c_string(info, suffix_off).unwrap_or_default(),
        )
    };
    let path = if suffix.is_empty() || base.ends_with('\\') {
        base + &suffix
    } else {
        base + "\\" + &suffix
    };
    (!path.is_empty()).then_some(path)
}

/// Parses a shortcut file's bytes; None when it is not a shortcut.
pub fn parse(b: &[u8]) -> Option<Link> {
    if u32_at(b, 0)? as usize != HEADER_SIZE || b.get(4..20)? != CLSID {
        return None;
    }
    let flags = u32_at(b, 0x14)?;
    let mut link = Link {
        icon_index: u32_at(b, 0x38)? as i32,
        ..Default::default()
    };
    let mut r = Reader {
        b,
        pos: HEADER_SIZE,
    };
    if flags & HAS_ID_LIST != 0 {
        let n = r.u16()? as usize;
        r.skip(n)?;
    }
    if flags & HAS_LINK_INFO != 0 {
        let size = u32_at(b, r.pos)? as usize;
        let info = b.get(r.pos..r.pos.checked_add(size)?)?;
        link.target = link_info_target(info);
        r.skip(size)?;
    }
    let unicode = flags & IS_UNICODE != 0;
    let nonempty = |s: String| (!s.is_empty()).then_some(s);
    if flags & HAS_NAME != 0 {
        link.description = nonempty(r.string(unicode)?);
    }
    if flags & HAS_RELATIVE_PATH != 0 {
        link.relative_path = nonempty(r.string(unicode)?);
    }
    if flags & HAS_WORKING_DIR != 0 {
        link.working_dir = nonempty(r.string(unicode)?);
    }
    if flags & HAS_ARGUMENTS != 0 {
        link.arguments = nonempty(r.string(unicode)?);
    }
    if flags & HAS_ICON_LOCATION != 0 {
        link.icon_location = nonempty(r.string(unicode)?);
    }
    // extra data blocks: the environment variable block names the target when LinkInfo did not
    while let Some(size) = u32_at(b, r.pos) {
        let size = size as usize;
        if size < 8 {
            break;
        }
        let block = b.get(r.pos..r.pos.checked_add(size)?)?;
        if u32_at(block, 4) == Some(ENVIRONMENT_BLOCK) && link.target.is_none() {
            link.target = c_string16(block, 8 + 260)
                .filter(|s| !s.is_empty())
                .or_else(|| c_string(block, 8).filter(|s| !s.is_empty()));
        }
        r.pos += size;
    }
    Some(link)
}

/// A Windows path in the prefix as a path on this PC: `C:\a\b` is `<prefix>/dosdevices/c:/a/b`
/// (`drive_c` when the prefix has no dosdevices yet), each part matched without regard to case
/// as Windows does. None for a path with no drive letter, one with `..` that would leave the
/// drive, or `%VARIABLE%` text.
pub fn to_unix(win: &str, prefix: &Path) -> Option<PathBuf> {
    if win.contains('%') {
        return None;
    }
    let bytes = win.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let letter = (bytes[0] as char).to_ascii_lowercase();
    let mut root = prefix.join("dosdevices").join(format!("{letter}:"));
    if !root.exists() && letter == 'c' {
        root = prefix.join("drive_c");
    }
    join_windows(&root, &win[2..])
}

/// `rel` (with `\` or `/`) under `base`, each part found without regard to case; `..` may not
/// climb above `base`.
pub fn join_windows(base: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    let mut depth = 0usize;
    for part in rel
        .split(['\\', '/'])
        .filter(|p| !p.is_empty() && *p != ".")
    {
        if part == ".." {
            depth = depth.checked_sub(1)?;
            out.pop();
            continue;
        }
        depth += 1;
        out = match_case(&out, part);
    }
    Some(out)
}

/// `dir/part`, or the entry of `dir` that differs from `part` only in case.
fn match_case(dir: &Path, part: &str) -> PathBuf {
    let exact = dir.join(part);
    if exact.exists() {
        return exact;
    }
    let lower = part.to_lowercase();
    std::fs::read_dir(dir)
        .ok()
        .and_then(|rd| {
            rd.flatten()
                .find(|e| e.file_name().to_string_lossy().to_lowercase() == lower)
                .map(|e| e.path())
        })
        .unwrap_or(exact)
}

/// A relative path of a shortcut (`.\x.exe`, `..\Game\x.exe`) from the shortcut's own folder.
pub fn relative_to(lnk: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = lnk.parent()?.to_path_buf();
    for part in rel
        .split(['\\', '/'])
        .filter(|p| !p.is_empty() && *p != ".")
    {
        if part == ".." {
            if !out.pop() {
                return None;
            }
        } else {
            out = match_case(&out, part);
        }
    }
    Some(out)
}

/// The arguments of a Windows command line, split as CommandLineToArgvW splits them: spaces
/// separate, double quotes group, 2n backslashes before a quote are n backslashes and the quote
/// groups, 2n+1 are n backslashes and a literal quote, other backslashes are themselves.
pub fn split_arguments(cmd: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_arg = false;
    let mut quoted = false;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut n = 1;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    n += 1;
                }
                in_arg = true;
                if chars.peek() == Some(&'"') {
                    cur.extend(std::iter::repeat_n('\\', n / 2));
                    if n % 2 == 1 {
                        chars.next();
                        cur.push('"');
                    }
                } else {
                    cur.extend(std::iter::repeat_n('\\', n));
                }
            }
            '"' => {
                in_arg = true;
                // "" inside quotes is a literal quote
                if quoted && chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    quoted = !quoted;
                }
            }
            ' ' | '\t' if !quoted => {
                if in_arg {
                    args.push(std::mem::take(&mut cur));
                    in_arg = false;
                }
            }
            _ => {
                in_arg = true;
                cur.push(c);
            }
        }
    }
    if in_arg {
        args.push(cur);
    }
    args
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn utf16z(s: &str) -> Vec<u8> {
        let mut v: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        v.extend([0, 0]);
        v
    }

    fn string_data(s: &str) -> Vec<u8> {
        let units: Vec<u16> = s.encode_utf16().collect();
        let mut v = (units.len() as u16).to_le_bytes().to_vec();
        v.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        v
    }

    /// A shortcut as Wine's shell32 writes one (IPersistStream_Save): a small ID list, LinkInfo
    /// with the ANSI local base path, then Unicode strings.
    pub fn wine_link(target: &str, workdir: &str, args: &str, desc: &str) -> Vec<u8> {
        let mut flags = HAS_ID_LIST | HAS_LINK_INFO | IS_UNICODE;
        let mut strings = Vec::new();
        if !desc.is_empty() {
            flags |= HAS_NAME;
            strings.extend(string_data(desc));
        }
        if !workdir.is_empty() {
            flags |= HAS_WORKING_DIR;
            strings.extend(string_data(workdir));
        }
        if !args.is_empty() {
            flags |= HAS_ARGUMENTS;
            strings.extend(string_data(args));
        }
        let mut b = vec![0u8; HEADER_SIZE];
        b[0..4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        b[4..20].copy_from_slice(&CLSID);
        b[0x14..0x18].copy_from_slice(&flags.to_le_bytes());
        // an ID list of one opaque item
        b.extend(8u16.to_le_bytes());
        b.extend([6, 0, 0x1f, 0x50, 0xaa, 0xbb, 0, 0]);
        // LinkInfo, header 0x1c: volume ID, local base path, empty suffix
        let volume = [16u8, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0];
        let base_off = 0x1c + volume.len();
        let mut base = target.as_bytes().to_vec();
        base.push(0);
        let suffix_off = base_off + base.len();
        let size = suffix_off + 1;
        let mut info = Vec::new();
        for v in [
            size as u32,
            0x1c,
            1,
            0x1c,
            base_off as u32,
            0,
            suffix_off as u32,
        ] {
            info.extend(v.to_le_bytes());
        }
        info.extend(volume);
        info.extend(base);
        info.push(0);
        b.extend(info);
        b.extend(strings);
        b.extend([0, 0, 0, 0]);
        b
    }

    #[test]
    fn reads_a_wine_shortcut() {
        let b = wine_link(
            "C:\\Program Files\\Game\\game.exe",
            "C:\\Program Files\\Game",
            "-windowed \"C:\\a b\"",
            "Plays the game",
        );
        let l = parse(&b).unwrap();
        assert_eq!(
            l.target.as_deref(),
            Some("C:\\Program Files\\Game\\game.exe")
        );
        assert_eq!(l.working_dir.as_deref(), Some("C:\\Program Files\\Game"));
        assert_eq!(l.arguments.as_deref(), Some("-windowed \"C:\\a b\""));
        assert_eq!(l.description.as_deref(), Some("Plays the game"));
        assert_eq!(l.icon_location, None);
    }

    #[test]
    fn unicode_link_info_and_environment_block() {
        // LinkInfo with the Unicode base path (header 0x24) and a suffix
        let mut info = Vec::new();
        let base = utf16z("C:\\Игры");
        let suffix = utf16z("Мир\\run.exe");
        let base_u = 0x24 + 2;
        let suffix_u = base_u + base.len();
        let size = suffix_u + suffix.len();
        for v in [
            size as u32,
            0x24,
            1,
            0,
            0x24,
            0,
            0x25,
            base_u as u32,
            suffix_u as u32,
        ] {
            info.extend(v.to_le_bytes());
        }
        info.extend([0, 0]); // empty ANSI base and suffix
        info.extend(base);
        info.extend(suffix);
        assert_eq!(
            link_info_target(&info).as_deref(),
            Some("C:\\Игры\\Мир\\run.exe")
        );

        // no LinkInfo: the environment variable block's Unicode target
        let mut b = vec![0u8; HEADER_SIZE];
        b[0..4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        b[4..20].copy_from_slice(&CLSID);
        b[0x14..0x18].copy_from_slice(&IS_UNICODE.to_le_bytes());
        let mut block = vec![0u8; 0x314];
        block[0..4].copy_from_slice(&0x314u32.to_le_bytes());
        block[4..8].copy_from_slice(&ENVIRONMENT_BLOCK.to_le_bytes());
        let t = utf16z("D:\\Tools\\tool.exe");
        block[8 + 260..8 + 260 + t.len()].copy_from_slice(&t);
        b.extend(block);
        b.extend([0, 0, 0, 0]);
        assert_eq!(
            parse(&b).unwrap().target.as_deref(),
            Some("D:\\Tools\\tool.exe")
        );
    }

    #[test]
    fn not_a_shortcut_or_cut_short() {
        assert_eq!(parse(b"MZ\x90\x00"), None);
        let b = wine_link("C:\\x.exe", "", "", "");
        assert_eq!(parse(&b[..HEADER_SIZE + 4]), None);
    }

    #[test]
    fn windows_paths_in_the_prefix() {
        let t = std::env::temp_dir().join(format!("winapp-lnk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(t.join("drive_c/Program Files/Game")).unwrap();
        assert_eq!(
            to_unix("c:\\program files\\GAME\\game.exe", &t),
            Some(t.join("drive_c/Program Files/Game/game.exe"))
        );
        assert_eq!(to_unix("\\\\server\\share\\x.exe", &t), None);
        assert_eq!(to_unix("%ProgramFiles%\\x.exe", &t), None);
        assert_eq!(to_unix("C:\\..\\..\\etc\\passwd", &t), None);
        let lnk = t.join("drive_c/Program Files/Game/menu/Game.lnk");
        assert_eq!(
            relative_to(&lnk, "..\\game.exe"),
            Some(t.join("drive_c/Program Files/Game/game.exe"))
        );
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn command_line_split_as_windows_does() {
        assert_eq!(split_arguments(""), Vec::<String>::new());
        assert_eq!(split_arguments("-a  -b"), ["-a", "-b"]);
        assert_eq!(split_arguments("\"C:\\a b\\c\" x"), ["C:\\a b\\c", "x"]);
        assert_eq!(split_arguments("a\\\\\"b c\""), ["a\\b c"]);
        assert_eq!(split_arguments("a\\\"b"), ["a\"b"]);
        assert_eq!(split_arguments("\"\""), [""]);
        assert_eq!(split_arguments("C:\\dir\\"), ["C:\\dir\\"]);
    }
}
