// SPDX-License-Identifier: MIT
//! WASAPI capture (microphone, or system audio via loopback) straight into a 48 kHz 16-bit stereo WAV file.
//!
//! One thread takes the sound from the device, another one writes it: a slow drive must not make the device drop sound.

use lbf_i18n::tr;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_NOT_FOUND};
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
    /// Frames recorded so far.
    pub frames: AtomicU64,
}

/// What came of a recording. With `trouble` it ended by itself; `frames` are in the file all the same.
pub struct Done {
    pub frames: u64,
    pub trouble: Option<String>,
}

/// In the place of the sizes above 4 GB while a recording runs: the file goes on behind what its header says.
pub const NOT_FINISHED: &[u8; 28] = b"LBF Rec: not finished yet   ";

/// The header of a 16-bit WAV file. `room` (28 bytes that nobody reads) keeps space for the sizes of a file that may grow
/// above 4 GB, which then becomes an RF64 file (EBU Tech 3306).
pub fn wav_header(rate: u32, channels: u16, data_bytes: u64, room: Option<&[u8; 28]>) -> Vec<u8> {
    let big = data_bytes + 72 > u32::MAX as u64;
    let block = channels as u32 * 2;
    let head = if big || room.is_some() { 80 } else { 44 };
    let riff = head - 8 + data_bytes;
    let small = |n: u64| if big { u32::MAX } else { n as u32 }.to_le_bytes();
    let mut h = Vec::with_capacity(80);
    h.extend(if big { b"RF64" } else { b"RIFF" });
    h.extend(small(riff));
    h.extend(b"WAVE");
    if big {
        h.extend(b"ds64");
        h.extend(28u32.to_le_bytes());
        h.extend(riff.to_le_bytes());
        h.extend(data_bytes.to_le_bytes());
        h.extend(if room == Some(NOT_FINISHED) { u64::MAX } else { data_bytes / block as u64 }.to_le_bytes());
        h.extend(0u32.to_le_bytes());
    } else if let Some(r) = room {
        h.extend(b"JUNK");
        h.extend(28u32.to_le_bytes());
        h.extend(r);
    }
    h.extend(b"fmt ");
    h.extend(16u32.to_le_bytes());
    h.extend(1u16.to_le_bytes());
    h.extend(channels.to_le_bytes());
    h.extend(rate.to_le_bytes());
    h.extend(rate.wrapping_mul(block).to_le_bytes());
    h.extend((block as u16).to_le_bytes());
    h.extend(16u16.to_le_bytes());
    h.extend(b"data");
    h.extend(small(data_bytes));
    h
}

pub fn marks_file(wav: &Path) -> PathBuf {
    wav.with_extension("markers.txt")
}

