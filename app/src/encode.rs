// SPDX-License-Identifier: MIT
//! Reading WAV files back (streaming), waveform peaks, trimming, and saving as WAV, M4A (AAC) or MP3 through
//! Media Foundation.

use crate::capture::wav_header_for;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::PCWSTR;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Wav,
    M4a,
    Mp3,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Wav, Format::M4a, Format::Mp3];
    pub fn ext(self) -> &'static str {
        match self {
            Format::Wav => "wav",
            Format::M4a => "m4a",
            Format::Mp3 => "mp3",
        }
    }
}

/// A 16-bit PCM WAV file opened for streaming reads.
pub struct WavSrc {
    f: File,
    data_off: u64,
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
}

impl WavSrc {
    pub fn open(p: &Path) -> Result<WavSrc, String> {
        let mut f = File::open(p).map_err(|e| e.to_string())?;
        let size = f.metadata().map_err(|e| e.to_string())?.len();
        let mut head = [0u8; 12];
        f.read_exact(&mut head).map_err(|_| "not a WAV file".to_string())?;
        if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
            return Err("not a WAV file".into());
        }
        let (mut rate, mut channels, mut bits, mut tag) = (0u32, 0u16, 0u16, 0u16);
        let mut pos = 12u64;
        loop {
            let mut ch = [0u8; 8];
            f.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
            if f.read_exact(&mut ch).is_err() {
                return Err("no audio data".into());
            }
            let len = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
            match &ch[0..4] {
                b"fmt " => {
                    let mut b = [0u8; 16];
                    f.read_exact(&mut b).map_err(|e| e.to_string())?;
                    tag = u16::from_le_bytes([b[0], b[1]]);
                    channels = u16::from_le_bytes([b[2], b[3]]);
                    rate = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
                    bits = u16::from_le_bytes([b[14], b[15]]);
                }
                b"data" => {
                    // WAVE_FORMAT_PCM or WAVE_FORMAT_EXTENSIBLE carrying PCM.
                    if !(tag == 1 || tag == 0xFFFE) || bits != 16 || !(1..=2).contains(&channels) || rate == 0 {
                        return Err("unsupported".into());
                    }
                    let data_off = pos + 8;
                    // A header that was never fixed up (crash) says 0: take everything that follows.
                    let avail = size.saturating_sub(data_off);
                    let bytes = if len == 0 { avail } else { len.min(avail) };
                    return Ok(WavSrc { f, data_off, rate, channels, frames: bytes / (channels as u64 * 2) });
                }
                _ => {}
            }
            pos += 8 + len + (len & 1);
        }
    }

    pub fn secs(&self) -> f64 {
        self.frames as f64 / self.rate as f64
    }

    /// Up to `n` frames starting at frame `at`, interleaved.
    pub fn read(&mut self, at: u64, n: usize) -> Result<Vec<i16>, String> {
        let n = n.min(self.frames.saturating_sub(at) as usize);
        let mut b = vec![0u8; n * self.channels as usize * 2];
        self.f.seek(SeekFrom::Start(self.data_off + at * self.channels as u64 * 2)).map_err(|e| e.to_string())?;
        self.f.read_exact(&mut b).map_err(|e| e.to_string())?;
        Ok(b.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect())
    }
}

/// Min/max of each of `buckets` equal slices of the file (all channels mixed), for drawing.
pub fn peaks(p: &Path, buckets: usize) -> Result<Vec<(i16, i16)>, String> {
    let mut src = WavSrc::open(p)?;
    let mut out = vec![(0i16, 0i16); buckets];
    if src.frames == 0 || buckets == 0 {
        return Ok(out);
    }
    let chunk = src.rate as usize; // one second at a time
    let mut at = 0u64;
    while at < src.frames {
        let s = src.read(at, chunk)?;
        for (i, fr) in s.chunks(src.channels as usize).enumerate() {
            let b = (((at + i as u64) as u128 * buckets as u128) / src.frames as u128) as usize;
            let o = &mut out[b.min(buckets - 1)];
            for &v in fr {
                o.0 = o.0.min(v);
                o.1 = o.1.max(v);
            }
        }
        at += chunk as u64;
    }
    Ok(out)
}

