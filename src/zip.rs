//! Small ZIP reader for uploads: takes every document out of an archive, including all
//! sub folders (and ZIPs inside the ZIP). Only "stored" and "deflate" entries are supported,
//! which is what Windows, macOS, Linux and phones create.

use std::io::Read;
use std::path::{Path, PathBuf};

/// File types the program can read (OCR / text). Everything else in an archive is skipped.
pub const DOC_EXTS: &[&str] = &["pdf", "png", "jpg", "jpeg", "webp", "tif", "tiff", "txt", "md"];

const MAX_ENTRIES: usize = 5000;
const MAX_ENTRY_BYTES: u64 = 300 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_DEPTH: u32 = 3;

pub fn is_zip_name(name: &str) -> bool {
    name.to_lowercase().ends_with(".zip")
}

pub fn is_doc_name(name: &str) -> bool {
    let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    DOC_EXTS.contains(&ext.as_str())
}

/// Result of unpacking: documents written to the target folder, plus what was left out and why.
#[derive(Default, Debug)]
pub struct Unpacked {
    /// (path on disk, path inside the archive)
    pub files: Vec<(PathBuf, String)>,
    pub skipped: Vec<(String, String)>,
    pub total_bytes: u64,
}

fn u16_at(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as u64)
}
fn u32_at(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as u64)
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// Old Windows ZIPs store names in the DOS code page; this covers the German letters.
fn cp437(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x00..=0x7f => b as char,
            0x81 => 'ü',
            0x84 => 'ä',
            0x8e => 'Ä',
            0x94 => 'ö',
            0x99 => 'Ö',
            0x9a => 'Ü',
            0xe1 => 'ß',
            0x82 => 'é',
            0x8a => 'è',
            0x85 => 'à',
            _ => '_',
        })
        .collect()
}

struct Entry {
    name: String,
    method: u64,
    flags: u64,
    crc: u32,
    csize: u64,
    usize: u64,
    offset: u64,
}

fn entries(b: &[u8]) -> Result<Vec<Entry>, String> {
    let bad = || "Die ZIP-Datei ist beschädigt oder unvollständig.".to_string();
    // end of central directory: last 22 bytes + up to 64 KB comment
    let start = b.len().saturating_sub(22 + 65_535);
    let eocd = (start..b.len().saturating_sub(21)).rev().find(|&i| b[i..i + 4] == [0x50, 0x4b, 0x05, 0x06]).ok_or_else(bad)?;
    let mut count = u16_at(b, eocd + 10).ok_or_else(bad)?;
    let mut cd = u32_at(b, eocd + 16).ok_or_else(bad)?;
    // ZIP64 (very large archives or more than 65535 files)
    if (count == 0xffff || cd == 0xffff_ffff) && eocd >= 20 && b[eocd - 20..eocd - 16] == [0x50, 0x4b, 0x06, 0x07] {
        let z = u64_at(b, eocd - 12).ok_or_else(bad)? as usize;
        if b.get(z..z + 4) == Some(&[0x50, 0x4b, 0x06, 0x06][..]) {
            count = u64_at(b, z + 32).ok_or_else(bad)?;
            cd = u64_at(b, z + 48).ok_or_else(bad)?;
        }
    }
    if count as usize > MAX_ENTRIES {
        return Err(format!("Die ZIP-Datei enthält zu viele Dateien (mehr als {MAX_ENTRIES})."));
    }
    let mut out = vec![];
    let mut p = cd as usize;
    for _ in 0..count {
        if b.get(p..p + 4) != Some(&[0x50, 0x4b, 0x01, 0x02][..]) {
            return Err(bad());
        }
        let flags = u16_at(b, p + 8).ok_or_else(bad)?;
        let method = u16_at(b, p + 10).ok_or_else(bad)?;
        let crc = u32_at(b, p + 16).ok_or_else(bad)? as u32;
        let mut csize = u32_at(b, p + 20).ok_or_else(bad)?;
        let mut usize = u32_at(b, p + 24).ok_or_else(bad)?;
        let nlen = u16_at(b, p + 28).ok_or_else(bad)? as usize;
        let xlen = u16_at(b, p + 30).ok_or_else(bad)? as usize;
        let clen = u16_at(b, p + 32).ok_or_else(bad)? as usize;
        let mut offset = u32_at(b, p + 42).ok_or_else(bad)?;
        let raw = b.get(p + 46..p + 46 + nlen).ok_or_else(bad)?;
        let name = if flags & 0x800 != 0 { String::from_utf8_lossy(raw).to_string() } else { std::str::from_utf8(raw).map(|s| s.to_string()).unwrap_or_else(|_| cp437(raw)) };
        // ZIP64 extra field holds the real sizes / offset
        let extra = b.get(p + 46 + nlen..p + 46 + nlen + xlen).ok_or_else(bad)?;
        let mut x = 0;
        while x + 4 <= extra.len() {
            let id = u16_at(extra, x).unwrap_or(0);
            let len = u16_at(extra, x + 2).unwrap_or(0) as usize;
            if id == 1 {
                let mut q = x + 4;
                for v in [&mut usize, &mut csize, &mut offset] {
                    if *v == 0xffff_ffff {
                        if let Some(n) = u64_at(extra, q) {
                            *v = n;
                        }
                        q += 8;
                    }
                }
            }
            x += 4 + len;
        }
        out.push(Entry { name, method, flags, crc, csize, usize, offset });
        p += 46 + nlen + xlen + clen;
    }
    Ok(out)
}

