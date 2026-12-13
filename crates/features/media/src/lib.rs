//! Now Playing (WinRT GlobalSystemMediaTransportControlsSessionManager)
//! + LRCLIB synced lyrics with disk caching + dominant album-art color extraction.

pub mod lrc;
mod winhttp;

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use islandrs_core::color::{extract_dominant_color, Rgb};
use lrc::{active_lyric_pair, load_cached, parse_lrc, save_cached, CachedLyrics, LyricLine};
use serde::Deserialize;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession,
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus, MediaPropertiesChangedEventArgs,
    PlaybackInfoChangedEventArgs,
};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

#[derive(Debug, Clone, Default)]
pub struct MediaSnapshot {
    pub active: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub current_lyric: String,
    pub next_lyric: String,
    pub thumbnail_bgra: Option<(u32, u32, Vec<u8>)>,
    pub thumbnail_version: u64,
    pub ambient_rgb: Option<Rgb>,
}

#[derive(Debug, Clone)]
pub enum MediaCommand {
    PlayPause,
    Next,
    Previous,
    Seek(f64),
    Shutdown,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcLibResponse {
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
}

pub struct MediaService {
    cmd_tx: Sender<MediaCommand>,
    latest: Arc<Mutex<MediaSnapshot>>,
    lyrics: Arc<Mutex<(String, Vec<LyricLine>)>>,
}

impl MediaService {
    pub fn start(cache_dir: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let latest = Arc::new(Mutex::new(MediaSnapshot::default()));
        let lyrics = Arc::new(Mutex::new((String::new(), Vec::new())));

        let latest_w = Arc::clone(&latest);
        let lyrics_w = Arc::clone(&lyrics);
        std::thread::Builder::new()
            .name("islandrs-media".into())
            .spawn(move || {
                run_media_worker(cmd_rx, latest_w, lyrics_w, cache_dir, wake);
            })
            .ok();

        Self {
            cmd_tx,
            latest,
            lyrics,
        }
    }

