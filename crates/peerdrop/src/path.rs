//! Names that come from another peer (spec §3.5).

use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the path is not allowed")]
pub struct BadPath;

/// The longest item path, in bytes.
pub(crate) const MAX_PATH: usize = 1024;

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

/// Whether a link at `path` may point at `target` (§11.4): relative, `..` only
/// at the start and fewer of them than folders above it, so it lands inside the
/// item's top folder, and not into the place of partial files. A link at the
/// top has no folder to land in. `..` after a name could climb from wherever a link
/// in the middle leads, so a chain of links would escape.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn link_target(path: &str, target: &str, max_path_bytes: u64) -> bool {
    let drive =
        target.as_bytes().get(1) == Some(&b':') && target.as_bytes()[0].is_ascii_alphabetic();
    let shape = !target.is_empty()
        && target.len() as u64 <= max_path_bytes
        && !drive
        && !target.contains('\\')
        && !target.bytes().any(|b| b < 0x20 || b == 0x7F);
    if !shape {
        return false;
    }
    let parts: Vec<_> = target.split('/').collect();
    let up = parts.iter().take_while(|part| **part == "..").count();
    let names = &parts[up..];
    let above = path.split('/').count() - 1;
    if up >= above || names.iter().any(|part| matches!(*part, "" | "." | "..")) {
        return false;
    }
    // Where it lands, from the destination. Any name counts, wherever it
    // stands.
    let mut whole: Vec<&str> = path.split('/').take(above - up).collect();
    whole.extend(names);
    whole
        .iter()
        .all(|name| fold(name) != fold(crate::folder::PARTIALS))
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
    if name.is_empty() || reserved(&name) {
        name.insert(0, '_');
    }
    name
}

/// Whether Windows reads `name` as a device.
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let numbered = |prefix: &str| {
        stem.get(..3)
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
            && stem[3..].chars().count() == 1
            && stem[3..].contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c))
    };
    RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) || numbered("COM") || numbered("LPT")
}

/// `name`, or "name (2).txt" and so on for a higher `n`.
pub(crate) fn numbered(name: &str, n: usize) -> String {
    if n == 1 {
        return name.to_owned();
    }
    let last = name.rfind('/').map_or(0, |slash| slash + 1);
    let dot = name.rfind('.').filter(|dot| *dot > last);
    let (stem, extension) = name.split_at(dot.unwrap_or(name.len()));
    format!("{stem} ({n}){extension}")
}

/// A name of its own for each of `wished`, which `raw` became. One that travels
/// unchanged keeps its name; the others, and repeated ones, get a number (v2 §6.3).
#[doc(hidden)]
pub fn distinct(raw: &[&str], wished: &[String]) -> Vec<String> {
    let wanted: HashSet<_> = wished.iter().collect();
    let mut order: Vec<_> = (0..raw.len()).collect();
    order.sort_by_key(|&at| wished[at] != raw[at]);
    let mut next = HashMap::new();
    let mut taken = HashSet::new();
    let mut names = wished.to_vec();
    for at in order {
        let n = next.entry(&wished[at]).or_insert(0);
        loop {
            *n += 1;
            let name = numbered(&wished[at], *n);
            if (*n == 1 || !wanted.contains(&name)) && taken.insert(name.clone()) {
                names[at] = name;
                break;
            }
        }
    }
    names
}

/// Two names that some system takes for one have one fold: case and Unicode
/// form do not count. It finds more pairs than any system does, which costs
/// no more than a number in a name.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn fold(name: &str) -> String {
    let nfd = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd();
    // Upper case first: `\u{3c3}` and `\u{3c2}` meet there, as on NTFS.
    let same = nfd.normalize(name).to_uppercase().to_lowercase();
    nfd.normalize(&same).into_owned()
}

/// The longest path other programs here can open, as [`units`], and the
/// longest of a folder.
const MAX_FILE: usize = if cfg!(windows) {
    259
} else if cfg!(target_vendor = "apple") {
    1023
} else {
    4095
};
const MAX_FOLDER: usize = if cfg!(windows) { 247 } else { MAX_FILE };
/// For the slash, and " (9999)" on a taken name. Kept free also for a name
/// that is not taken: otherwise a failure would tell the sender that it is.
const SPARE: usize = 8;

fn units(text: &str) -> usize {
    if cfg!(windows) {
        text.encode_utf16().count()
    } else {
        text.len()
    }
}

