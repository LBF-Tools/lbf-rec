// SPDX-License-Identifier: MIT
//! WASAPI capture (microphone, or system audio via loopback) straight into a 48 kHz 16-bit stereo WAV file.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::PCWSTR;

pub const RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;

#[derive(Default)]
pub struct Shared {
    pub stop: AtomicBool,
    pub paused: AtomicBool,
    /// Peak of the last packets, 0–1000.
    pub level: AtomicU32,
    /// Frames written so far.
    pub frames: AtomicU64,
}

pub fn wav_header(data_bytes: u32) -> [u8; 44] {
    wav_header_for(RATE, CHANNELS, data_bytes)
}

pub fn wav_header_for(rate: u32, channels: u16, data_bytes: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let block = channels as u32 * 2;
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data_bytes).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * block).to_le_bytes());
    h[32..34].copy_from_slice(&(block as u16).to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

struct Wav {
    f: File,
    bytes: u64,
    last_fix: Instant,
}

impl Wav {
    fn create(p: &Path) -> std::io::Result<Wav> {
        let mut f = File::create(p)?;
        f.write_all(&wav_header(0))?;
        Ok(Wav { f, bytes: 0, last_fix: Instant::now() })
    }
    fn write(&mut self, s: &[i16]) -> std::io::Result<()> {
        let b: Vec<u8> = s.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.f.write_all(&b)?;
        self.bytes += b.len() as u64;
        // Keep the header valid every few seconds so a crash still leaves a playable file.
        if self.last_fix.elapsed() > Duration::from_secs(3) {
            self.fix()?;
        }
        Ok(())
    }
    fn fix(&mut self) -> std::io::Result<()> {
        let n = self.bytes.min(u32::MAX as u64 - 36) as u32;
        self.f.seek(SeekFrom::Start(0))?;
        self.f.write_all(&wav_header(n))?;
        self.f.seek(SeekFrom::End(0))?;
        self.last_fix = Instant::now();
        Ok(())
    }
}

fn peak(s: &[i16]) -> u32 {
    s.iter().map(|v| v.unsigned_abs() as u32).max().unwrap_or(0) * 1000 / 32768
}

/// Records until `shared.stop` is set. Returns the number of frames written.
pub fn record(path: &Path, loopback: bool, device: Option<&str>, shared: &Shared) -> Result<u64, String> {
    let e = |x: windows::core::Error| x.message();
    let mut wav = Wav::create(path).map_err(|x| x.to_string())?;
    // SAFETY: COM objects are used on this thread only; buffers are copied before release.
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(e)?;
        // A chosen device that is gone (unplugged) falls back to the default one.
        let chosen = device.and_then(|id| en.GetDevice(PCWSTR(lbf_win::wide(id).as_ptr())).ok());
        let dev = match chosen {
            Some(d) => d,
            None => en.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole).map_err(e)?,
        };
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).map_err(e)?;
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if loopback {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None).map_err(e)?;
        let cap: IAudioCaptureClient = client.GetService().map_err(e)?;
        client.Start().map_err(e)?;
        let mut active = Duration::ZERO;
        let mut tick = Instant::now();
        let mut written = 0u64;
        let mut buf: Vec<i16> = Vec::new();
        while !shared.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
            let paused = shared.paused.load(Ordering::Relaxed);
            let now = Instant::now();
            if !paused {
                active += now - tick;
            }
            tick = now;
            let mut lvl = 0;
            while cap.GetNextPacketSize().map_err(e)? > 0 {
                let (mut data, mut frames, mut fl) = (std::ptr::null_mut(), 0u32, 0u32);
                cap.GetBuffer(&mut data, &mut frames, &mut fl, None, None).map_err(e)?;
                let n = frames as usize * CHANNELS as usize;
                buf.clear();
                if fl & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    buf.resize(n, 0);
                } else {
                    buf.extend_from_slice(std::slice::from_raw_parts(data as *const i16, n));
                }
                cap.ReleaseBuffer(frames).map_err(e)?;
                lvl = lvl.max(peak(&buf));
                if !paused {
                    wav.write(&buf).map_err(|x| x.to_string())?;
                    written += frames as u64;
                }
            }
            // Loopback delivers nothing while nothing plays: fill the gap with silence so time stays true.
            if loopback && !paused {
                let expected = (active.as_secs_f64() * RATE as f64) as u64;
                if expected > written + RATE as u64 / 5 {
                    let gap = (expected - written) as usize;
                    wav.write(&vec![0i16; gap * CHANNELS as usize]).map_err(|x| x.to_string())?;
                    written += gap as u64;
                }
            }
            shared.level.store(lvl, Ordering::Relaxed);
            shared.frames.store(written, Ordering::Relaxed);
        }
        let _ = client.Stop();
        wav.fix().map_err(|x| x.to_string())?;
        shared.level.store(0, Ordering::Relaxed);
        Ok(written)
    }
}

/// Active input devices (or output devices, whose sound loopback records), as (id, friendly name).
pub fn devices(outputs: bool) -> Vec<(String, String)> {
    let mut out = Vec::new();
    // SAFETY: COM enumeration; the id string is freed after copying.
    unsafe {
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return out };
        let Ok(col) = en.EnumAudioEndpoints(if outputs { eRender } else { eCapture }, DEVICE_STATE_ACTIVE) else { return out };
        for i in 0..col.GetCount().unwrap_or(0) {
            let Ok(d) = col.Item(i) else { continue };
            let Ok(p) = d.GetId() else { continue };
            let id = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            let name = d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).map(|v| v.to_string()).unwrap_or_default();
            out.push((id, name));
        }
    }
    out.sort_by_key(|a| a.1.to_lowercase());
    out
}
