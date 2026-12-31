// SPDX-License-Identifier: MIT
//! Reading WAV files back (streaming), waveform peaks, trimming, and saving as WAV, M4A (AAC) or MP3 through
//! Media Foundation.

use crate::capture::{NOT_FINISHED, io_text, wav_header};
use lbf_i18n::tr;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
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
    pub fn of(p: &Path) -> Option<Format> {
        let e = p.extension()?;
        Format::ALL.into_iter().find(|f| e.eq_ignore_ascii_case(f.ext()))
    }
    /// Sample rates that the encoders of Windows take.
    fn takes(self, rate: u32) -> bool {
        match self {
            Format::Wav => true,
            Format::M4a => [44_100, 48_000].contains(&rate),
            Format::Mp3 => [32_000, 44_100, 48_000].contains(&rate),
        }
    }
}

/// Frames read at a time.
const CHUNK: u64 = 48_000;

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
        let unsupported = || tr("unsupported-wav");
        let mut f = File::open(p).map_err(io_text)?;
        let size = f.metadata().map_err(io_text)?.len();
        let mut head = [0u8; 12];
        f.read_exact(&mut head).map_err(|_| unsupported())?;
        // RF64 is WAV with sizes above 4 GB.
        if !(&head[0..4] == b"RIFF" || &head[0..4] == b"RF64") || &head[8..12] != b"WAVE" {
            return Err(unsupported());
        }
        let (mut rate, mut channels, mut bits, mut pcm) = (0u32, 0u16, 0u16, false);
        // Size of the sound in an RF64 file.
        let mut big = None;
        // A recording of ours that was interrupted goes on behind what its header says.
        let mut unfinished = false;
        let mut pos = 12u64;
        loop {
            let mut ch = [0u8; 8];
            f.seek(SeekFrom::Start(pos)).map_err(io_text)?;
            if f.read_exact(&mut ch).is_err() {
                return Err(unsupported());
            }
            let len = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
            let mut b = [0u8; 28];
            let n = len.min(28) as usize;
            if &ch[0..4] != b"data" && f.read_exact(&mut b[..n]).is_err() {
                return Err(unsupported());
            }
            match &ch[0..4] {
                b"ds64" => {
                    let at = |i: usize| u64::from_le_bytes(std::array::from_fn(|k| b[i + k]));
                    big = Some(at(8));
                    unfinished = at(16) == u64::MAX;
                }
                b"JUNK" => unfinished = &b == NOT_FINISHED,
                b"fmt " => {
                    let tag = u16::from_le_bytes([b[0], b[1]]);
                    channels = u16::from_le_bytes([b[2], b[3]]);
                    rate = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
                    bits = u16::from_le_bytes([b[14], b[15]]);
                    // WAVE_FORMAT_PCM, or WAVE_FORMAT_EXTENSIBLE carrying PCM.
                    pcm = tag == 1 || (tag == 0xFFFE && b[24..26] == [1, 0]);
                }
                b"data" => {
                    if !pcm || bits != 16 || !(1..=2).contains(&channels) || !(1000..=768_000).contains(&rate) {
                        return Err(unsupported());
                    }
                    let data_off = pos + 8;
                    // A header that was never fixed up (crash) says 0: take everything that follows.
                    let avail = size.saturating_sub(data_off);
                    let len = if len == u32::MAX as u64 { big.unwrap_or(len) } else { len };
                    let bytes = if len == 0 || unfinished { avail } else { len.min(avail) };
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
        self.f.seek(SeekFrom::Start(self.data_off + at * self.channels as u64 * 2)).map_err(io_text)?;
        self.f.read_exact(&mut b).map_err(io_text)?;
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
    let mut at = 0u64;
    while at < src.frames {
        let s = src.read(at, CHUNK as usize)?;
        for (i, fr) in s.chunks(src.channels as usize).enumerate() {
            let b = (((at + i as u64) as u128 * buckets as u128) / src.frames as u128) as usize;
            let o = &mut out[b.min(buckets - 1)];
            for &v in fr {
                o.0 = o.0.min(v);
                o.1 = o.1.max(v);
            }
        }
        at += CHUNK;
    }
    Ok(out)
}

/// Same file under another spelling (letter case, short names, links)?
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Saves `[from, to)` seconds of `src` (without `to`: to the end) in the given format, streaming. `dst` appears when it is
/// complete; `cancel` stops and leaves nothing behind.
pub fn save(src: &Path, from: f64, to: Option<f64>, dst: &Path, f: Format, cancel: &AtomicBool) -> Result<(), String> {
    if same_file(src, dst) {
        return Err(tr("same-file"));
    }
    let mut w = WavSrc::open(src)?;
    let a = ((from.max(0.0) * w.rate as f64) as u64).min(w.frames);
    let b = to.map_or(w.frames, |t| ((t * w.rate as f64) as u64).min(w.frames));
    if a >= b {
        return Err(tr("empty-range"));
    }
    if !f.takes(w.rate) {
        return Err(tr("bad-rate"));
    }
    // Media Foundation picks the container from the extension.
    let staging = dst.with_extension(format!("lbfpart.{}", f.ext()));
    let r = match f {
        Format::Wav => write_wav(&mut w, a, b, &staging, cancel),
        Format::M4a | Format::Mp3 => encode_mf(&mut w, a, b, &staging, f, cancel),
    };
    let r = r.and_then(|_| std::fs::rename(&staging, dst).map_err(io_text));
    if r.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    r
}

fn write_wav(w: &mut WavSrc, a: u64, b: u64, dst: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let mut out = File::create(dst).map_err(io_text)?;
    out.write_all(&wav_header(w.rate, w.channels, (b - a) * w.channels as u64 * 2, None)).map_err(io_text)?;
    let mut at = a;
    while at < b {
        if cancel.load(Ordering::Relaxed) {
            return Err(tr("cancelled"));
        }
        let n = (b - at).min(CHUNK) as usize;
        let bytes: Vec<u8> = w.read(at, n)?.iter().flat_map(|v| v.to_le_bytes()).collect();
        out.write_all(&bytes).map_err(io_text)?;
        at += n as u64;
    }
    out.sync_all().map_err(io_text)
}

fn encode_mf(src: &mut WavSrc, a: u64, b: u64, dst: &Path, f: Format, cancel: &AtomicBool) -> Result<(), String> {
    let e = |x: windows::core::Error| x.message();
    let (rate, ch) = (src.rate, src.channels as u32);
    let wdst = lbf_win::wide::wide_path(dst);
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
            let time = |at: u64| ((at - a) * 10_000_000 / rate as u64) as i64;
            while at < b {
                if cancel.load(Ordering::Relaxed) {
                    return Err(tr("cancelled"));
                }
                let t = time(at);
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
                s.SetSampleTime(t).map_err(e)?;
                s.SetSampleDuration(time(at) - t).map_err(e)?;
                w.WriteSample(si, &s).map_err(e)?;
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
    for part in s.split(':').map(str::trim) {
        // `parse` would also take "nan", "inf", "1e9" and "-5".
        if !part.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return None;
        }
        total = total * 60.0 + part.parse::<f64>().ok()?;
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
        for bad in ["x", "nan", "inf", "1e3", "-5", "1:-30", "1::2", ".", ""] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
        assert_eq!(fmt_time(3725.4, true), "1:02:05.4");
        assert_eq!(fmt_time(65.0, false), "1:05");
    }

    /// A stereo or mono tone with a silent first half second.
    fn tone(p: &Path, rate: u32, ch: u16, secs: u32) {
        let mut b = wav_header(rate, ch, (rate * secs * ch as u32 * 2) as u64, None);
        for i in 0..rate * secs {
            let v = if i < rate / 2 { 0 } else { ((i as f64 * 440.0 * std::f64::consts::TAU / rate as f64).sin() * 12000.0) as i16 };
            (0..ch).for_each(|_| b.extend(v.to_le_bytes()));
        }
        std::fs::write(p, b).unwrap();
    }
    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lbf-rec-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    static GO: AtomicBool = AtomicBool::new(false);

    #[test]
    fn export() {
        let _c = lbf_win::com::ComGuard::sta();
        let dir = dir("export");
        let src = dir.join("tone-src.wav");
        tone(&src, 48_000, 2, 2);
        let pk = peaks(&src, 8).unwrap();
        assert_eq!(pk[0], (0, 0));
        assert!(pk[7].1 > 11_000 && pk[7].0 < -11_000, "{pk:?}");
        for f in Format::ALL {
            let p = dir.join(format!("tone.{}", f.ext()));
            save(&src, 0.5, Some(1.5), &p, f, &GO).map_err(|e| format!("{f:?}: {e}")).unwrap();
            let len = std::fs::metadata(&p).unwrap().len();
            assert!(len > 10_000, "{f:?} {len}");
        }
        let back = WavSrc::open(&dir.join("tone.wav")).unwrap();
        assert_eq!((back.frames, back.rate, back.channels), (48_000, 48_000, 2));
        // Other rates; those the encoders do not take say so and leave nothing behind.
        for rate in [8_000, 22_050, 32_000, 44_100, 96_000] {
            for ch in [1, 2] {
                let s = dir.join("in.wav");
                tone(&s, rate, ch, 1);
                for f in Format::ALL {
                    let p = dir.join(format!("{rate}-{ch}.{}", f.ext()));
                    let r = save(&s, 0.0, None, &p, f, &GO);
                    assert_eq!(r.is_ok(), f.takes(rate), "{rate} {ch} {f:?} {r:?}");
                    assert_eq!(p.exists(), f.takes(rate));
                }
            }
        }
        assert!(!std::fs::read_dir(&dir).unwrap().any(|e| e.unwrap().path().to_string_lossy().contains("lbfpart")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_original_is_never_replaced() {
        let _c = lbf_win::com::ComGuard::sta();
        let dir = dir("same");
        let src = dir.join("Take.wav");
        tone(&src, 48_000, 2, 2);
        for other in ["Take.wav", "tAKE.WAV", "../x/Take.wav"] {
            let other = other.replace("../x", &format!("../{}", dir.file_name().unwrap().to_string_lossy()));
            assert!(save(&src, 0.5, Some(1.0), &dir.join(other), Format::Wav, &GO).is_err());
        }
        assert_eq!(WavSrc::open(&src).unwrap().frames, 96_000);
        // An empty range, or a cancelled export, does not touch an existing file.
        let old = dir.join("old.wav");
        for (from, to, cancel) in [(1.5, Some(0.5), false), (9.0, None, false), (0.0, Some(0.0), false), (0.0, None, true)] {
            for f in Format::ALL {
                std::fs::write(&old, b"old").unwrap();
                assert!(save(&src, from, to, &old, f, &AtomicBool::new(cancel)).is_err());
                assert_eq!(std::fs::read(&old).unwrap(), b"old");
            }
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn strange_wav_files() {
        let dir = dir("strange");
        let p = dir.join("a.wav");
        let try_it = |b: &[u8]| {
            std::fs::write(&p, b).unwrap();
            WavSrc::open(&p).map(|w| w.frames).ok()
        };
        let good = |tag: u16, bits: u16, ch: u16| {
            let mut h = wav_header(48_000, ch, 400, None);
            h[20..22].copy_from_slice(&tag.to_le_bytes());
            h[34..36].copy_from_slice(&bits.to_le_bytes());
            h.extend([1; 400]);
            h
        };
        assert_eq!(try_it(&good(1, 16, 2)), Some(100));
        assert_eq!(try_it(&good(1, 16, 1)), Some(200));
        // 24 bit, float, six channels, compressed: refused, not played as noise.
        for (t, b, c) in [(1, 24, 2), (3, 32, 2), (1, 16, 6), (1, 8, 1), (2, 16, 2), (0xFFFE, 16, 2)] {
            assert_eq!(try_it(&good(t, b, c)), None);
        }
        // Text behind the sound is not sound; a file cut short ends where it ends.
        let mut b = good(1, 16, 2);
        b.extend(b"LIST\x04\0\0\0abcd");
        assert_eq!(try_it(&b), Some(100));
        assert_eq!(try_it(&good(1, 16, 2)[..244]), Some(50));
        for n in 0..44 {
            assert_eq!(try_it(&good(1, 16, 2)[..n]), None);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
