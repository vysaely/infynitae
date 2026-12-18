//! Keyboard-layout-aware query mapping for search inputs.
//!
//! When the user types a Latin app/file/setting name while their keyboard is set to Russian or
//! Ukrainian Cyrillic (e.g. `щыг` for `osu`, `ыеуфь` for `steam`, `вшысщкв` for `discord`),
//! [`cyrillic_to_latin`] maps each Cyrillic letter to the ASCII key at the same physical position
//! on a QWERTY keyboard. [`latin_to_cyrillic`] does the reverse for Cyrillic targets.

fn map_cyrillic_char(c: char) -> Option<char> {
    Some(match c {
        'й' | 'Й' => 'q',
        'ц' | 'Ц' => 'w',
        'у' | 'У' => 'e',
        'к' | 'К' => 'r',
        'е' | 'Е' => 't',
        'н' | 'Н' => 'y',
        'г' | 'Г' => 'u',
        'ш' | 'Ш' => 'i',
        'щ' | 'Щ' => 'o',
        'з' | 'З' => 'p',
        'х' | 'Х' => '[',
        'ъ' | 'Ъ' | 'ї' | 'Ї' => ']',
        'ф' | 'Ф' => 'a',
        'ы' | 'Ы' | 'і' | 'І' => 's',
        'в' | 'В' => 'd',
        'а' | 'А' => 'f',
        'п' | 'П' => 'g',
        'р' | 'Р' => 'h',
        'о' | 'О' => 'j',
        'л' | 'Л' => 'k',
        'д' | 'Д' => 'l',
        'ж' | 'Ж' => ';',
        'э' | 'Э' | 'є' | 'Є' => '\'',
        'я' | 'Я' => 'z',
        'ч' | 'Ч' => 'x',
        'с' | 'С' => 'c',
        'м' | 'М' => 'v',
        'и' | 'И' => 'b',
        'т' | 'Т' => 'n',
        'ь' | 'Ь' => 'm',
        'б' | 'Б' => ',',
        'ю' | 'Ю' => '.',
        'ё' | 'Ё' | 'ґ' | 'Ґ' => '`',
        _ => return None,
    })
}

fn map_latin_char(c: char) -> Option<char> {
    Some(match c.to_ascii_lowercase() {
        'q' => 'й',
        'w' => 'ц',
        'e' => 'у',
        'r' => 'к',
        't' => 'е',
        'y' => 'н',
        'u' => 'г',
        'i' => 'ш',
        'o' => 'щ',
        'p' => 'з',
        '[' => 'х',
        ']' => 'ъ',
        'a' => 'ф',
        's' => 'ы',
        'd' => 'в',
        'f' => 'а',
        'g' => 'п',
        'h' => 'р',
        'j' => 'о',
        'k' => 'л',
        'l' => 'д',
        ';' => 'ж',
        '\'' => 'э',
        'z' => 'я',
        'x' => 'ч',
        'c' => 'с',
        'v' => 'м',
        'b' => 'и',
        'n' => 'т',
        'm' => 'ь',
        ',' => 'б',
        '.' => 'ю',
        '`' => 'ё',
        _ => return None,
    })
}

/// Maps a keysym's character (ASCII or Russian/Ukrainian Cyrillic layout) to its lowercase
/// ASCII Latin key equivalent for Ctrl/Alt/Super shortcuts. Allocates nothing.
pub fn shortcut_latin(ch: char) -> Option<char> {
    if ch.is_ascii() {
        Some(ch.to_ascii_lowercase())
    } else {
        map_cyrillic_char(ch)
    }
}

/// Maps a Russian/Ukrainian Cyrillic string typed on a QWERTY keyboard into the corresponding
/// lowercase ASCII keystrokes. Returns `None` when `s` contains no Cyrillic letters so pure-ASCII
/// searches allocate nothing.
pub fn cyrillic_to_latin(s: &str) -> Option<String> {
    if !s.chars().any(|c| map_cyrillic_char(c).is_some()) {
        return None;
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if let Some(m) = map_cyrillic_char(c) {
            out.push(m);
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// Maps an ASCII QWERTY string into lowercase Russian ЙЦУКЕН letters. Returns `None` when `s`
/// contains no mappable ASCII letters.
pub fn latin_to_cyrillic(s: &str) -> Option<String> {
    if !s.chars().any(|c| map_latin_char(c).is_some()) {
        return None;
    }
    let mut out = String::with_capacity(s.len() * 2);
    for c in s.chars() {
        if let Some(m) = map_latin_char(c) {
            out.push(m);
        } else {
            out.push(c);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_russian_and_ukrainian_qwerty_queries_to_latin() {
        assert_eq!(cyrillic_to_latin("щыг").as_deref(), Some("osu"));
        assert_eq!(cyrillic_to_latin("ЩЫГ").as_deref(), Some("osu"));
        assert_eq!(cyrillic_to_latin("ыеуфь").as_deref(), Some("steam"));
        assert_eq!(cyrillic_to_latin("іеуфь").as_deref(), Some("steam"));
        assert_eq!(cyrillic_to_latin("вшысщкв").as_deref(), Some("discord"));
        assert_eq!(cyrillic_to_latin("ашкуащч").as_deref(), Some("firefox"));
        assert_eq!(cyrillic_to_latin("еудупкфь").as_deref(), Some("telegram"));
        assert_eq!(cyrillic_to_latin("osu"), None);
        assert_eq!(cyrillic_to_latin(""), None);
    }

    #[test]
    fn maps_latin_qwerty_queries_to_russian() {
        assert_eq!(latin_to_cyrillic("ghbdtn").as_deref(), Some("привет"));
        assert_eq!(latin_to_cyrillic("12345"), None);
    }
}
