//! Names that come from another peer (spec §3.5).

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the path is not allowed")]
pub struct BadPath;

/// The longest item path, in bytes.
const MAX_PATH: usize = 1024;

/// Whether `path` keeps the rules of §3.5, on any system.
pub fn check(path: &str) -> Result<(), BadPath> {
    let drive = path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic();
    let bad = path.is_empty()
        || path.len() > MAX_PATH
        || drive
        || path.contains('\\')
        || path.bytes().any(|b| b < 0x20 || b == 0x7F)
        || path.split('/').any(|part| matches!(part, "" | "." | ".."));
    if bad { Err(BadPath) } else { Ok(()) }
}

/// The parts of a checked path as names this and every other common system can
/// hold: a character some system refuses becomes `_`.
pub fn local_parts(path: &str) -> Result<Vec<String>, BadPath> {
    check(path)?;
    Ok(path.split('/').map(local_name).collect())
}

/// Windows reserves these names, with or without an extension.
const RESERVED: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
/// Common filesystems hold 255 bytes; the rest is for " (12)" on a taken name.
const MAX_NAME: usize = 240;

fn local_name(part: &str) -> String {
    let mut name: String = part
        .chars()
        .map(|c| {
            if is_hidden(c) || matches!(c, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if name.len() > MAX_NAME {
        // Keeps a short extension, so the file still opens.
        let extension = name
            .rfind('.')
            .map(|dot| name[dot..].to_owned())
            .filter(|e| e.len() <= 16)
            .unwrap_or_default();
        let mut end = MAX_NAME - extension.len();
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
        name.push_str(&extension);
    }
    let kept = name.trim_end_matches(['.', ' ']).len();
    name.truncate(kept);
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let numbered = |prefix: &str| {
        stem.get(..3)
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
            && stem[3..].chars().count() == 1
            && stem[3..].contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c))
    };
    let reserved = RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem));
    if name.is_empty() || reserved || numbered("COM") || numbered("LPT") {
        name.insert(0, '_');
    }
    name
}

/// `text` from another peer, fit to show: no control or invisible characters,
/// and at most 64 characters.
#[must_use]
pub fn clean_text(text: &str) -> String {
    let visible: String = text.chars().filter(|c| !is_hidden(*c)).collect();
    visible.trim().chars().take(64).collect()
}

/// Control characters, bidirectional overrides and zero-width characters:
/// they can disguise a name.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            u32::from(c),
            0x00AD | 0x061C | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F
                | 0xFEFF | 0xFFF9..=0xFFFB | 0xE0001 | 0xE0020..=0xE007F
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_names_open_on_every_system() {
        for (name, local) in [
            ("photo.jpg", "photo.jpg"),
            ("Invoice?.pdf", "Invoice_.pdf"),
            ("notes.txt:stream", "notes.txt_stream"),
            ("CON.txt", "_CON.txt"),
            ("com1", "_com1"),
            ("command", "command"),
            ("end. ", "end"),
            ("...", "_"),
            ("evil\u{202E}gpj.exe", "evil_gpj.exe"),
        ] {
            assert_eq!(local_parts(name).unwrap(), [local], "{name:?}");
        }
        let long = format!("{}.jpg", "é".repeat(200));
        let local = &local_parts(&long).unwrap()[0];
        assert!(local.len() <= MAX_NAME && local.ends_with(".jpg"));
    }
}