/// Creates `<stem>.wav` in `dir`, or `<stem> (2).wav` … when the name is taken: an earlier recording is never replaced.
pub fn new_file(dir: &Path, stem: &str) -> std::io::Result<(PathBuf, File)> {
    for n in 1..1000 {
        let p = dir.join(if n == 1 { format!("{stem}.wav") } else { format!("{stem} ({n}).wav") });
        if marks_file(&p).exists() {
            continue;
        }
        // Others may read it (1 = FILE_SHARE_READ), but not move or delete it while the recording runs.
        match OpenOptions::new().write(true).create_new(true).share_mode(1).open(&p) {
            Ok(f) => return Ok((p, f)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// The text of a file error, without Rust's "(os error 112)".
pub fn io_text(e: std::io::Error) -> String {
    let s = e.to_string();
    s.split(" (os error").next().unwrap_or(&s).to_string()
}

pub struct Wav {
    f: File,
    bytes: u64,
    last_fix: Instant,
    /// Tests: how much fits on the drive.
    #[cfg(test)]
    space: u64,
}

impl Wav {
    pub fn new(mut f: File) -> std::io::Result<Wav> {
        f.write_all(&wav_header(RATE, CHANNELS, 0, Some(NOT_FINISHED)))?;
        Ok(Wav {
            f,
            bytes: 0,
            last_fix: Instant::now(),
            #[cfg(test)]
            space: u64::MAX,
        })
    }

    fn write(&mut self, s: &[i16]) -> std::io::Result<()> {
        let b: Vec<u8> = s.iter().flat_map(|v| v.to_le_bytes()).collect();
        #[cfg(test)]
        if self.bytes + b.len() as u64 > self.space {
            // Like a full drive: a part still fits.
            let n = (self.space - self.bytes) as usize;
            self.f.write_all(&b[..n])?;
            return Err(ErrorKind::StorageFull.into());
        }
        self.f.write_all(&b)?;
        self.bytes += b.len() as u64;
        // Keep the header valid every few seconds so a crash still leaves a playable file, and a power cut most of it.
        if self.last_fix.elapsed() > Duration::from_secs(3) {
            self.fix(NOT_FINISHED)?;
            self.f.sync_data()?;
        }
        Ok(())
    }

    fn fix(&mut self, room: &[u8; 28]) -> std::io::Result<()> {
        self.f.seek(SeekFrom::Start(0))?;
        self.f.write_all(&wav_header(RATE, CHANNELS, self.bytes, Some(room)))?;
        self.f.seek(SeekFrom::End(0))?;
        self.last_fix = Instant::now();
        Ok(())
    }

    /// Cuts off a half-written end (full drive) and writes the final header.
    fn finish(&mut self) -> std::io::Result<()> {
        let cut = self.f.set_len(80 + self.bytes);
        self.fix(&[0; 28])?;
        self.f.sync_all()?;
        cut
    }
}

fn peak(s: &[i16]) -> u32 {
    s.iter().map(|v| v.unsigned_abs() as u32).max().unwrap_or(0) * 1000 / 32768
}

/// Where the sound comes from.
pub trait Source {
    /// Puts the next packet (48 kHz stereo) into `buf`; false when none is waiting.
    fn next(&mut self, buf: &mut Vec<i16>) -> Result<bool, String>;
    /// True if nothing comes while it is quiet, so that silence has to be filled in.
    fn has_gaps(&self) -> bool;
}

/// Tells how much silence is missing in a recording of the system audio, which delivers nothing while nothing plays.
struct Pace {
    active: Duration,
    tick: Instant,
    heard: Option<Instant>,
}

impl Pace {
    /// Frames to fill in at `now`, `written` frames after the start.
    fn missing(&mut self, now: Instant, paused: bool, got: bool, written: u64) -> u64 {
        let step = now - self.tick;
        self.tick = now;
        if got {
            self.heard = Some(now);
        }
        // A long step means that the PC was asleep: that is not part of the recording.
        if paused || step > Duration::from_secs(2) {
            return 0;
        }
        self.active += step;
        // While sound arrives the clock of the device counts, which is never quite this one: no gaps in the middle of it.
        if self.heard.is_some_and(|h| now - h < Duration::from_millis(150)) {
            return 0;
        }
        let expected = (self.active.as_secs_f64() * RATE as f64) as u64;
        if expected > written + RATE as u64 / 5 { expected - written } else { 0 }
    }
}

/// Records from `src` until `shared.stop` is set, the source fails or the drive is full.
pub fn record_from(src: &mut dyn Source, wav: Wav, shared: &Shared) -> Done {
    let (tx, rx) = mpsc::channel::<Vec<i16>>();
    std::thread::scope(|s| {
        let writer = s.spawn(move || {
            let mut wav = wav;
            let mut trouble = None;
            while let Ok(c) = rx.recv() {
                if let Err(e) = wav.write(&c) {
                    trouble = Some(e);
                    break;
                }
            }
            // Tells the other side to stop.
            drop(rx);
            let end = wav.finish().err();
            Done { frames: wav.bytes / (CHANNELS as u64 * 2), trouble: trouble.or(end).map(io_text) }
        });
        let mut pace = Pace { active: Duration::ZERO, tick: Instant::now(), heard: None };
        let mut written = 0u64;
        let mut trouble = None;
        let mut buf: Vec<i16> = Vec::new();
        // The writer ends early only when it cannot write.
        'all: while !shared.stop.load(Ordering::Relaxed) && !writer.is_finished() {
            std::thread::sleep(Duration::from_millis(10));
            let paused = shared.paused.load(Ordering::Relaxed);
            let (mut lvl, mut got) = (0, false);
            loop {
                match src.next(&mut buf) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => {
                        trouble = Some(e);
                        break 'all;
                    }
                }
                got = true;
                lvl = lvl.max(peak(&buf));
                if !paused {
                    written += buf.len() as u64 / CHANNELS as u64;
                    if tx.send(std::mem::take(&mut buf)).is_err() {
                        break 'all;
                    }
                }
            }
            if src.has_gaps() {
                let gap = pace.missing(Instant::now(), paused, got, written);
                written += gap;
                if gap > 0 && tx.send(vec![0; gap as usize * CHANNELS as usize]).is_err() {
                    break;
                }
            }
            shared.level.store(lvl, Ordering::Relaxed);
            shared.frames.store(written, Ordering::Relaxed);
        }
        drop(tx);
        shared.level.store(0, Ordering::Relaxed);
        let mut done = writer.join().unwrap_or(Done { frames: 0, trouble: Some(String::new()) });
        done.trouble = done.trouble.or(trouble);
        done
    })
}

/// Words for what can go wrong with an audio device; Windows has no text for most of these codes.
fn device_error(e: windows::core::Error, loopback: bool) -> String {
    let c = e.code();
    if c == AUDCLNT_E_DEVICE_INVALIDATED || c == AUDCLNT_E_RESOURCES_INVALIDATED {
        return tr("device-gone");
    }
    if c == ERROR_NOT_FOUND.to_hresult() {
        return tr("no-device");
    }
    if c == E_ACCESSDENIED && !loopback {
        return tr("mic-blocked");
    }
    let m = e.message();
    if m.is_empty() { format!("0x{:08X}", c.0) } else { m }
}

/// A microphone, or an output device whose sound is recorded.
struct Device {
    client: IAudioClient,
    cap: IAudioCaptureClient,
    loopback: bool,
}

impl Device {
    fn open(loopback: bool, device: Option<&str>) -> windows::core::Result<Device> {
        // SAFETY: COM objects are used on this thread only.
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            // A chosen device that is gone (unplugged) falls back to the default one.
            let chosen = device.and_then(|id| en.GetDevice(PCWSTR(lbf_win::wide(id).as_ptr())).ok()).filter(|d| d.GetState() == Ok(DEVICE_STATE_ACTIVE));
            let dev = match chosen {
                Some(d) => d,
                None => en.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole)?,
            };
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: CHANNELS,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            // Whatever the device delivers, Windows converts it to this format.
            let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if loopback {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)?;
            let cap: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Device { client, cap, loopback })
        }
    }
}

