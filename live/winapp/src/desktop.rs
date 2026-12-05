//! Names and Exec arguments of desktop entries; Files (live/files, "Add to apps") builds this
//! file too, so both write entries every launcher reads the same.

/// The entry id for a shortcut name: letters and digits in lower case, the rest as single dashes.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    let s = s.trim_matches('-');
    if s.is_empty() {
        "app".into()
    } else {
        s.into()
    }
}

/// One Exec argument: as it is when it has only plain characters, else in double quotes. None
/// when it has a character that a launcher running Exec through a shell (the edge) and one
/// following the desktop entry rules (GLib) would read differently: `"`, `` ` ``, `$`, `\` or a
/// control character. `%` is doubled: a single one starts a field code.
pub fn exec_arg(a: &str) -> Option<String> {
    if a.chars()
        .any(|c| c.is_control() || matches!(c, '"' | '`' | '$' | '\\'))
    {
        return None;
    }
    let a = a.replace('%', "%%");
    let plain = !a.is_empty()
        && a.chars()
            .all(|c| c.is_alphanumeric() || "_-./:=+,@%".contains(c));
    Some(if plain { a } else { format!("\"{a}\"") })
}