fn read_entry(b: &[u8], e: &Entry) -> Result<Vec<u8>, String> {
    let o = e.offset as usize;
    if b.get(o..o + 4) != Some(&[0x50, 0x4b, 0x03, 0x04][..]) {
        return Err("beschädigt".into());
    }
    let nlen = u16_at(b, o + 26).unwrap_or(0) as usize;
    let xlen = u16_at(b, o + 28).unwrap_or(0) as usize;
    let s = o + 30 + nlen + xlen;
    let data = b.get(s..s.saturating_add(e.csize as usize)).ok_or("unvollständig")?;
    let out = match e.method {
        0 => data.to_vec(),
        8 => {
            let mut v = Vec::with_capacity(e.usize.min(MAX_ENTRY_BYTES) as usize);
            flate2::read::DeflateDecoder::new(data).take(MAX_ENTRY_BYTES + 1).read_to_end(&mut v).map_err(|_| "beschädigt".to_string())?;
            v
        }
        _ => return Err("unbekanntes Packverfahren".into()),
    };
    if out.len() as u64 > MAX_ENTRY_BYTES {
        return Err("zu groß (über 300 MB)".into());
    }
    let mut crc = flate2::Crc::new();
    crc.update(&out);
    if crc.sum() != e.crc {
        return Err("beschädigt (Prüfsumme falsch)".into());
    }
    Ok(out)
}

/// Unpacks every document in `bytes` (all folders, nested ZIPs too) into `dir`.
/// Names are flattened to the file name, so nothing can be written outside `dir`.
pub fn unpack(bytes: &[u8], dir: &Path) -> Result<Unpacked, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut out = Unpacked::default();
    unpack_into(bytes, dir, "", 0, &mut out)?;
    Ok(out)
}