/// Saves `[from, to)` seconds of `src` (`to` ≤ 0 means "to the end") in the given format, streaming.
pub fn save(src: &Path, from: f64, to: f64, dst: &Path, f: Format) -> Result<(), String> {
    let mut w = WavSrc::open(src)?;
    let a = ((from.max(0.0) * w.rate as f64) as u64).min(w.frames);
    let b = if to > 0.0 { ((to * w.rate as f64) as u64).clamp(a, w.frames) } else { w.frames };
    let tmp = dst.with_extension(format!("{}.lbfpart", f.ext()));
    let r = match f {
        Format::Wav => (|| -> Result<(), String> {
            let mut out = File::create(&tmp).map_err(|e| e.to_string())?;
            let bytes = ((b - a) * w.channels as u64 * 2).min(u32::MAX as u64 - 36) as u32;
            out.write_all(&wav_header_for(w.rate, w.channels, bytes)).map_err(|e| e.to_string())?;
            let mut at = a;
            while at < b {
                let n = (b - at).min(w.rate as u64) as usize;
                let s = w.read(at, n)?;
                let bytes: Vec<u8> = s.iter().flat_map(|v| v.to_le_bytes()).collect();
                out.write_all(&bytes).map_err(|e| e.to_string())?;
                at += n as u64;
            }
            out.sync_all().map_err(|e| e.to_string())
        })(),
        // Media Foundation picks the container from the extension: write to the real name, then move it into place.
        Format::M4a | Format::Mp3 => {
            let staging = tmp.with_extension(format!("lbfpart.{}", f.ext()));
            let r = encode_mf(&mut w, a, b, &staging, f).and_then(|_| std::fs::rename(&staging, &tmp).map_err(|e| e.to_string()));
            if r.is_err() {
                let _ = std::fs::remove_file(&staging);
            }
            r
        }
    };
    match r {
        Ok(()) => std::fs::rename(&tmp, dst).map_err(|e| e.to_string()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn encode_mf(src: &mut WavSrc, a: u64, b: u64, dst: &Path, f: Format) -> Result<(), String> {
    let e = |x: windows::core::Error| x.message();
    let (rate, ch) = (src.rate, src.channels as u32);
    if f == Format::M4a && ![44_100, 48_000].contains(&rate) {
        return Err("AAC needs 44.1 or 48 kHz audio; save as WAV or MP3 instead.".into());
    }
    let wdst = lbf_win::wide(&dst.to_string_lossy());
    // SAFETY: Media Foundation objects are local to this call; buffers are locked/unlocked in pairs.
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(e)?;
        let r = (|| -> Result<(), String> {
            let w = MFCreateSinkWriterFromURL(PCWSTR(wdst.as_ptr()), None, None).map_err(e)?;
            let out = MFCreateMediaType().map_err(e)?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(e)?;
            out.SetGUID(&MF_MT_SUBTYPE, if f == Format::M4a { &MFAudioFormat_AAC } else { &MFAudioFormat_MP3 }).map_err(e)?;
            out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).map_err(e)?;
            out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch).map_err(e)?;
            if f == Format::M4a {
                out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(e)?;
            } else {
                out.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 1).map_err(e)?;
            }
            // 192 kbit/s stereo, 128 kbit/s mono
            out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, if ch == 2 { 24_000 } else { 16_000 }).map_err(e)?;
            let si = w.AddStream(&out).map_err(e)?;
            let inp = MFCreateMediaType().map_err(e)?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(e)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(e)?;
            inp.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).map_err(e)?;
            inp.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch).map_err(e)?;
            inp.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(e)?;
            inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, ch * 2).map_err(e)?;
            inp.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * ch * 2).map_err(e)?;
            w.SetInputMediaType(si, &inp, None).map_err(e)?;
            w.BeginWriting().map_err(e)?;
            let chunk_frames = rate as u64 / 10;
            let mut at = a;
            let mut t: i64 = 0;
            while at < b {
                let n = (b - at).min(chunk_frames) as usize;
                let c = src.read(at, n)?;
                at += n as u64;
                let bytes = c.len() * 2;
                let buf = MFCreateMemoryBuffer(bytes as u32).map_err(e)?;
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None).map_err(e)?;
                std::ptr::copy_nonoverlapping(c.as_ptr() as *const u8, p, bytes);
                buf.Unlock().map_err(e)?;
                buf.SetCurrentLength(bytes as u32).map_err(e)?;
                let s = MFCreateSample().map_err(e)?;
                s.AddBuffer(&buf).map_err(e)?;
                let d = n as i64 * 10_000_000 / rate as i64;
                s.SetSampleTime(t).map_err(e)?;
                s.SetSampleDuration(d).map_err(e)?;
                w.WriteSample(si, &s).map_err(e)?;
                t += d;
            }
            w.Finalize().map_err(e)
        })();
        let _ = MFShutdown();
        r
    }
}

