//! Turns files on this device into items to send.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use crate::path::local_parts;
use crate::send::{Outgoing, Source, SourceReader};
use crate::state::lock;
use crate::wire::{Item, ItemKind, MAX_ITEMS, MAX_TEXT};

/// What to send, and what was left out of it.
#[derive(Default)]
pub struct Paths {
    pub items: Vec<Outgoing>,
    /// Links inside a folder, and names that are not text.
    pub skipped: Vec<PathBuf>,
}

/// Files and folders, with everything inside a folder under its name. An
/// item's id comes from its path, so a retry gives the same ones.
pub fn from_paths(paths: &[PathBuf]) -> io::Result<Paths> {
    collect(paths, portable)
}

/// What an item is called, from its name on this device.
type Naming = fn(&str) -> io::Result<String>;

pub(crate) fn collect(paths: &[PathBuf], naming: Naming) -> io::Result<Paths> {
    let mut found = Paths::default();
    for path in paths {
        // "." and ".." have a name only once resolved.
        let name = path.canonicalize()?;
        let name = name
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| io::Error::other(format!("{} has no name", path.display())))?;
        // Followed here, as the person named it; not inside a folder.
        let meta = std::fs::metadata(path)?;
        walk(path, &naming(name)?, &meta, naming, &mut found)?;
    }
    if found.items.is_empty() {
        return Err(io::Error::other("there is nothing to send"));
    }
    Ok(found)
}

/// A name other systems can hold.
fn portable(name: &str) -> io::Result<String> {
    // A `\` is part of a name on Unix, and a separator to the receiver.
    let parts = local_parts(&name.replace('\\', "_")).map_err(io::Error::other)?;
    Ok(parts.join("_"))
}

fn walk(
    path: &Path,
    name: &str,
    meta: &std::fs::Metadata,
    naming: Naming,
    found: &mut Paths,
) -> io::Result<()> {
    if found.items.len() >= MAX_ITEMS {
        return Err(io::Error::other(format!(
            "more than {MAX_ITEMS} files and folders: send them in parts, or as one archive"
        )));
    }
    if meta.is_file() {
        found.items.push(file(path, name, meta));
        return Ok(());
    }
    if !meta.is_dir() {
        found.skipped.push(path.to_owned());
        return Ok(());
    }
    let mut entries: Vec<_> = std::fs::read_dir(path)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    let before = found.items.len();
    for entry in entries {
        let inside = entry.file_name();
        let meta = std::fs::symlink_metadata(entry.path())?;
        match inside.to_str() {
            Some(inside) if !meta.is_symlink() => {
                let name = format!("{name}/{}", naming(inside)?);
                walk(&entry.path(), &name, &meta, naming, found)?;
            }
            _ => found.skipped.push(entry.path()),
        }
    }
    if found.items.len() == before {
        let item = Item {
            id: id_of(name),
            kind: ItemKind::Dir,
            path: Some(name.to_owned()),
            ..Item::default()
        };
        found.items.push(Outgoing { item, source: None });
    }
    Ok(())
}

fn id_of(name: &str) -> String {
    blake3::hash(name.as_bytes()).to_hex()[..16].to_owned()
}

fn file(path: &Path, name: &str, meta: &std::fs::Metadata) -> Outgoing {
    let modified = meta.modified().ok();
    let modified = modified.and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
    let item = Item {
        id: id_of(name),
        kind: ItemKind::File,
        path: Some(name.to_owned()),
        size: Some(meta.len()),
        modified_ms: modified.map(|d| d.as_millis() as u64),
        ..Item::default()
    };
    let path = path.to_owned();
    let source = Source::new(move || {
        let path = path.clone();
        Box::pin(async move {
            let reader: SourceReader = Box::pin(tokio::fs::File::open(path).await?);
            Ok(reader)
        })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

/// A stream nobody knows the length of, such as standard input. It can be
/// read once, so it can't be sent again.
pub fn from_reader(name: &str, reader: SourceReader) -> io::Result<Outgoing> {
    Ok(once(portable(name)?, reader))
}

pub(crate) fn once(name: String, reader: SourceReader) -> Outgoing {
    let item = Item {
        id: id_of(&name),
        kind: ItemKind::File,
        path: Some(name),
        ..Item::default()
    };
    let reader = Mutex::new(Some(reader));
    let source = Source::new(move || {
        let reader = lock(&reader).take();
        Box::pin(async { reader.ok_or_else(|| io::Error::other("already read")) })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

/// A short text, which travels inside the offer.
pub fn from_text(text: &str) -> io::Result<Outgoing> {
    if text.len() > MAX_TEXT {
        return Err(io::Error::other("a text over 64 KiB: send it as a file"));
    }
    let item = Item {
        id: "text".into(),
        kind: ItemKind::Text,
        text: Some(text.to_owned()),
        mime: Some("text/plain".into()),
        ..Item::default()
    };
    Ok(Outgoing { item, source: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_keeps_its_shape_and_its_ids() {
        let dir = tempfile::tempdir().unwrap();
        let trip = dir.path().join("trip");
        std::fs::create_dir_all(trip.join("day 1")).unwrap();
        std::fs::create_dir_all(trip.join("empty")).unwrap();
        std::fs::write(trip.join("day 1/a.jpg"), "x").unwrap();
        let sent = |found: &Paths| -> Vec<(String, String)> {
            found
                .items
                .iter()
                .map(|o| (o.item.id.clone(), o.item.path.clone().unwrap()))
                .collect()
        };
        let first = sent(&from_paths(std::slice::from_ref(&trip)).unwrap());
        let paths: Vec<_> = first.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(paths, ["trip/day 1/a.jpg", "trip/empty"]);
        std::fs::write(trip.join("another"), "y").unwrap();
        let second = sent(&from_paths(&[trip]).unwrap());
        assert!(first.iter().all(|i| second.contains(i)));
    }
}
