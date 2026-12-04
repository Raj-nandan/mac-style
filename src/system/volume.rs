use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

const POLL_INTERVAL: Duration = Duration::from_millis(120);
const OVERLAY_DURATION: Duration = Duration::from_millis(1_500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeOverlay {
    pub percent: u8,
    pub muted: bool,
}

/// Polls the Windows default playback endpoint volume & mute state and surfaces a
/// temporary collapsed notch overlay whenever the user adjusts system volume.
pub struct VolumeMonitor {
    endpoint: Option<IAudioEndpointVolume>,
    last_poll_at: Instant,
    last_percent: Option<u8>,
    last_muted: Option<bool>,
    overlay_until: Option<Instant>,
}

impl VolumeMonitor {
    pub fn new(now: Instant) -> Self {
        let endpoint = init_endpoint();
        let (initial_pct, initial_mute) = endpoint
            .as_ref()
            .and_then(read_volume)
            .map(|(p, m)| (Some(p), Some(m)))
            .unwrap_or((None, None));

        Self {
            endpoint,
            last_poll_at: now,
            last_percent: initial_pct,
            last_muted: initial_mute,
            overlay_until: None,
        }
    }

    pub fn poll(&mut self, now: Instant) -> Option<VolumeOverlay> {
        if now.saturating_duration_since(self.last_poll_at) >= POLL_INTERVAL {
            self.last_poll_at = now;
            if self.endpoint.is_none() {
                self.endpoint = init_endpoint();
            }
            if let Some(ep) = &self.endpoint {
                if let Some((pct, muted)) = read_volume(ep) {
                    let changed = match (self.last_percent, self.last_muted) {
                        (Some(p), Some(m)) => p != pct || m != muted,
                        _ => false,
                    };
                    self.last_percent = Some(pct);
                    self.last_muted = Some(muted);
                    if changed {
                        self.overlay_until = Some(now + OVERLAY_DURATION);
                    }
                } else {
                    // Default device may have changed; re-acquire next poll.
                    self.endpoint = None;
                }
            }
        }

        if let Some(until) = self.overlay_until {
            if now < until {
                if let (Some(percent), Some(muted)) = (self.last_percent, self.last_muted) {
                    return Some(VolumeOverlay { percent, muted });
                }
            } else {
                self.overlay_until = None;
            }
        }
        None
    }

    pub fn current_label(&self) -> String {
        match (self.last_percent, self.last_muted) {
            (_, Some(true)) => "Mute".to_string(),
            (Some(pct), _) => format!("{pct}%"),
            (None, _) => "--".to_string(),
        }
    }

    pub fn toggle_mute(&mut self) {
        if self.endpoint.is_none() {
            self.endpoint = init_endpoint();
        }
        if let Some(ep) = &self.endpoint {
            unsafe {
                let currently_muted = ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                let _ = ep.SetMute(!currently_muted, std::ptr::null());
                if let Some((pct, muted)) = read_volume(ep) {
                    self.last_percent = Some(pct);
                    self.last_muted = Some(muted);
                }
            }
        }
    }

    pub fn adjust_volume(&mut self, delta_percent: i32) {
        if self.endpoint.is_none() {
            self.endpoint = init_endpoint();
        }
        if let Some(ep) = &self.endpoint {
            unsafe {
                if let Ok(cur) = ep.GetMasterVolumeLevelScalar() {
                    let next = (cur + delta_percent as f32 / 100.0).clamp(0.0, 1.0);
                    let _ = ep.SetMasterVolumeLevelScalar(next, std::ptr::null());
                    if next > 0.0 {
                        let _ = ep.SetMute(false, std::ptr::null());
                    }
                    if let Some((pct, muted)) = read_volume(ep) {
                        self.last_percent = Some(pct);
                        self.last_muted = Some(muted);
                    }
                }
            }
        }
    }
}

fn init_endpoint() -> Option<IAudioEndpointVolume> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .ok()?;
        device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()
    }
}

fn read_volume(ep: &IAudioEndpointVolume) -> Option<(u8, bool)> {
    unsafe {
        let scalar = ep.GetMasterVolumeLevelScalar().ok()?;
        let muted = ep.GetMute().ok()?.as_bool();
        let pct = (scalar.clamp(0.0, 1.0) * 100.0).round() as u8;
        Some((pct, muted))
    }
}