/// `m:ss`, `h:mm:ss`, `m:ss.f` or plain seconds → seconds.
pub fn parse_time(s: &str) -> Option<f64> {
    let s: String = s.trim().chars().map(|c| lbf_text::digits::ascii_digit(c).unwrap_or(if c == '٫' { '.' } else { c })).collect();
    if s.is_empty() {
        return None;
    }
    let mut total = 0.0;
    for part in s.split(':') {
        total = total * 60.0 + part.trim().parse::<f64>().ok()?;
    }
    Some(total)
}

pub fn fmt_time(secs: f64, tenths: bool) -> String {
    let t = secs.max(0.0);
    let whole = t as u64;
    let (h, m, s) = (whole / 3600, whole / 60 % 60, whole % 60);
    let base = if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") };
    if tenths { format!("{base}.{}", ((t - whole as f64) * 10.0) as u64) } else { base }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(parse_time("1:30"), Some(90.0));
        assert_eq!(parse_time("۱:۰۵"), Some(65.0));
        assert_eq!(parse_time("1:00:02.5"), Some(3602.5));
        assert_eq!(parse_time("x"), None);
        assert_eq!(fmt_time(3725.4, true), "1:02:05.4");
        assert_eq!(fmt_time(65.0, false), "1:05");
    }

    #[test]
    fn record_and_export() {
        use crate::capture::{RATE, wav_header};
        let _c = lbf_win::com::ComGuard::sta();
        let dir = std::env::temp_dir().join("lbf-rec-test");
        let _ = std::fs::create_dir_all(&dir);
        // System audio for ~1.2 s on the default device (silence is padded in when nothing plays).
        // CI machines have no audio device at all: only the recording part is skipped there.
        if crate::capture::devices(true).is_empty() {
            eprintln!("no audio output device: recording part skipped");
        } else {
            let shared = std::sync::Arc::new(crate::capture::Shared::default());
            let s2 = std::sync::Arc::clone(&shared);
            let wav = dir.join("loop.wav");
            let w2 = wav.clone();
            let t = std::thread::spawn(move || {
                let _c = lbf_win::com::ComGuard::sta();
                crate::capture::record(&w2, true, None, &s2)
            });
            std::thread::sleep(std::time::Duration::from_millis(1200));
            shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let frames = t.join().unwrap().unwrap();
            assert!(frames > RATE as u64 * 8 / 10, "{frames}");
        }
        // A 2-second 440 Hz tone that is silent for its first half second.
        let tone: Vec<i16> = (0..RATE as usize * 2)
            .flat_map(|i| {
                let v = if i < RATE as usize / 2 { 0 } else { ((i as f64 * 440.0 * std::f64::consts::TAU / RATE as f64).sin() * 12000.0) as i16 };
                [v, v]
            })
            .collect();
        let src = dir.join("tone-src.wav");
        let mut b = wav_header((tone.len() * 2) as u32).to_vec();
        b.extend(tone.iter().flat_map(|v| v.to_le_bytes()));
        std::fs::write(&src, b).unwrap();
        let pk = peaks(&src, 8).unwrap();
        assert_eq!(pk[0], (0, 0));
        assert!(pk[7].1 > 11_000 && pk[7].0 < -11_000, "{pk:?}");
        for f in Format::ALL {
            let p = dir.join(format!("tone.{}", f.ext()));
            save(&src, 0.5, 1.5, &p, f).map_err(|e| format!("{f:?}: {e}")).unwrap();
            let len = std::fs::metadata(&p).unwrap().len();
            assert!(len > 10_000, "{f:?} {len}");
        }
        let back = WavSrc::open(&dir.join("tone.wav")).unwrap();
        assert_eq!((back.frames, back.rate, back.channels), (RATE as u64, RATE, 2));
        // Mono 44.1 kHz input works too.
        let mono = dir.join("mono.wav");
        let mut b = crate::capture::wav_header_for(44_100, 1, 88_200).to_vec();
        b.extend(std::iter::repeat_n(0u8, 88_200));
        std::fs::write(&mono, b).unwrap();
        save(&mono, 0.0, 0.0, &dir.join("mono.m4a"), Format::M4a).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