fn unpack_into(bytes: &[u8], dir: &Path, prefix: &str, depth: u32, out: &mut Unpacked) -> Result<(), String> {
    for e in entries(bytes)? {
        let inner = format!("{prefix}{}", e.name.trim_start_matches('/'));
        if e.name.ends_with('/') || e.name.ends_with('\\') {
            continue;
        }
        let parts: Vec<&str> = e.name.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
        let file = parts.last().copied().unwrap_or("").to_string();
        // system clutter from macOS / Windows
        if parts.iter().any(|p| *p == "__MACOSX") || file.starts_with('.') || file.eq_ignore_ascii_case("thumbs.db") || file.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let zip = is_zip_name(&file);
        if !zip && !is_doc_name(&file) {
            out.skipped.push((inner, "Dateityp wird nicht unterstützt".into()));
            continue;
        }
        if e.flags & 1 != 0 {
            out.skipped.push((inner, "verschlüsselt (Passwort-ZIP)".into()));
            continue;
        }
        if out.total_bytes + e.usize > MAX_TOTAL_BYTES {
            out.skipped.push((inner, "Archiv insgesamt zu groß".into()));
            continue;
        }
        let data = match read_entry(bytes, &e) {
            Ok(d) => d,
            Err(why) => {
                out.skipped.push((inner, why));
                continue;
            }
        };
        if zip {
            if depth + 1 >= MAX_DEPTH {
                out.skipped.push((inner, "zu tief verschachteltes Archiv".into()));
            } else if let Err(why) = unpack_into(&data, dir, &format!("{inner}/"), depth + 1, out) {
                out.skipped.push((inner, why));
            }
            continue;
        }
        out.total_bytes += data.len() as u64;
        let safe: String = file.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
        // same file name in two folders: keep both
        let mut target = dir.join(&safe);
        let mut n = 2;
        while target.exists() {
            let p = Path::new(&safe);
            let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let ext = p.extension().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            target = dir.join(format!("{stem} ({n}).{ext}"));
            n += 1;
        }
        std::fs::write(&target, &data).map_err(|e| e.to_string())?;
        out.files.push((target, inner));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a tiny stored (uncompressed) ZIP in memory.
    fn make_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = vec![];
        let mut cd = vec![];
        for (name, data) in files {
            let mut c = flate2::Crc::new();
            c.update(data);
            let off = out.len() as u32;
            let hdr = |sig: &[u8], central: bool| {
                let mut h = sig.to_vec();
                if central {
                    h.extend(20u16.to_le_bytes());
                }
                h.extend(20u16.to_le_bytes());
                h.extend(0x800u16.to_le_bytes());
                h.extend(0u16.to_le_bytes());
                h.extend([0u8; 4]);
                h.extend(c.sum().to_le_bytes());
                h.extend((data.len() as u32).to_le_bytes());
                h.extend((data.len() as u32).to_le_bytes());
                h.extend((name.len() as u16).to_le_bytes());
                h.extend(0u16.to_le_bytes());
                if central {
                    h.extend([0u8; 10]);
                    h.extend(off.to_le_bytes());
                }
                h.extend(name.as_bytes());
                h
            };
            out.extend(hdr(&[0x50, 0x4b, 3, 4], false));
            out.extend(*data);
            cd.extend(hdr(&[0x50, 0x4b, 1, 2], true));
        }
        let cdo = out.len() as u32;
        out.extend(&cd);
        out.extend([0x50, 0x4b, 5, 6, 0, 0, 0, 0]);
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((cd.len() as u32).to_le_bytes());
        out.extend(cdo.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    #[test]
    fn unpacks_folders_nested_and_skips_junk() {
        let inner = make_zip(&[("tief/drin.txt", b"innen")]);
        let z = make_zip(&[
            ("a.pdf", b"%PDF-1.4"),
            ("Ordner/Unter/Rechnung.txt", b"hallo"),
            ("Ordner2/Rechnung.txt", b"anders"),
            ("Ordner/", b""),
            ("__MACOSX/._a.pdf", b"x"),
            ("prog.exe", b"MZ"),
            ("inner.zip", &inner),
            ("../../boese.txt", b"weg"),
        ]);
        let dir = std::env::temp_dir().join(format!("ziptest_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let u = unpack(&z, &dir).unwrap();
        let names: Vec<String> = u.files.iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert_eq!(names, ["a.pdf", "Rechnung.txt", "Rechnung (2).txt", "drin.txt", "boese.txt"]);
        assert!(u.files.iter().all(|(p, _)| p.parent() == Some(dir.as_path())));
        assert_eq!(u.skipped.len(), 1);
        assert_eq!(std::fs::read(dir.join("Rechnung (2).txt")).unwrap(), b"anders");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
