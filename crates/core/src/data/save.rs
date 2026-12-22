//! Сохранение трека в файл с тегами: общее для десктопа и Android.

use crate::api::{Api, Track, STOPPED};
use crate::config::log;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Имя файла или папки, которое Windows точно примет: без запрещённых и управляющих
/// символов, без точки и пробела в конце, не зарезервированное (CON, NUL, COM1…), не длиннее `max`.
pub fn file_name_max(s: &str, max: usize) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || (c as u32) < 0x20 { '_' } else { c })
        .collect();
    if out.chars().count() > max {
        out = out.chars().take(max).collect();
    }
    let out = out.trim_end_matches(['.', ' ']).trim_start().to_string();
    if out.is_empty() {
        return "_".into();
    }
    let stem = out.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        format!("_{out}")
    } else {
        out
    }
}

/// Расширение по первым байтам: mp3, AAC (ADTS), MP4 или FLAC.
pub fn audio_ext(b: &[u8]) -> &'static str {
    match b {
        [b'I', b'D', b'3', ..] => "mp3",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "m4a",
        [b'f', b'L', b'a', b'C', ..] => "flac",
        [0xFF, x, ..] if x & 0xF6 == 0xF0 => "aac",
        _ => "mp3",
    }
}

/// Как называть файл трека.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Naming {
    /// «Исполнитель - Название».
    Plain,
    /// «01 - Исполнитель - Название» по номеру трека в альбоме.
    Numbered,
}

pub fn track_file_stem(t: &Track, naming: Naming) -> String {
    let name = format!("{} - {}", t.artists, t.title);
    match (naming, t.position) {
        (Naming::Numbered, Some(n)) => file_name_max(&format!("{n:02} - {name}"), 120),
        _ => file_name_max(&name, 120),
    }
}

/// Папка списка внутри папки загрузок: альбом ложится в «Исполнитель/Альбом» с номерами треков.
pub fn list_dir(album_artist: Option<&str>, title: &str) -> (std::path::PathBuf, Naming) {
    match album_artist.filter(|a| !a.is_empty()) {
        Some(a) => (std::path::Path::new(&file_name_max(a, 100)).join(file_name_max(title, 100)), Naming::Numbered),
        None => (file_name_max(title, 100).into(), Naming::Plain),
    }
}

/// Трек уже скачан: готовый файл (не `.part`) с ненулевым размером.
pub fn saved_already(dir: &std::path::Path, t: &Track, naming: Naming) -> bool {
    // Загрузки со старым именем через длинное тире второй раз не качаем.
    let old = file_name_max(&format!("{} — {}", t.artists, t.title), 120);
    [track_file_stem(t, naming), old].iter().any(|stem| {
        ["mp3", "m4a", "aac", "flac"]
            .iter()
            .any(|e| std::fs::metadata(dir.join(format!("{stem}.{e}"))).is_ok_and(|m| m.len() > 0))
    })
}

/// Имена (без расширения, в нижнем регистре) уже скачанных непустых аудиофайлов в папке.
pub fn saved_stems(dir: &std::path::Path) -> std::collections::HashSet<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Default::default() };
    rd.flatten()
        .filter_map(|e| {
            let p = e.path();
            let ext = p.extension()?.to_str()?.to_ascii_lowercase();
            if !matches!(ext.as_str(), "mp3" | "m4a" | "aac" | "flac") {
                return None;
            }
            if !e.metadata().is_ok_and(|m| m.len() > 0) {
                return None;
            }
            Some(p.file_stem()?.to_str()?.to_lowercase())
        })
        .collect()
}

/// Есть ли трек среди заранее прочитанных `saved_stems`.
pub fn is_saved_in(stems: &std::collections::HashSet<String>, t: &Track, naming: Naming) -> bool {
    if stems.is_empty() {
        return false;
    }
    stems.contains(&track_file_stem(t, naming).to_lowercase())
        || stems.contains(&file_name_max(&format!("{} — {}", t.artists, t.title), 120).to_lowercase())
}

