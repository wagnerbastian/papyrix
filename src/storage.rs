//! Physical document paths, independent of the sharing settings.

use crate::model::{Document, Library};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path};

const USERS: &str = "_benutzer";

pub fn for_owner(owner: &str, relative: &str) -> String {
    if owner.is_empty() {
        return relative.into();
    }
    // Account lookups ignore ASCII case. Encode everything else that is unsafe
    // in a folder name without collapsing distinct accounts into the same path.
    let owner = owner.to_ascii_lowercase();
    let mut name = String::new();
    for b in owner.bytes() {
        if b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_') {
            name.push(b.into());
        } else {
            name.push_str(&format!("%{b:02x}"));
        }
    }
    if name.len() > 150 {
        name = format!("~{:x}", Sha256::digest(owner.as_bytes()));
    }
    format!("{USERS}/konto-{name}/{relative}")
}

fn without_owner(path: &str) -> &str {
    path.strip_prefix("_benutzer/")
        .and_then(|path| path.split_once('/'))
        .filter(|(account, _)| account.starts_with("konto-"))
        .map_or(path, |(_, relative)| relative)
}

pub fn filing_path(owner: &str, relative: &str) -> String {
    // Reserve the first component for the account folders in the shared archive.
    if owner.is_empty() && relative.split('/').next().is_some_and(|p| p.eq_ignore_ascii_case(USERS)) {
        format!("Gemeinsam/{relative}")
    } else {
        for_owner(owner, relative)
    }
}

pub fn available_path(root: &Path, preferred: String, current: &str) -> String {
    let (parent, name) = preferred.rsplit_once('/').unwrap_or(("", &preferred));
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let mut candidate = preferred.clone();
    let mut n = 2;
    while candidate != current && root.join(&candidate).symlink_metadata().is_ok() {
        let name = if ext.is_empty() { format!("{stem} ({n})") } else { format!("{stem} ({n}).{ext}") };
        candidate = if parent.is_empty() { name } else { format!("{parent}/{name}") };
        n += 1;
    }
    candidate
}

pub fn move_file(root: &Path, from: &str, to: &str) -> io::Result<()> {
    if from == to {
        return Ok(());
    }
    let dest = root.join(to);
    fs::create_dir_all(dest.parent().unwrap())?;
    fs::rename(root.join(from), dest)
}

pub fn remove_empty_dirs(root: &Path, file: &Path) {
    for dir in file.ancestors().skip(1) {
        if dir == root || !dir.starts_with(root) || fs::remove_dir(dir).is_err() {
            break;
        }
    }
}

/// Keep the source in place until the updated catalogue is committed. Linking
/// avoids copying large files where supported, while create_new prevents overwrites.
fn stage_file(root: &Path, from: &str, to: &str) -> io::Result<()> {
    let old = root.join(from);
    let new = root.join(to);
    if !fs::symlink_metadata(&old)?.is_file() {
        return Err(io::Error::other("Keine reguläre Datei"));
    }
    fs::create_dir_all(new.parent().unwrap())?;
    if fs::hard_link(&old, &new).is_ok() {
        return Ok(());
    }
    let mut input = fs::File::open(old)?;
    let mut output = fs::File::create_new(&new)?;
    let result = io::copy(&mut input, &mut output)
        .and_then(|_| output.set_permissions(input.metadata()?.permissions()))
        .and_then(|_| output.sync_all());
    drop(output);
    if result.is_err() {
        let _ = fs::remove_file(new);
    }
    result
}

/// Places existing originals and versions under their current owner's folder.
/// The catalogue and files keep their old paths if saving fails.
pub fn save_library(lib: &mut Library, root: &Path, busy: Option<u64>, force: bool) -> (Result<bool, String>, Vec<String>) {
    fn paths(d: &mut Document) -> impl Iterator<Item = &mut String> {
        std::iter::once(&mut d.file).chain(d.versions.iter_mut().map(|v| &mut v.file))
    }
    let mut moves = HashMap::new();
    let mut errors = Vec::new();
    for doc in lib.documents.iter_mut().chain(&mut lib.trash) {
        if busy == Some(doc.id) {
            continue;
        }
        let owner = doc.owner.clone();
        for file in paths(doc) {
            let preferred = for_owner(&owner, without_owner(file));
            if preferred == *file || file.is_empty() {
                continue;
            }
            if ![file.as_str(), &preferred].iter().all(|p| Path::new(p).components().all(|c| matches!(c, Component::Normal(_)))) {
                errors.push(format!("Ungültiger Ablagepfad: {file}"));
                continue;
            }
            let dest = available_path(root, preferred, file);
            match stage_file(root, file, &dest) {
                Ok(()) => {
                    let old = std::mem::replace(file, dest.clone());
                    moves.insert(dest, old);
                }
                Err(e) => errors.push(format!("Benutzerordner für {file}: {e}")),
            }
        }
    }
    if !force && moves.is_empty() {
        return (Ok(false), errors);
    }
    if let Err(e) = lib.save(root) {
        for doc in lib.documents.iter_mut().chain(&mut lib.trash) {
            for file in paths(doc) {
                if let Some(old) = moves.get(file) {
                    file.clone_from(old);
                }
            }
        }
        for new in moves.keys() {
            let _ = fs::remove_file(root.join(new));
        }
        return (Err(e), errors);
    }
    if !moves.is_empty() {
        let referenced: HashSet<_> = lib.documents.iter().chain(&lib.trash)
            .flat_map(|d| std::iter::once(&d.file).chain(d.versions.iter().map(|v| &v.file)))
            .collect();
        for old in moves.values().filter(|old| !referenced.contains(old)) {
            let old = root.join(old);
            if fs::remove_file(&old).is_ok() {
                remove_empty_dirs(root, &old);
            }
        }
    }
    (Ok(true), errors)
}