impl Source for Device {
    fn next(&mut self, buf: &mut Vec<i16>) -> Result<bool, String> {
        let e = |x| device_error(x, self.loopback);
        // SAFETY: the packet is copied before it is released.
        unsafe {
            if self.cap.GetNextPacketSize().map_err(e)? == 0 {
                return Ok(false);
            }
            let (mut data, mut frames, mut fl) = (std::ptr::null_mut(), 0u32, 0u32);
            self.cap.GetBuffer(&mut data, &mut frames, &mut fl, None, None).map_err(e)?;
            let n = frames as usize * CHANNELS as usize;
            buf.clear();
            if fl & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                buf.resize(n, 0);
            } else {
                buf.extend_from_slice(std::slice::from_raw_parts(data as *const i16, n));
            }
            self.cap.ReleaseBuffer(frames).map_err(e)?;
        }
        Ok(true)
    }
    fn has_gaps(&self) -> bool {
        self.loopback
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: plain call on our own stream.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// A made-up sound, so that the window can be tried out without recording anybody: debug builds with `LBF_REC_TONE` set to
/// the number of seconds after which the "device" is unplugged (0 = never).
#[cfg(debug_assertions)]
pub struct Tone {
    pub start: Instant,
    pub sent: u64,
    pub until: f64,
}

#[cfg(debug_assertions)]
impl Source for Tone {
    fn next(&mut self, buf: &mut Vec<i16>) -> Result<bool, String> {
        if self.until > 0.0 && self.start.elapsed().as_secs_f64() > self.until {
            return Err(tr("device-gone"));
        }
        let due = (self.start.elapsed().as_secs_f64() * RATE as f64) as u64;
        if due < self.sent + 480 {
            return Ok(false);
        }
        buf.clear();
        for i in self.sent..self.sent + 480 {
            let t = i as f64 / RATE as f64;
            let v = ((t * 440.0 * std::f64::consts::TAU).sin() * 20_000.0 * (t * 0.7).sin().abs()) as i16;
            buf.extend([v, v]);
        }
        self.sent += 480;
        Ok(true)
    }
    fn has_gaps(&self) -> bool {
        false
    }
}

/// Records a device into `file` until `shared.stop` is set.
pub fn record(file: File, loopback: bool, device: Option<&str>, shared: &Shared) -> Done {
    let wav = match Wav::new(file) {
        Ok(w) => w,
        Err(e) => return Done { frames: 0, trouble: Some(io_text(e)) },
    };
    #[cfg(debug_assertions)]
    if let Some(t) = std::env::var("LBF_REC_TONE").ok().and_then(|t| t.parse().ok()) {
        return record_from(&mut Tone { start: Instant::now(), sent: 0, until: t }, wav, shared);
    }
    match Device::open(loopback, device) {
        Ok(mut d) => record_from(&mut d, wav, shared),
        Err(e) => Done { frames: 0, trouble: Some(device_error(e, loopback)) },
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::WavSrc;

    /// Never the real microphone or speakers: packets made up in advance, then an optional failure.
    struct Fake {
        packets: std::vec::IntoIter<Vec<i16>>,
        fail: bool,
    }
    impl Source for Fake {
        fn next(&mut self, buf: &mut Vec<i16>) -> Result<bool, String> {
            match self.packets.next() {
                Some(p) => {
                    *buf = p;
                    Ok(true)
                }
                None if self.fail => Err("unplugged".into()),
                None => Ok(false),
            }
        }
        fn has_gaps(&self) -> bool {
            false
        }
    }
    fn packets(n: usize) -> std::vec::IntoIter<Vec<i16>> {
        (0..n).map(|i| vec![i as i16 + 1; 960]).collect::<Vec<_>>().into_iter()
    }
    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lbf-rec-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_taken_name_is_never_replaced() {
        let d = dir("name");
        std::fs::write(d.join("a.wav"), b"earlier").unwrap();
        std::fs::write(d.join("a (2).markers.txt"), b"0:01").unwrap();
        let (p, f) = new_file(&d, "a").unwrap();
        assert_eq!(p, d.join("a (3).wav"));
        // Nor can the file be deleted under the running recording.
        assert!(std::fs::remove_file(&p).is_err());
        drop(f);
        assert_eq!(std::fs::read(d.join("a.wav")).unwrap(), b"earlier");
        assert!(new_file(&d.join("missing"), "a").is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn an_unplugged_device_keeps_the_recording() {
        let d = dir("gone");
        let (p, f) = new_file(&d, "a").unwrap();
        let done = record_from(&mut Fake { packets: packets(100), fail: true }, Wav::new(f).unwrap(), &Shared::default());
        assert_eq!((done.frames, done.trouble.as_deref()), (48_000, Some("unplugged")));
        let mut w = WavSrc::open(&p).unwrap();
        assert_eq!((w.frames, w.rate, w.channels), (48_000, RATE, 2));
        assert_eq!(w.read(47_999, 1).unwrap(), [100, 100]);
        let b = std::fs::read(&p).unwrap();
        assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize, b.len() - 8);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_full_drive_keeps_what_fitted() {
        let d = dir("full");
        let (p, f) = new_file(&d, "a").unwrap();
        let mut wav = Wav::new(f).unwrap();
        wav.space = 1920 * 50 + 777;
        let done = record_from(&mut Fake { packets: packets(100), fail: false }, wav, &Shared::default());
        assert!(done.trouble.is_some());
        assert_eq!(done.frames, 480 * 50);
        let w = WavSrc::open(&p).unwrap();
        assert_eq!((w.frames, std::fs::metadata(&p).unwrap().len()), (480 * 50, 80 + 1920 * 50));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn pause_leaves_the_sound_out() {
        let d = dir("pause");
        let (p, f) = new_file(&d, "a").unwrap();
        let shared = Shared::default();
        shared.paused.store(true, Ordering::Relaxed);
        std::thread::scope(|s| {
            let t = s.spawn(|| record_from(&mut Tone { start: Instant::now(), sent: 0, until: 0.0 }, Wav::new(f).unwrap(), &shared));
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(shared.frames.load(Ordering::Relaxed), 0);
            assert!(shared.level.load(Ordering::Relaxed) > 0);
            shared.paused.store(false, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(300));
            shared.stop.store(true, Ordering::Relaxed);
            let done = t.join().unwrap();
            assert!(done.trouble.is_none() && (9_000..30_000).contains(&done.frames), "{}", done.frames);
        });
        // Nothing of the paused time: the tone was loud by then, so the file starts loud.
        assert!(peak(&WavSrc::open(&p).unwrap().read(0, 480).unwrap()) > 80);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_crash_loses_nothing() {
        let d = dir("crash");
        let (p, f) = new_file(&d, "a").unwrap();
        let mut wav = Wav::new(f).unwrap();
        wav.write(&[7; 96_000]).unwrap();
        wav.fix(NOT_FINISHED).unwrap();
        wav.write(&[8; 9_600]).unwrap();
        drop(wav);
        // Every player shows what the header says; here also the part behind it is found.
        let b = std::fs::read(&p).unwrap();
        assert_eq!(u32::from_le_bytes(b[76..80].try_into().unwrap()), 192_000);
        let mut w = WavSrc::open(&p).unwrap();
        assert_eq!(w.frames, 52_800);
        assert_eq!(w.read(52_799, 5).unwrap(), [8, 8]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn more_than_4_gb() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn DeviceIoControl(
                h: *mut core::ffi::c_void,
                code: u32,
                i: *const u8,
                il: u32,
                o: *mut u8,
                ol: u32,
                n: *mut u32,
                ov: *mut core::ffi::c_void,
            ) -> i32;
        }
        use std::os::windows::io::AsRawHandle;
        let d = dir("big");
        let (p, f) = new_file(&d, "a").unwrap();
        let mut n = 0;
        // FSCTL_SET_SPARSE: the hole in the middle takes no space.
        // SAFETY: no buffers, our own file.
        if unsafe { DeviceIoControl(f.as_raw_handle(), 0x900C4, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut n, std::ptr::null_mut()) } == 0 {
            eprintln!("no sparse files here: skipped");
            return;
        }
        let mut wav = Wav::new(f).unwrap();
        wav.write(&[1; 9_600]).unwrap();
        // 7 hours in between.
        let hole = 7 * 3600 * RATE as u64 * 4;
        wav.bytes += hole;
        wav.f.set_len(80 + wav.bytes).unwrap();
        wav.f.seek(SeekFrom::End(0)).unwrap();
        wav.write(&[9; 96_000]).unwrap();
        wav.fix(NOT_FINISHED).unwrap();
        wav.write(&[9; 96_000]).unwrap();
        let frames = 4_800 + hole / 4 + 96_000;
        assert_eq!(WavSrc::open(&p).unwrap().frames, frames);
        wav.finish().unwrap();
        drop(wav);
        let mut id = [0u8; 4];
        std::io::Read::read_exact(&mut File::open(&p).unwrap(), &mut id).unwrap();
        assert_eq!(&id, b"RF64");
        let mut w = WavSrc::open(&p).unwrap();
        assert_eq!(w.frames, frames);
        assert_eq!(w.read(frames - 1, 9).unwrap(), [9, 9]);
        // A piece from behind the 4 GB.
        let end = d.join("end.wav");
        let secs = w.secs();
        crate::encode::save(&p, secs - 1.0, None, &end, crate::encode::Format::Wav, &AtomicBool::new(false)).unwrap();
        let mut e = WavSrc::open(&end).unwrap();
        assert_eq!((e.frames, e.read(0, 1).unwrap()), (RATE as u64, vec![9, 9]));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn silence_is_filled_in_but_not_into_sound() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let new = || Pace { active: Duration::ZERO, tick: t0, heard: None };
        // Nothing plays: the time is filled up.
        let mut p = new();
        assert_eq!((1..=10).map(|i| p.missing(at(i * 20), false, false, 0)).sum::<u64>(), 0);
        assert_eq!(p.missing(at(220), false, false, 0), RATE as u64 * 22 / 100);
        // The device clock runs 0.1 % slow: no silence in the middle of ten minutes of music, but after it.
        let mut p = new();
        let mut written = 0;
        for i in 1..=60_000u64 {
            written = i * 480 * 999 / 1000;
            assert_eq!(p.missing(at(i * 10), false, true, written), 0, "{i}");
        }
        assert!(p.missing(at(600_200), false, false, written) > RATE as u64 / 2);
        // Eight hours of sleep are not eight hours of silence (5 GB at once).
        let mut p = new();
        p.missing(at(10), false, false, 0);
        assert_eq!(p.missing(at(8 * 3_600_000), false, false, 0), 0);
        assert_eq!(p.missing(at(8 * 3_600_000 + 100), false, false, 0), 0);
        // Pausing does not count either.
        let mut p = new();
        (1..100).for_each(|i| assert_eq!(p.missing(at(i * 100), true, false, 0), 0));
    }
}
