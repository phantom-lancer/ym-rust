//! Коллекция пользователя: лайки, дизлайки, плейлисты и закреплённые элементы.

use reqwest::Method;
use serde_json::{json, Value};
use std::sync::Arc;

use super::target;
use super::client::{now, short, Api};
use super::types::{
    album_card, parse_album, parse_artist, parse_pin, parse_playlist, parse_top_artist, parse_track, playlist_card, playlist_entry_track,
    playlist_remove_index, parse_vibe_room, s, tabs, Artist, Card, Collection, Pin, Playlist, Res, Track, VibeRoom,
};

/// Предел оригинала на размер своего трека: 400 МБ.
pub const UPLOAD_LIMIT: u64 = 400 << 20;

/// Итог загрузки своего трека.
#[derive(Debug, PartialEq, Eq)]
pub enum Upload {
    Sent,
    /// Превышен лимит загруженных треков на аккаунт.
    TooManyFiles,
}

/// «Добавлять треки в конец плейлиста».
pub static ADD_TO_END: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Api {
    /// Обложка «Мне нравится» — это плейлист kind 3.
    pub fn likes_cover(&self, uid: &str) -> Option<String> {
        let v = self.get(&format!("/users/{uid}/playlists/3"), &[]).ok()?;
        v.pointer("/cover/uri").and_then(|u| u.as_str()).map(String::from)
    }

    pub fn collection_likes(&self) -> Res<(u64, Vec<Track>)> {
        let likes = self.get_raw("/landing-blocks/collection/playlist-with-likes?count=8")?;
        let count = likes.pointer("/summary/count").and_then(|c| c.as_u64()).unwrap_or(0);
        let tracks = likes.get("tracks").and_then(|t| t.as_array()).map(|a| a.iter().filter_map(parse_track).collect()).unwrap_or_default();
        Ok((count, tracks))
    }

    /// `count` — сколько плейлистов и альбомов на вкладке.
    pub fn collection(&self, uid: &str, count: u32) -> Res<Collection> {
        let (likes_count, likes_preview) = self.collection_likes()?;
        let top = self.get_raw("/personal/top/artists/month?count=5").unwrap_or_default();
        let pls = self.get_raw(&format!("/landing-blocks/collection/playlists-liked-and-playlists-created?count={count}")).unwrap_or_default();
        let albums = self.get_raw(&format!("/landing-blocks/collection/albums-liked-and-albums-presaved?count={count}")).unwrap_or_default();
        let likes_cover = self.likes_cover(uid);
        let stash = self
            .get_raw("/landing/block/STASH/smart-open-playlist/MISSED_LIKES")
            .ok()
            .map(|v| super::landing::parse_block("SMART_OPEN_PLAYLIST", &v))
            .filter(|b| !b.tracks.is_empty())
            .map(Arc::new);
        Ok(Collection {
            likes_count,
            likes_cover,
            likes_preview,
            top_artists: top.get("artists").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(parse_top_artist).collect()).unwrap_or_default(),
            playlist_tabs: tabs(&pls, "playlist", parse_playlist).into(),
            album_tabs: tabs(&albums, "album", parse_album).into(),
            stash,
            vibe_rooms: self.vibe_rooms().unwrap_or_default().into(),
        })
    }

    /// Комнаты «Моей волны на двоих», где приглашение уже приняли.
    pub fn vibe_rooms(&self) -> Res<Vec<VibeRoom>> {
        let v = self.get_raw("/wave/rooms")?;
        Ok(v.as_array().into_iter().flatten().filter_map(parse_vibe_room).collect())
    }

    /// Создать комнату и вернуть её id: ссылка-приглашение — `music.yandex.ru/multivibe/<id>`.
    pub fn create_vibe_room(&self) -> Res<String> {
        let v = self.send_raw(self.desktop_req(Method::POST, "/wave/rooms"))?;
        s(v.get("id")).ok_or_else(|| "сервер не вернул комнату".into())
    }

    /// Покинуть комнату «Моей волны на двоих».
    pub fn exit_vibe_room(&self, id: &str) -> Res<()> {
        let (status, text) = self.send_text(self.desktop_req(Method::PUT, &format!("/wave/rooms/{id}/exit")))?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {status}: {}", short(&text)))
        }
    }

    /// Вкладки «Смотреть всё» коллекции: playlists-liked-and-playlists-created или albums-liked-and-albums-presaved.
    pub fn collection_tabs(&self, block: &str) -> Res<Vec<(String, Vec<Card>)>> {
        let v = self.get_raw(&format!("/landing-blocks/collection/{block}?count=500"))?;
        Ok(if block.starts_with("albums") {
            tabs(&v, "album", parse_album).into_iter().map(|(t, a)| (t, a.iter().map(album_card).collect())).collect()
        } else {
            tabs(&v, "playlist", parse_playlist).into_iter().map(|(t, p)| (t, p.iter().map(playlist_card).collect())).collect()
        })
    }

    /// Вкладки «Мои плейлисты» самими плейлистами: на телефоне их сортируют по дате и названию.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn collection_playlists(&self) -> Res<Vec<(String, Vec<Playlist>)>> {
        let v = self.get_raw("/landing-blocks/collection/playlists-liked-and-playlists-created?count=500")?;
        Ok(tabs(&v, "playlist", parse_playlist))
    }

    /// Закрепить в боковой панели или открепить: album:ID, artist:ID, playlist:UID:KIND, station:ID.
    pub fn pin(&self, target: &str, pin: bool) -> Res<()> {
        let method = if pin { Method::PUT } else { Method::DELETE };
        let (path, query, body): (&str, Vec<(&str, String)>, Value) = if let Some(st) = target.strip_prefix("station:") {
            ("/pin/wave", vec![("seeds", st.to_string())], json!({ "seeds": [st] }))
        } else {
            match target.split(':').collect::<Vec<_>>().as_slice() {
                ["album", id] => ("/pin/album", vec![("id", id.to_string())], json!({ "id": id })),
                ["artist", id] => ("/pin/artist", vec![("id", id.to_string())], json!({ "id": id })),
                ["playlist", uid, kind] => {
                    ("/pin/playlist", vec![("uid", uid.to_string()), ("kind", kind.to_string())], json!({ "uid": uid, "kind": kind }))
                }
                _ => return Err(format!("нельзя закрепить {target}")),
            }
        };
        let (status, text) = self.send_text(self.desktop_req(method, path).query(&query).json(&body))?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {status}: {}", short(&text)))
        }
    }

    pub fn pins(&self) -> Res<Vec<Pin>> {
        let v = self.get("/pins", &[])?;
        Ok(v.get("pins").and_then(|p| p.as_array()).map(|a| a.iter().filter_map(parse_pin).collect()).unwrap_or_default())
    }

    /// Лайк альбома, плейлиста или исполнителя: `kind` — albums, playlists или artists.
    pub fn like_entity(&self, uid: &str, kind: &str, id: &str, remove: bool) -> Res<()> {
        let action = if remove { "remove" } else { "add-multiple" };
        let field = match kind {
            "albums" => "album-ids",
            "playlists" => "playlist-ids",
            _ => "artist-ids",
        };
        self.send(self.req(Method::POST, &format!("/users/{uid}/likes/{kind}/{action}")).form(&[(field, id)]))
            .map(|_| ())
    }

    /// Понравившиеся исполнители, как на странице «Исполнители» коллекции.
    pub fn liked_artists(&self, uid: &str) -> Res<Vec<Artist>> {
        let mut out = Vec::new();
        for page in 0..10 {
            let v = self.get_raw(&format!("/users/{uid}/likes/artists/page?page={page}&pageSize=100"))?;
            let batch: Vec<Artist> = v.get("artists").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(parse_artist).collect()).unwrap_or_default();
            let n = batch.len();
            out.extend(batch);
            if n < 100 {
                break;
            }
        }
        Ok(out)
    }

    /// Добавленные подкасты и книги (`likes/albums/page` с `metaType=podcast`), как у страницы оригинала.
    pub fn liked_nonmusic(&self, uid: &str) -> Res<Vec<Card>> {
        let mut out = Vec::new();
        for page in 0..10 {
            let v = self.get_raw(&format!("/users/{uid}/likes/albums/page?rich=true&page={page}&pageSize=100&metaType=podcast"))?;
            let batch: Vec<Card> = v
                .get("albums")
                .and_then(|a| a.as_array())
                .map(|a| a.iter().filter_map(|x| parse_album(x.get("album")?)).map(|a| album_card(&a)).collect())
                .unwrap_or_default();
            let n = batch.len();
            out.extend(batch);
            if n < 100 {
                break;
            }
        }
        Ok(out)
    }

    /// Понравившиеся плейлисты как цели: playlist:UID:KIND.
    pub fn liked_playlist_keys(&self, uid: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/likes/playlists"), &[])?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        let p = x.get("playlist")?;
                        Some(target::playlist(s(p.get("uid")).or_else(|| s(p.pointer("/owner/uid")))?, s(p.get("kind"))?))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    pub fn liked_album_ids(&self, uid: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/likes/albums"), &[])?;
        Ok(v.as_array().map(|a| a.iter().filter_map(|x| s(x.get("id"))).collect()).unwrap_or_default())
    }

    pub fn liked_ids(&self, uid: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/likes/tracks"), &[])?;
        Ok(v.pointer("/library/tracks")
            .and_then(|t| t.as_array())
            .map(|a| a.iter().filter_map(|x| s(x.get("id"))).collect())
            .unwrap_or_default())
    }

    pub fn liked_tracks(&self, uid: &str) -> Res<Vec<Track>> {
        let ids = self.liked_ids(uid)?;
        let mut tracks = self.tracks(&ids)?;
        let pos: std::collections::HashMap<&str, usize> = ids.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
        tracks.sort_by_key(|t| pos.get(t.id.as_str()).copied().unwrap_or(usize::MAX));
        Ok(tracks)
    }

    pub fn like(&self, uid: &str, track_full_id: &str, remove: bool) -> Res<()> {
        let action = if remove { "remove" } else { "add-multiple" };
        self.send(self.req(Method::POST, &format!("/users/{uid}/likes/tracks/{action}")).form(&[("track-ids", track_full_id)]))
            .map(|_| ())
    }

    pub fn dislike(&self, uid: &str, track_full_id: &str, remove: bool) -> Res<()> {
        let action = if remove { "remove" } else { "add-multiple" };
        self.send(
            self.req(Method::POST, &format!("/users/{uid}/dislikes/tracks/{action}"))
                .form(&[("track-ids", track_full_id)]),
        )
        .map(|v| crate::config::log(format!("dislike {action} {track_full_id}: {v}")))
    }

    pub fn dislike_artist(&self, uid: &str, id: &str, remove: bool) -> Res<()> {
        let action = if remove { "remove" } else { "add-multiple" };
        self.send(self.req(Method::POST, &format!("/users/{uid}/dislikes/artists/{action}")).form(&[("artist-ids", id)]))
            .map(|_| ())
    }

    /// Исполнители с дизлайком, новые сверху.
    pub fn disliked_artists(&self, uid: &str) -> Res<Vec<Artist>> {
        let v = self.get(&format!("/users/{uid}/dislikes/artists"), &[("with-timestamps", "false")])?;
        Ok(v.as_array()
            .map(|a| a.iter().filter_map(|x| parse_artist(x.get("artist").unwrap_or(x))).collect())
            .unwrap_or_default())
    }

    pub fn disliked_ids(&self, uid: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/dislikes/tracks"), &[])?;
        Ok(v.pointer("/library/tracks")
            .and_then(|t| t.as_array())
            .map(|a| a.iter().filter_map(|x| s(x.get("id"))).collect())
            .unwrap_or_default())
    }

    pub fn playlist(&self, uid: &str, kind: &str) -> Res<(Playlist, Vec<Track>)> {
        let v = self.get(&format!("/users/{uid}/playlists/{kind}"), &[])?;
        let pl = parse_playlist(&v).ok_or("нет данных о плейлисте")?;
        let items = v.get("tracks").and_then(|t| t.as_array()).cloned().unwrap_or_default();
        let revision = v.get("revision").and_then(Value::as_u64);
        let mut tracks: Vec<Track> = items
            .iter()
            .enumerate()
            .filter_map(|(index, i)| Some(playlist_entry_track(i, parse_track(i.get("track")?)?, revision, index)))
            .collect();
        if tracks.is_empty() && !items.is_empty() {
            let ids: Vec<String> = items.iter().filter_map(|i| s(i.get("id"))).collect();
            let found: std::collections::HashMap<_, _> = self.tracks(&ids)?.into_iter().map(|t| (t.id.clone(), t)).collect();
            tracks = items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    let track = found.get(&s(item.get("id"))?)?;
                    Some(playlist_entry_track(item, track.clone(), revision, index))
                })
                .collect();
        }
        Ok((pl, tracks))
    }

    pub fn playlists(&self, uid: &str) -> Res<Vec<Playlist>> {
        let v = self.get(&format!("/users/{uid}/playlists/list"), &[])?;
        Ok(v.as_array().map(|a| a.iter().filter_map(parse_playlist).collect()).unwrap_or_default())
    }

    /// Какие из плейлистов `kinds` уже содержат трек: так оригинал ставит галочки в меню.
    pub fn playlists_with_track(&self, uid: &str, kinds: &[String], track_id: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/playlists"), &[("kinds", kinds.join(",").as_str()), ("rich-tracks", "false")])?;
        let has = |p: &&Value| {
            p.get("tracks").and_then(Value::as_array).is_some_and(|ts| ts.iter().any(|t| s(t.get("id")).as_deref() == Some(track_id)))
        };
        Ok(v.as_array().map(|a| a.iter().filter(has).filter_map(|p| s(p.get("kind"))).collect()).unwrap_or_default())
    }

    pub fn create_playlist(&self, uid: &str, title: &str) -> Res<Playlist> {
        let v = self.send(
            self.req(Method::POST, &format!("/users/{uid}/playlists/create"))
                .form(&[("title", title), ("visibility", "private")]),
        )?;
        parse_playlist(&v).ok_or_else(|| "Яндекс не вернул новый плейлист".into())
    }

    /// Добавляет треки в начало плейлиста или в конец (`ADD_TO_END`) одним запросом.
    pub fn add_to_playlist(&self, uid: &str, kind: &str, tracks: &[Track]) -> Res<()> {
        let v = self.get(&format!("/users/{uid}/playlists/{kind}"), &[])?;
        let revision = v.get("revision").and_then(|r| r.as_u64()).unwrap_or(1).to_string();
        let items: Vec<_> = tracks
            .iter()
            .map(|t| {
                let mut item = json!({ "id": t.id });
                if let Some(a) = &t.album_id {
                    item["albumId"] = json!(a);
                }
                item
            })
            .collect();
        let at = if ADD_TO_END.load(std::sync::atomic::Ordering::Relaxed) {
            v.get("trackCount").and_then(|n| n.as_u64()).unwrap_or(0)
        } else {
            0
        };
        let diff = json!([{ "op": "insert", "at": at, "tracks": items }]).to_string();
        self.send(
            self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/change-relative"))
                .form(&[("kind", kind), ("revision", revision.as_str()), ("diff", diff.as_str())]),
        )
        .map(|_| ())
    }

    /// Индекс и ревизия должны относиться к одному снимку плейлиста.
    pub fn remove_from_playlist(&self, uid: &str, kind: &str, t: &Track) -> Res<()> {
        let v = self.get(&format!("/users/{uid}/playlists/{kind}"), &[])?;
        let revision = v.get("revision").and_then(Value::as_u64).ok_or("нет ревизии плейлиста")?.to_string();
        let at = playlist_remove_index(&v, t)?;
        let mut item = json!({ "id": t.id });
        if let Some(a) = s(v.pointer(&format!("/tracks/{at}/albumId"))).or_else(|| t.album_id.clone()) {
            item["albumId"] = json!(a);
        }
        let diff = json!([{ "op": "delete", "from": at, "to": at + 1, "tracks": [item] }]).to_string();
        self.send(
            self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/change-relative"))
                .form(&[("kind", kind), ("revision", revision.as_str()), ("diff", diff.as_str())]),
        )
        .map(|_| ())
    }

    /// Название (`name`) или описание (`description`) плейлиста.
    pub fn set_playlist_field(&self, uid: &str, kind: &str, field: &str, value: &str) -> Res<()> {
        // В строке запроса описание длиннее ~800 букв сервер отбивает с 431, в форме длина не ограничена.
        self.send(self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/{field}")).form(&[("value", value)]))
            .map(|_| ())
    }

    /// Переключить видимость плейлиста (`private`/`public`); для «Мне нравится» меняется настройка аккаунта.
    pub fn set_playlist_visibility(&self, uid: &str, kind: &str, private: bool) -> Res<()> {
        let value = if private { "private" } else { "public" };
        if kind == "3" {
            return self.set_account_setting("userMusicVisibility", value);
        }
        self.send(self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/visibility")).form(&[("value", value)]))
            .map(|_| ())
    }

    pub fn delete_playlist(&self, uid: &str, kind: &str) -> Res<()> {
        self.send(self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/delete"))).map(|_| ())
    }

    /// Загружает обложку (поле формы `image`), возвращает адрес новой.
    pub fn upload_playlist_cover(&self, uid: &str, kind: &str, file: &str, bytes: Vec<u8>) -> Res<String> {
        let boundary = format!("----yml{:x}", now().as_nanos());
        let mime = if file.to_lowercase().ends_with(".png") { "image/png" } else { "image/jpeg" };
        let name = file.rsplit(['\\', '/']).next().unwrap_or("cover.jpg").replace('"', "");
        let mut body =
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n")
                .into_bytes();
        body.extend(bytes);
        body.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
        let v = self.send(
            self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/cover/upload"))
                .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
                .body(body),
        )?;
        Ok(v.pointer("/cover/uri").and_then(|u| u.as_str()).unwrap_or("").to_string())
    }

    /// Загружает свой трек в плейлист: адрес выдаёт `loader/upload-url`, файл уходит туда формой `file`.
    pub fn upload_track(&self, uid: &str, kind: &str, path: &std::path::Path) -> Res<Upload> {
        use std::io::{Cursor, Read};
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("track").replace('"', "");
        let playlist = format!("{uid}:{kind}");
        let v = self.send_raw(self.desktop_req(Method::POST, "/loader/upload-url").query(&[("uid", uid), ("playlist-id", &playlist), ("path", &name)]))?;
        if v.as_str() == Some("TOO_MANY_FILES") || v.get("result").and_then(Value::as_str) == Some("TOO_MANY_FILES") {
            return Ok(Upload::TooManyFiles);
        }
        let target = v.get("post-target").and_then(Value::as_str).ok_or_else(|| format!("нет адреса загрузки: {}", short(&v.to_string())))?;
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        let boundary = format!("----yml{:x}", now().as_nanos());
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: {}\r\n\r\n",
            audio_mime(&name)
        );
        let tail = format!("\r\n--{boundary}--\r\n");
        let size = head.len() as u64 + len + tail.len() as u64;
        let body = Cursor::new(head.into_bytes()).chain(file).chain(Cursor::new(tail.into_bytes()));
        // Заголовки API адресу загрузки не нужны, как и у оригинала.
        let rb = self
            .http
            .post(target)
            .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
            .timeout(std::time::Duration::from_secs(3600))
            .body(reqwest::blocking::Body::sized(body, size));
        let (status, text) = self.send_text(rb)?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: {}", short(&text)));
        }
        Ok(Upload::Sent)
    }
}

/// MIME по расширению: браузер оригинала шлёт тип файла.
fn audio_mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "m4a" | "mp4" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "opus" => "audio/ogg",
        "wma" => "audio/x-ms-wma",
        _ => "application/octet-stream",
    }
}