/// Скачать трек: сначала в `.part`, теги — в mp3 и FLAC, и только после этого переименовать в
/// готовое имя. Обрыв оставит лишь `.part`, который следующая попытка перезапишет.
/// Скачать трек в `dir`. Поднятый `stop` прерывает загрузку, недокачанный файл удаляется.
pub fn save_track(api: &Api, dir: &std::path::Path, t: &Track, naming: Naming, flac: bool, vendor: &str, stop: &AtomicBool) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let stem = track_file_stem(t, naming);
    let part = dir.join(format!("{stem}.part"));
    let mut last = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(2 * attempt));
        }
        let url = || {
            if flac {
                match api.flac_url(&t.id) {
                    Ok(Some(u)) => return Ok(u),
                    Ok(None) => {}
                    Err(e) => log(format!("flac {}: {e}", t.id)),
                }
            }
            // Без «Скачивать в FLAC» файл — mp3, даже если плеер играет lossless.
            api.mp3_url(&t.id, crate::api::QUALITY.load(std::sync::atomic::Ordering::Relaxed)).map(|link| link.url)
        };
        match url().and_then(|u| api.download_to(&u, &part, stop)) {
            Ok(n) if n > 0 => {
                last.clear();
                break;
            }
            Ok(_) => last = "пустой файл".into(),
            Err(e) => last = e,
        }
        if stop.load(Ordering::Relaxed) {
            last = STOPPED.into();
            break;
        }
    }
    if !last.is_empty() {
        let _ = std::fs::remove_file(&part);
        return Err(last);
    }
    let finish = || -> Result<std::path::PathBuf, String> {
        let mut head = [0u8; 16];
        {
            use std::io::Read as _;
            let mut f = std::fs::File::open(&part).map_err(|e| e.to_string())?;
            let n = f.read(&mut head).map_err(|e| e.to_string())?;
            if n < head.len() {
                return Err("файл слишком короткий".into());
            }
        }
        let ext = audio_ext(&head);
        let path = dir.join(format!("{stem}.{ext}"));
        let remux = flac && ext == "m4a";
        let title = if t.version.is_empty() { t.title.clone() } else { format!("{} ({})", t.title, t.version) };
        let cover = if ext == "mp3" || remux { t.cover_url(400).and_then(|u| api.fetch_bytes(&u).ok()) } else { None };
        let tags = super::tags::Tags { title: &title, artist: &t.artists, album: &t.album_title, year: t.year, track: t.position, cover: cover.as_deref() };
        if remux {
            let path = dir.join(format!("{stem}.flac"));
            let tmp = dir.join(format!("{stem}.flac.part"));
            match crate::audio::flac::from_mp4(&part, &tmp, super::tags::flac_blocks(&tags, vendor)) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&part);
                    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
                    return Ok(path);
                }
                // Не разобрали MP4 — сохраним как .m4a, FLAC в нём тоже играется.
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    log(format!("flac {}: {e}", t.id));
                }
            }
        }
        if ext == "mp3" {
            let tag = super::tags::id3(&tags);
            let tagged = dir.join(format!("{stem}.tagged.part"));
            {
                use std::io::{Read as _, Seek as _, Write as _};
                let mut src = std::fs::File::open(&part).map_err(|e| e.to_string())?;
                let mut probe = vec![0u8; 10];
                let _ = src.read(&mut probe);
                let skip = super::tags::existing_id3_len(&probe) as u64;
                src.seek(std::io::SeekFrom::Start(skip)).map_err(|e| e.to_string())?;
                let mut out = std::fs::File::create(&tagged).map_err(|e| e.to_string())?;
                out.write_all(&tag).map_err(|e| e.to_string())?;
                std::io::copy(&mut src, &mut out).map_err(|e| e.to_string())?;
                out.sync_all().map_err(|e| e.to_string())?;
            }
            let _ = std::fs::remove_file(&part);
            std::fs::rename(&tagged, &path).map_err(|e| e.to_string())?;
        } else {
            std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
        }
        Ok(path)
    };
    finish().inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

#[cfg(test)]
#[test]
fn album_goes_to_artist_folder() {
    use std::path::Path;
    assert_eq!(list_dir(Some("AC/DC"), "Back in Black"), (Path::new("AC_DC").join("Back in Black"), Naming::Numbered));
    assert_eq!(list_dir(Some(""), "Мне нравится"), ("Мне нравится".into(), Naming::Plain));
    assert_eq!(list_dir(None, "Плейлист: лучшее"), ("Плейлист_ лучшее".into(), Naming::Plain));
}

#[cfg(test)]
#[test]
fn saved_stems_matches_plain_and_legacy_dash() {
    let dir = std::env::temp_dir().join(format!("yamusic-save-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Perfume - Electro World.mp3"), b"ID3").unwrap();
    std::fs::write(dir.join("Old — Track.flac"), b"fLaC").unwrap();
    std::fs::write(dir.join("Empty - Song.mp3"), b"").unwrap();
    std::fs::write(dir.join("Pending - Song.part"), b"123").unwrap();

    let stems = saved_stems(&dir);
    let mk = |artists: &str, title: &str| {
        crate::api::parse_track(&serde_json::json!({"id": "1", "title": title, "artists": [{"name": artists}]})).unwrap()
    };
    assert!(is_saved_in(&stems, &mk("Perfume", "Electro World"), Naming::Plain));
    assert!(is_saved_in(&stems, &mk("Old", "Track"), Naming::Plain));
    assert!(!is_saved_in(&stems, &mk("Empty", "Song"), Naming::Plain));
    assert!(!is_saved_in(&stems, &mk("Pending", "Song"), Naming::Plain));
    let _ = std::fs::remove_dir_all(&dir);
}