/// Makes `parts` fit below the folder `root`, by a shorter file name if that
/// helps. `None` when the folders alone are too long.
#[must_use]
pub fn fit(root: &str, mut parts: Vec<String>, file: bool) -> Option<Vec<String>> {
    // The prefix is ours: other programs get the path without it.
    let root = match root.strip_prefix(r"\\?\UNC\") {
        Some(share) => units(share) + 2,
        None => units(root.strip_prefix(r"\\?\").unwrap_or(root)),
    };
    let name = if file { parts.pop()? } else { String::new() };
    let folders = root + parts.iter().map(|p| units(p) + SPARE).sum::<usize>();
    if folders > MAX_FOLDER {
        return None;
    }
    if file {
        let room = MAX_FILE.checked_sub(folders + SPARE)?;
        parts.push(shortened(name, room, units)?);
    }
    Some(parts)
}

/// `name` cut to `most`, with a short extension kept so the file still opens.
fn shortened(mut name: String, most: usize, units: fn(&str) -> usize) -> Option<String> {
    if units(&name) <= most {
        return Some(name);
    }
    let dot = name.rfind('.').filter(|dot| *dot > 0);
    let extension = dot.map(|dot| name.split_off(dot)).unwrap_or_default();
    let extension = if extension.len() <= 16 {
        extension
    } else {
        String::new()
    };
    let most = most.checked_sub(units(&extension))?;
    while units(&name) > most {
        name.pop();
    }
    if name.is_empty() {
        return None;
    }
    if extension.is_empty() {
        let kept = name.trim_end_matches(['.', ' ']).len();
        name.truncate(kept);
    }
    // What is left of the name may be that of a device, such as `CON.txt`.
    if reserved(&format!("{name}{extension}")) {
        name.pop();
        name.insert(0, '_');
    }
    name.push_str(&extension);
    (!name.is_empty()).then_some(name)
}

/// `text` from another peer, fit to show: no control or invisible characters,
/// and at most 64 characters.
#[must_use]
pub fn clean_text(text: &str) -> String {
    visible(text).trim().chars().take(64).collect()
}

/// `text` without the characters that can disguise it, such as a direction
/// override that shows `exe.pdf` for `fdp.exe`. For a path from another peer
/// that a person reads.
#[must_use]
pub fn visible(text: &str) -> String {
    text.chars().filter(|c| !is_hidden(*c)).collect()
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
    fn a_repeated_path_gets_its_number_in_the_last_part() {
        let paths = ["v1.0/notes", "v1.0/notes", ".env", ".env"].map(String::from);
        let named = distinct(&paths.each_ref().map(String::as_str), &paths);
        assert_eq!(named, ["v1.0/notes", "v1.0/notes (2)", ".env", ".env (2)"]);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_link_target_stays_inside_the_destination() {
        let all = include_str!("../../../docs/protocol/fixtures/metadata-v2.json");
        let all: serde_json::Value = serde_json::from_str(all).unwrap();
        let pair = |case: &serde_json::Value| {
            let case = case.as_array().unwrap();
            (
                case[0].as_str().unwrap().to_owned(),
                case[1].as_str().unwrap().to_owned(),
            )
        };
        for case in all["targets"]["fine"].as_array().unwrap() {
            let (path, target) = pair(case);
            assert!(link_target(&path, &target, 1024), "{path} -> {target}");
        }
        for case in all["targets"]["refused"].as_array().unwrap() {
            let (path, target) = pair(case);
            assert!(!link_target(&path, &target, 1024), "{path} -> {target}");
        }
        for chain in all["chains"].as_array().unwrap() {
            let refused: Vec<_> = chain["refused"].as_array().unwrap().iter().collect();
            for link in chain["links"].as_array().unwrap() {
                let (path, target) = pair(link);
                let fine = !refused.iter().any(|r| r.as_str() == Some(path.as_str()));
                assert_eq!(
                    link_target(&path, &target, 1024),
                    fine,
                    "{path} -> {target}"
                );
            }
        }
    }

    #[test]
    fn a_shown_path_keeps_its_length_and_loses_what_hides() {
        let long = format!("{}/photo\u{202E}gpj.exe", "a".repeat(80));
        assert_eq!(visible(&long), format!("{}/photogpj.exe", "a".repeat(80)));
    }

    #[cfg(windows)]
    #[test]
    fn a_path_fits_where_it_goes() {
        let all = include_str!("../../../docs/protocol/fixtures/paths-v2.json");
        let all: serde_json::Value = serde_json::from_str(all).unwrap();
        let fitted = |case: &serde_json::Value| {
            let [root, path] = ["root", "path"].map(|key| case[key].as_str().unwrap());
            let parts = local_parts(path).unwrap();
            for root in [root.to_owned(), format!(r"\\?\{root}")] {
                if let Some(parts) = fit(&root, parts.clone(), true) {
                    let whole = format!(r"{}\{}", case["root"].as_str().unwrap(), parts.join(r"\"));
                    assert!(units(&whole) <= 259, "{whole}");
                }
            }
            fit(root, parts.clone(), true).is_some_and(|fitted| fitted == parts)
        };
        for case in all["windows_fits"].as_array().unwrap() {
            assert!(fitted(case), "{case}");
        }
        for case in all["windows_too_long"].as_array().unwrap() {
            assert!(!fitted(case), "{case}");
        }
    }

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
        assert_eq!(
            shortened("CONTRACTS.txt".into(), 7, str::len).unwrap(),
            "_CO.txt"
        );
        let long = format!("{}.jpg", "é".repeat(200));
        let local = &local_parts(&long).unwrap()[0];
        assert!(local.len() <= MAX_NAME && local.ends_with(".jpg"));
    }
}
