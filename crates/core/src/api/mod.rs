//! Неофициальный API Яндекс Музыки.

pub mod auth;
pub mod catalog;
pub mod client;
pub mod collection;
pub mod history;
pub mod landing;
pub mod links;
pub mod target;
pub mod types;
pub mod wave;
pub mod ynison;

pub mod landing_classic;

pub use catalog::genre_names;
pub use client::{iso_now, set_lang, Api, StreamUrl, CLASSIC, QUALITY, STOPPED};
pub use collection::{Upload, ADD_TO_END, UPLOAD_LIMIT};
pub use types::{
    album_card, album_kind_word, artist_card, pic, pic_wide, playlist_card, Account, Album, AlbumAbout, Artist, ArtistFull, Batch, Card, Collection,
    Lyrics, Mood, Named, Pin, Playlist, RadioStation, Res, Search, SearchHistoryEntry, SearchLanding, SyncLine, Track, TrackInfo, VibeRoom, WaveSession, WaveSettingGroup, WheelItem,
    WAVE,
};
pub use wave::{allow_explicit, session_event, wave_key, ALLOW_EXPLICIT, LESS_AI};

pub(crate) use types::parse_artist;

pub use types::parse_track;