    pub fn send(&self, cmd: MediaCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn snapshot(&self) -> MediaSnapshot {
        let mut snap = self.latest.lock().map(|g| g.clone()).unwrap_or_default();
        if let Ok(lg) = self.lyrics.lock() {
            if !lg.1.is_empty() {
                let (cur, next) = active_lyric_pair(&lg.1, snap.position_secs);
                snap.current_lyric = cur.to_string();
                snap.next_lyric = next.to_string();
            }
        }
        snap
    }
}

impl Drop for MediaService {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(MediaCommand::Shutdown);
    }
}

fn run_media_worker(
    cmd_rx: Receiver<MediaCommand>,
    latest: Arc<Mutex<MediaSnapshot>>,
    lyrics_state: Arc<Mutex<(String, Vec<LyricLine>)>>,
    cache_dir: PathBuf,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let manager = match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .and_then(|op| op.get())
    {
        Ok(m) => m,
        Err(_) => {
            unsafe { CoUninitialize() };
            return;
        }
    };

    let (ev_tx, ev_rx) = mpsc::channel::<()>();
    let ev_tx_sess = ev_tx.clone();
    let _sess_tok = manager.CurrentSessionChanged(&TypedEventHandler::<
        GlobalSystemMediaTransportControlsSessionManager,
        CurrentSessionChangedEventArgs,
    >::new(move |_, _| {
        let _ = ev_tx_sess.send(());
        Ok(())
    }));

    let mut bound_session: Option<GlobalSystemMediaTransportControlsSession> = None;
    let mut thumb_ver = 0u64;
    let mut last_track_key = String::new();

    let mut refresh = |mgr: &GlobalSystemMediaTransportControlsSessionManager,
                       bound: &mut Option<GlobalSystemMediaTransportControlsSession>| {
        let current = mgr.GetCurrentSession().ok();
        let changed_session = match (&current, &*bound) {
            (Some(a), Some(b)) => a.SourceAppUserModelId().ok() != b.SourceAppUserModelId().ok(),
            (None, None) => false,
            _ => true,
        };
        if changed_session {
            *bound = current.clone();
            if let Some(ref s) = *bound {
                let tx1 = ev_tx.clone();
                let _ = s.MediaPropertiesChanged(&TypedEventHandler::<
                    GlobalSystemMediaTransportControlsSession,
                    MediaPropertiesChangedEventArgs,
                >::new(move |_, _| {
                    let _ = tx1.send(());
                    Ok(())
                }));
                let tx2 = ev_tx.clone();
                let _ = s.PlaybackInfoChanged(&TypedEventHandler::<
                    GlobalSystemMediaTransportControlsSession,
                    PlaybackInfoChangedEventArgs,
                >::new(move |_, _| {
                    let _ = tx2.send(());
                    Ok(())
                }));
            }
        }

        let mut snap = MediaSnapshot::default();
        if let Some(ref s) = *bound {
            snap.active = true;
            if let Ok(pb) = s.GetPlaybackInfo() {
                if let Ok(status) = pb.PlaybackStatus() {
                    snap.playing = status
                        == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
                }
            }
            if let Ok(tl) = s.GetTimelineProperties() {
                if let Ok(pos) = tl.Position() {
                    snap.position_secs = pos.Duration as f64 / 10_000_000.0;
                }
                if let Ok(end) = tl.EndTime() {
                    snap.duration_secs = end.Duration as f64 / 10_000_000.0;
                }
            }
            if let Ok(props_op) = s.TryGetMediaPropertiesAsync() {
                if let Ok(props) = props_op.get() {
                    snap.title = props.Title().map(|h| h.to_string_lossy()).unwrap_or_default();
                    snap.artist = props.Artist().map(|h| h.to_string_lossy()).unwrap_or_default();
                    snap.album = props
                        .AlbumTitle()
                        .map(|h| h.to_string_lossy())
                        .unwrap_or_default();

                    let key = format!("{}::{}", snap.artist, snap.title);
                    if !snap.title.is_empty() && key != last_track_key {
                        last_track_key = key.clone();
                        if let Ok(thumb_ref) = props.Thumbnail() {
                            if let Some((w, h, bgra, dom)) = decode_thumbnail(&thumb_ref) {
                                thumb_ver += 1;
                                snap.thumbnail_version = thumb_ver;
                                snap.thumbnail_bgra = Some((w, h, bgra));
                                snap.ambient_rgb = Some(dom);
                            }
                        }
                        spawn_lyrics_fetch(
                            snap.artist.clone(),
                            snap.title.clone(),
                            cache_dir.clone(),
                            Arc::clone(&lyrics_state),
                            Arc::clone(&wake),
                        );
                    }
                }
            }
        }
        if let Ok(mut g) = latest.lock() {
            if snap.thumbnail_bgra.is_none() && g.active && last_track_key == format!("{}::{}", snap.artist, snap.title) {
                snap.thumbnail_bgra = g.thumbnail_bgra.clone();
                snap.thumbnail_version = g.thumbnail_version;
                snap.ambient_rgb = g.ambient_rgb;
            }
            *g = snap;
        }
        wake();
    };

    refresh(&manager, &mut bound_session);

    loop {
        while let Ok(()) = ev_rx.try_recv() {
            refresh(&manager, &mut bound_session);
        }
        match cmd_rx.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok(MediaCommand::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(MediaCommand::PlayPause) => {
                if let Some(ref s) = bound_session {
                    let _ = s.TryTogglePlayPauseAsync();
                }
            }
            Ok(MediaCommand::Next) => {
                if let Some(ref s) = bound_session {
                    let _ = s.TrySkipNextAsync();
                }
            }
            Ok(MediaCommand::Previous) => {
                if let Some(ref s) = bound_session {
                    let _ = s.TrySkipPreviousAsync();
                }
            }
            Ok(MediaCommand::Seek(secs)) => {
                if let Some(ref s) = bound_session {
                    let _ = s.TryChangePlaybackPositionAsync((secs * 10_000_000.0) as i64);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Only refresh timeline if currently playing; stay completely silent otherwise.
                let is_playing = latest.lock().map(|g| g.playing).unwrap_or(false);
                if is_playing {
                    refresh(&manager, &mut bound_session);
                }
            }
        }
    }

    unsafe {
        CoUninitialize();
    }
}

fn spawn_lyrics_fetch(
    artist: String,
    title: String,
    cache_dir: PathBuf,
    lyrics_state: Arc<Mutex<(String, Vec<LyricLine>)>>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let track_key = format!("{artist}::{title}");
    if let Some(cached) = load_cached(&cache_dir, &artist, &title) {
        if let Ok(mut g) = lyrics_state.lock() {
            *g = (track_key, cached.synced);
        }
        wake();
        return;
    }

    std::thread::Builder::new()
        .name("islandrs-lrclib".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            if let Ok(rt) = rt {
                let res = rt.block_on(async move {
                    let query = format!(
                        "/api/get?artist_name={}&track_name={}",
                        winhttp::url_encode(&artist),
                        winhttp::url_encode(&title)
                    );
                    let raw = winhttp::https_get("lrclib.net", &query)?;
                    let parsed: LrcLibResponse = serde_json::from_str(&raw).ok()?;
                    let synced = parsed
                        .synced_lyrics
                        .as_deref()
                        .map(parse_lrc)
                        .unwrap_or_default();
                    let cached = CachedLyrics {
                        synced: synced.clone(),
                        plain: parsed.plain_lyrics.unwrap_or_default(),
                    };
                    save_cached(&cache_dir, &artist, &title, &cached);
                    Some(synced)
                });
                if let Some(lines) = res {
                    if let Ok(mut g) = lyrics_state.lock() {
                        *g = (track_key, lines);
                    }
                    wake();
                }
            }
        })
        .ok();
}

fn decode_thumbnail(stream_ref: &IRandomAccessStreamReference) -> Option<(u32, u32, Vec<u8>, Rgb)> {
    let stream = stream_ref.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()? as u32;
    if size == 0 || size > 4 * 1024 * 1024 {
        return None;
    }
    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    reader.LoadAsync(size).ok()?.get().ok()?;
    let mut bytes = vec![0u8; size as usize];
    reader.ReadBytes(&mut bytes).ok()?;

    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let mem_stream = wic.CreateStream().ok()?;
        mem_stream.InitializeFromMemory(&bytes).ok()?;
        let decoder = wic
            .CreateDecoderFromStream(&mem_stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(
                &frame,
                64,
                64,
                windows::Win32::Graphics::Imaging::WICBitmapInterpolationModeFant,
            )
            .ok()?;
        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let mut pbgra = vec![0u8; 64 * 64 * 4];
        converter.CopyPixels(std::ptr::null(), 64 * 4, &mut pbgra).ok()?;

        // Convert PBGRA -> RGBA slice temporarily for dominant color extraction
        let mut rgba = vec![0u8; 64 * 64 * 4];
        for i in 0..(64 * 64) {
            rgba[i * 4] = pbgra[i * 4 + 2];
            rgba[i * 4 + 1] = pbgra[i * 4 + 1];
            rgba[i * 4 + 2] = pbgra[i * 4];
            rgba[i * 4 + 3] = pbgra[i * 4 + 3];
        }
        let dom = extract_dominant_color(&rgba, 64, 64);
        Some((64, 64, pbgra, dom))
    }
}
