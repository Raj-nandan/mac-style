use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

const ARTWORK_PX: u32 = 96;
const MAX_THUMBNAIL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ArtworkPixels {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub bgra_premultiplied: Arc<Vec<u8>>,
}

impl PartialEq for ArtworkPixels {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for ArtworkPixels {}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaSnapshot {
    pub has_session: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub position_secs: u64,
    pub duration_secs: u64,
    pub artwork: Option<ArtworkPixels>,
}

#[derive(Debug, Clone, Copy)]
pub enum MediaCommand {
    TogglePlayPause,
    Next,
    Previous,
}

/// Polls Windows SMTC media state and decodes album artwork on a background thread
/// so the UI thread never blocks on WinRT async operations or image decoding.
pub struct MediaController {
    snapshot: Arc<Mutex<MediaSnapshot>>,
    tx: Sender<MediaCommand>,
}

impl MediaController {
    pub fn start() -> Self {
        let snapshot = Arc::new(Mutex::new(MediaSnapshot::default()));
        let (tx, rx) = mpsc::channel();
        let shared = Arc::clone(&snapshot);

        thread::spawn(move || run_media_worker(shared, rx));

        Self { snapshot, tx }
    }

    pub fn snapshot(&self) -> MediaSnapshot {
        self.snapshot
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn send(&self, cmd: MediaCommand) {
        let _ = self.tx.send(cmd);
    }
}

struct ArtCache {
    track_key: String,
    next_id: u64,
    artwork: Option<ArtworkPixels>,
}

impl ArtCache {
    fn new() -> Self {
        Self {
            track_key: String::new(),
            next_id: 1,
            artwork: None,
        }
    }
}

fn run_media_worker(shared: Arc<Mutex<MediaSnapshot>>, rx: Receiver<MediaCommand>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let wic: Option<IWICImagingFactory> = unsafe {
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()
    };

    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .ok()
        .and_then(|op| op.get().ok());

    let mut art_cache = ArtCache::new();

    loop {
        if let Some(mgr) = &manager {
            while let Ok(cmd) = rx.try_recv() {
                dispatch_command(mgr, cmd);
            }

            let next_state = read_session_snapshot(mgr, wic.as_ref(), &mut art_cache);
            if let Ok(mut guard) = shared.lock() {
                *guard = next_state;
            }
        }

        match rx.recv_timeout(Duration::from_millis(800)) {
            Ok(cmd) => {
                if let Some(mgr) = &manager {
                    dispatch_command(mgr, cmd);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    unsafe {
        CoUninitialize();
    }
}

fn dispatch_command(mgr: &GlobalSystemMediaTransportControlsSessionManager, cmd: MediaCommand) {
    let Ok(session) = mgr.GetCurrentSession() else {
        return;
    };
    match cmd {
        MediaCommand::TogglePlayPause => {
            if let Ok(op) = session.TryTogglePlayPauseAsync() {
                let _ = op.get();
            }
        }
        MediaCommand::Next => {
            if let Ok(op) = session.TrySkipNextAsync() {
                let _ = op.get();
            }
        }
        MediaCommand::Previous => {
            if let Ok(op) = session.TrySkipPreviousAsync() {
                let _ = op.get();
            }
        }
    }
}

fn read_session_snapshot(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
    wic: Option<&IWICImagingFactory>,
    art_cache: &mut ArtCache,
) -> MediaSnapshot {
    let Ok(session) = mgr.GetCurrentSession() else {
        art_cache.track_key.clear();
        art_cache.artwork = None;
        return MediaSnapshot::default();
    };

    let playing = session
        .GetPlaybackInfo()
        .and_then(|info| info.PlaybackStatus())
        .map(|status| status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
        .unwrap_or(false);

    let props = session
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| op.get().ok());

    let (title, artist) = props
        .as_ref()
        .map(|p| {
            let t = p.Title().map(|s| s.to_string_lossy()).unwrap_or_default();
            let a = p.Artist().map(|s| s.to_string_lossy()).unwrap_or_default();
            (t, a)
        })
        .unwrap_or_default();

    let track_key = format!("{title}\0{artist}");
    if track_key != art_cache.track_key {
        art_cache.track_key = track_key;
        art_cache.artwork = match (props.as_ref(), wic) {
            (Some(p), Some(factory)) => decode_thumbnail(p, factory, &mut art_cache.next_id),
            _ => None,
        };
    }

    let (position_secs, duration_secs) = session
        .GetTimelineProperties()
        .map(|tl| {
            let pos = tl
                .Position()
                .map(|t| (t.Duration.max(0) / 10_000_000) as u64)
                .unwrap_or(0);
            let end = tl
                .EndTime()
                .map(|t| (t.Duration.max(0) / 10_000_000) as u64)
                .unwrap_or(0);
            (pos.min(end.max(pos)), end)
        })
        .unwrap_or((0, 0));

    let has_session = !title.is_empty() || !artist.is_empty() || playing;
    MediaSnapshot {
        has_session,
        playing,
        title,
        artist,
        position_secs,
        duration_secs,
        artwork: if has_session {
            art_cache.artwork.clone()
        } else {
            None
        },
    }
}

fn decode_thumbnail(
    props: &GlobalSystemMediaTransportControlsSessionMediaProperties,
    wic: &IWICImagingFactory,
    next_id: &mut u64,
) -> Option<ArtworkPixels> {
    let thumb_ref = props.Thumbnail().ok()?;
    let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()? as usize;
    if size == 0 || size > MAX_THUMBNAIL_BYTES {
        return None;
    }

    let reader = DataReader::CreateDataReader(&stream).ok()?;
    let loaded = reader.LoadAsync(size as u32).ok()?.get().ok()? as usize;
    if loaded == 0 {
        return None;
    }
    let mut encoded = vec![0u8; loaded];
    reader.ReadBytes(&mut encoded).ok()?;

    unsafe {
        let wic_stream = wic.CreateStream().ok()?;
        wic_stream.InitializeFromMemory(&encoded).ok()?;
        let decoder = wic
            .CreateDecoderFromStream(&wic_stream, ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;

        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(
                &converter,
                ARTWORK_PX,
                ARTWORK_PX,
                WICBitmapInterpolationModeFant,
            )
            .ok()?;

        let stride = ARTWORK_PX * 4;
        let mut pixels = vec![0u8; (stride * ARTWORK_PX) as usize];
        scaler.CopyPixels(ptr::null(), stride, &mut pixels).ok()?;

        apply_rounded_corners_premultiplied(&mut pixels, ARTWORK_PX, ARTWORK_PX, 18.0);

        let id = *next_id;
        *next_id = next_id.wrapping_add(1).max(1);
        Some(ArtworkPixels {
            id,
            width: ARTWORK_PX,
            height: ARTWORK_PX,
            bgra_premultiplied: Arc::new(pixels),
        })
    }
}

fn apply_rounded_corners_premultiplied(pixels: &mut [u8], w: u32, h: u32, radius: f32) {
    let wf = w as f32;
    let hf = h as f32;
    for y in 0..h {
        for x in 0..w {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let cx = if px < radius {
                radius
            } else if px > wf - radius {
                wf - radius
            } else {
                px
            };
            let cy = if py < radius {
                radius
            } else if py > hf - radius {
                hf - radius
            } else {
                py
            };
            let dx = px - cx;
            let dy = py - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > radius - 0.8 {
                let coverage = (radius + 0.5 - dist).clamp(0.0, 1.0);
                let idx = ((y * w + x) * 4) as usize;
                pixels[idx] = ((pixels[idx] as f32) * coverage).round() as u8;
                pixels[idx + 1] = ((pixels[idx + 1] as f32) * coverage).round() as u8;
                pixels[idx + 2] = ((pixels[idx + 2] as f32) * coverage).round() as u8;
                pixels[idx + 3] = ((pixels[idx + 3] as f32) * coverage).round() as u8;
            }
        }
    }
}
