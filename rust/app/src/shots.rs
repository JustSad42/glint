//! Search screenshots by the text in them, using what Screenshot Sorter already read (read-only):
//! `ocr_cache_v2.json` next to its exe maps "name|size|mtime" to the text, and `settings.json` lists
//! the folders it watches.
use crate::{clipvault::one_line, files};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

const IMAGES: &[&str] = &["png", "jpg", "jpeg", "bmp", "gif", "webp", "tif", "tiff", "avif", "jxl", "heic", "heif"];

#[derive(Clone)]
struct Shot {
    path: String,
    mtime: u64,
    size: u64,
    text: String,
    /// lowercase file name + text, what the words are looked for in
    hay: String,
}

/// Screenshot Sorter's folder: where its Explorer menu points (installed or portable), else the installer's default.
fn sorter_dir() -> Option<PathBuf> {
    let from_menu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Classes\Directory\shell\ScreenshotSorter\command")
        .and_then(|k| k.get_value::<String, _>(""))
        .ok()
        .and_then(|c| c.split('"').nth(1).map(PathBuf::from))
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let installed = std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join(r"Programs\Screenshot Sorter"));
    [from_menu, installed].into_iter().flatten().find(|d| d.join("ocr_cache_v2.json").is_file())
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_str(std::fs::read_to_string(p).ok()?.trim_start_matches('\u{feff}')).ok()
}

fn index(sorter: &Path) -> Vec<Shot> {
    let cache: HashMap<String, String> = read_json(&sorter.join("ocr_cache_v2.json")).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    let cfg = read_json(&sorter.join("settings.json")).unwrap_or_default();
    let folders: Vec<&str> = cfg["folders"].as_array().into_iter().flatten().filter_map(|f| f["path"].as_str()).chain(cfg["folder"].as_str()).filter(|p| !p.is_empty()).collect();
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for root in folders {
        for e in walkdir::WalkDir::new(root).into_iter().flatten() {
            let ext = e.path().extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !e.file_type().is_file() || !IMAGES.contains(&ext.as_str()) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            let mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            let name = e.file_name().to_string_lossy();
            // the same key Screenshot Sorter writes
            let Some(text) = cache.get(&format!("{name}|{}|{mtime}", m.len())) else { continue };
            let path = e.path().to_string_lossy().into_owned();
            if seen.insert(path.to_lowercase()) {
                let hay = format!("{name} {text}").to_lowercase();
                out.push(Shot { path, mtime, size: m.len(), text: text.clone(), hay });
            }
        }
    }
    out.sort_by(|a, b| b.mtime.cmp(&a.mtime));
    out
}

/// The part of the text around the first word found.
fn snippet(text: &str, word: &str) -> String {
    let flat = one_line(text, usize::MAX);
    let lower = flat.to_lowercase();
    let at = lower.find(word).map_or(0, |b| lower[..b].chars().count());
    let part: String = flat.chars().skip(at.saturating_sub(30)).take(100).collect();
    if at > 30 { format!("…{part}") } else { part }
}

/// Screenshots containing every word, newest first.
fn matching<'a>(shots: &'a [Shot], q: &str, limit: usize) -> Vec<(&'a Shot, String)> {
    let words: Vec<String> = q.to_lowercase().split_whitespace().map(String::from).collect();
    shots
        .iter()
        .filter(|s| words.iter().all(|w| s.hay.contains(w.as_str())))
        .take(limit)
        .map(|s| (s, snippet(&s.text, words.first().map_or("", String::as_str))))
        .collect()
}

/// Kept for 30 s so that typing doesn't walk the folders at every letter.
static CACHE: Lazy<Mutex<Option<(Instant, Vec<Shot>)>>> = Lazy::new(|| Mutex::new(None));

pub fn search(q: &str, limit: usize) -> Vec<Value> {
    let Some(dir) = sorter_dir() else {
        return vec![json!({"key": "shot:none", "kind": "hint", "title": "Screenshot Sorter wasn't found", "subtitle": "Install it and sort once; Glint then searches the text it read", "glyph": "image"})];
    };
    let mut cache = CACHE.lock();
    if cache.as_ref().is_none_or(|(t, _)| t.elapsed().as_secs() >= 30) {
        *cache = Some((Instant::now(), index(&dir)));
    }
    let Some((_, shots)) = cache.as_ref() else { return vec![] };
    matching(shots, q, limit)
        .into_iter()
        .enumerate()
        .map(|(i, (s, text))| {
            let mut it = files::item_meta(&s.path, false, 5000 - i as i32, Some(s.mtime as u32), Some(s.size));
            let folder = it["subtitle"].as_str().unwrap_or("").to_string();
            it["subtitle"] = json!(if text.is_empty() { folder } else { format!("{text} · {folder}") });
            it["screenshot"] = json!(true);
            it["key"] = json!(format!("ss:{}", s.path.to_lowercase()));
            it
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_text_in_sorted_subfolders() {
        let root = std::env::temp_dir().join(format!("glint-shots-{}", std::process::id()));
        let shots = root.join("shots").join("Receipts");
        std::fs::create_dir_all(&shots).unwrap();
        std::fs::write(shots.join("a.png"), b"abc").unwrap();
        std::fs::write(shots.join("unread.png"), b"abcd").unwrap();
        let mtime = std::fs::metadata(shots.join("a.png")).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let text = format!("{} Your REFUND is\non its way", "x".repeat(80));
        std::fs::write(root.join("ocr_cache_v2.json"), json!({ format!("a.png|3|{mtime}"): text }).to_string()).unwrap();
        let folder = root.join("shots").to_string_lossy().into_owned();
        // the same folder twice must not list a file twice
        std::fs::write(root.join("settings.json"), json!({"folder": folder, "folders": [{"path": folder}]}).to_string()).unwrap();
        let all = index(&root);
        assert_eq!(all.len(), 1);
        let hit = matching(&all, "refund way", 10);
        assert_eq!(hit.len(), 1);
        assert!(hit[0].1.starts_with('…') && hit[0].1.contains("REFUND is on its way"), "{}", hit[0].1);
        assert!(matching(&all, "refund missing", 10).is_empty());
        assert_eq!(matching(&all, "", 10).len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }
}
