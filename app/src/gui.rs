// SPDX-License-Identifier: MIT
//! The recorder window.

use crate::capture::{self, Done, RATE, Shared, io_text, marks_file};
use crate::encode::{self, Format, fmt_time, parse_time};
use lbf_core::{AppPaths, settings as cfg};
use lbf_i18n::{Arg, num, tr, tr_args};
use lbf_ui::dialogs::{self, Filter};
use lbf_ui::font::FontKind;
use lbf_ui::layout::Rect;
use lbf_ui::theme::TextColor;
use lbf_ui::tray;
use lbf_ui::window::{self, WindowSpec};
use lbf_ui::{Ctl, EditOpts, Flow, Handler, Win};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{COLORREF, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DeleteObject, FillRect, HGDIOBJ, InvalidateRect, LineTo, MoveToEx, PS_SOLID, ScreenToClient, SelectObject,
};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{EN_CHANGE, GetClientRect, GetCursorPos, STN_DBLCLK, WM_DRAWITEM, WM_ENDSESSION};
// Static-control styles (SS_OWNERDRAW | SS_NOTIFY); kept local to avoid pulling in Win32_System_SystemServices.
const WAVE_STYLE: u32 = 13 | 256;

const ID_RECORD: u16 = 1; // Enter starts/stops
const ID_MIC: u16 = 100;
const ID_SYSTEM: u16 = 101;
const ID_FOLDER: u16 = 102;
const ID_OPEN: u16 = 103;
const ID_TIME: u16 = 104;
const ID_STATE: u16 = 105;
const ID_LEVEL: u16 = 106;
const ID_PAUSE: u16 = 107;
const ID_MARK: u16 = 108;
const ID_MARKS: u16 = 109;
const ID_LAST: u16 = 110;
const ID_FROM_L: u16 = 111;
const ID_FROM: u16 = 112;
const ID_TO_L: u16 = 113;
const ID_TO: u16 = 114;
const ID_FORMAT: u16 = 115;
const ID_SAVE: u16 = 116;
const ID_PLAY: u16 = 117;
const ID_SHOW: u16 = 118;
const ID_STATUS: u16 = 119;
const ID_DEVICE: u16 = 120;
const ID_WAVE: u16 = 121;
const PEAK_BUCKETS: usize = 2048;
const TIMER_UI: usize = 1;
/// Runs once, when the recording has been played to its end.
const TIMER_PLAYED: usize = 2;
const MSG_DONE: u32 = lbf_ui::WM_TOOL + 1;
const MSG_SAVED: u32 = lbf_ui::WM_TOOL + 2;
const MSG_PEAKS: u32 = lbf_ui::WM_TOOL + 3;

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    system_audio: bool,
    /// 0 WAV, 1 M4A, 2 MP3
    format: usize,
    folder: Option<PathBuf>,
    /// Chosen microphone / output device ids (None = the Windows default).
    mic_device: Option<String>,
    out_device: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { system_audio: false, format: 1, folder: None, mic_device: None, out_device: None }
    }
}

struct Ui {
    mic: Ctl,
    system: Ctl,
    device: Ctl,
    wave: Ctl,
    folder: Ctl,
    open: Ctl,
    time: Ctl,
    state: Ctl,
    level: Ctl,
    record: Ctl,
    pause: Ctl,
    mark: Ctl,
    marks: Ctl,
    last: Ctl,
    from_l: Ctl,
    from: Ctl,
    to_l: Ctl,
    to: Ctl,
    format: Ctl,
    save: Ctl,
    play: Ctl,
    show: Ctl,
    status: Ctl,
}

struct App {
    paths: AppPaths,
    s: Settings,
    ui: Option<Ui>,
    shared: Option<Arc<Shared>>,
    worker: Option<std::thread::JoinHandle<()>>,
    current: Option<PathBuf>,
    last: Option<(PathBuf, f64)>,
    marks: Vec<f64>,
    playing: bool,
    /// Waveform of the last recording (min/max per bucket).
    peaks: Vec<(i16, i16)>,
    /// Levels sampled while recording, drawn live.
    live: Vec<u16>,
    devices: Vec<(String, String)>,
    /// A running "Save as": its thread, and the flag that stops it.
    saving: Option<(std::thread::JoinHandle<()>, Arc<AtomicBool>)>,
}

pub fn run(paths: AppPaths) {
    let s: Settings = cfg::load(&paths.config_dir.join("settings.toml"));
    let app = App {
        paths,
        s,
        ui: None,
        shared: None,
        worker: None,
        current: None,
        last: None,
        marks: vec![],
        playing: false,
        peaks: vec![],
        live: vec![],
        devices: vec![],
        saving: None,
    };
    let spec = WindowSpec {
        class: "LBF.Rec.Main".into(),
        title: tr("app-title"),
        width: 600,
        height: 470,
        min_width: 480,
        min_height: 420,
        accept_files: true,
        main: true,
        popup: false,
    };
    if let Ok(w) = window::create(spec, Box::new(app)) {
        window::show(w);
        lbf_ui::run();
    }
}

fn music_dir() -> PathBuf {
    use windows::Win32::UI::Shell::{FOLDERID_Music, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
    // SAFETY: the returned string is freed by the PWSTR owner below.
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Music, KNOWN_FOLDER_FLAG(0), None) {
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Music")
}

fn stamp() -> String {
    // SAFETY: plain query.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn play(path: Option<&std::path::Path>) -> bool {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    // SAFETY: plain call; a null name stops playback.
    unsafe {
        match path {
            Some(p) => {
                let w = lbf_win::wide::wide_path(p);
                p.exists() && PlaySoundW(windows::core::PCWSTR(w.as_ptr()), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT).as_bool()
            }
            None => PlaySoundW(windows::core::PCWSTR::null(), None, SND_ASYNC).as_bool(),
        }
    }
}

impl App {
    fn ui(&self) -> &Ui {
        self.ui.as_ref().expect("created")
    }

    fn folder(&self) -> PathBuf {
        self.s.folder.clone().unwrap_or_else(|| music_dir().join("LBF Rec"))
    }

    fn save_settings(&self) {
        if let Err(e) = cfg::save(&self.paths.config_dir.join("settings.toml"), &self.s) {
            self.say(&io_text(e), TextColor::Bad);
        }
    }

    fn say(&self, text: &str, color: TextColor) {
        let ui = self.ui();
        ui.status.set_text(text);
        ui.status.set_color(Some(color));
    }

    fn stop_playing(&mut self, w: Win) {
        if self.playing {
            play(None);
            self.playing = false;
            w.kill_timer(TIMER_PLAYED);
        }
    }

    /// Writes the markers next to the recording: at once, so that they are there whatever happens to the program.
    fn save_marks(&self) {
        let Some(p) = &self.current else { return };
        let t: String = self.marks.iter().map(|m| fmt_time(*m, true) + "\r\n").collect();
        if let Err(e) = std::fs::write(marks_file(p), t) {
            self.say(&io_text(e), TextColor::Bad);
        }
    }

    fn recording(&self) -> bool {
        self.shared.is_some()
    }

    fn sync(&self, w: Win) {
        let Some(ui) = &self.ui else { return };
        let rec = self.recording();
        let paused = self.shared.as_ref().is_some_and(|s| s.paused.load(Ordering::Relaxed));
        ui.mic.set_font_kind(w.dpi(), if self.s.system_audio { FontKind::Normal } else { FontKind::Bold });
        ui.system.set_font_kind(w.dpi(), if self.s.system_audio { FontKind::Bold } else { FontKind::Normal });
        ui.mic.enable(!rec);
        ui.device.enable(!rec);
        ui.device.set_text(&self.device_label());
        ui.system.enable(!rec);
        ui.record.set_text(&tr(if rec { "stop" } else { "record" }));
        ui.pause.set_text(&tr(if paused { "resume" } else { "pause" }));
        ui.pause.enable(rec);
        ui.mark.enable(rec && !paused);
        ui.state.set_text(&tr(if !rec {
            "state-idle"
        } else if paused {
            "state-paused"
        } else if self.s.system_audio {
            "state-system"
        } else {
            "state-mic"
        }));
        ui.state.set_color(Some(if rec && !paused { TextColor::Bad } else { TextColor::Muted }));
        let has_last = self.last.is_some() && !rec;
        for c in [&ui.from, &ui.to, &ui.format, &ui.play, &ui.show] {
            c.enable(has_last);
        }
        ui.save.enable(has_last && self.saving.is_none());
        ui.format.set_text(&format!("{} ▾", Format::ALL[self.s.format.min(2)].ext().to_uppercase()));
        ui.play.set_text(&tr(if self.playing { "stop-playing" } else { "play" }));
        match &self.last {
            Some((p, secs)) => ui.last.set_text(&tr_args(
                "last",
                &[
                    ("name", Arg::from(lbf_i18n::ltr(&p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()))),
                    ("length", Arg::Str(num(fmt_time(*secs, false)))),
                ],
            )),
            None => ui.last.set_text(&tr("no-last")),
        }
    }

    fn show_marks(&self) {
        let t: Vec<String> = self.marks.iter().enumerate().map(|(i, m)| format!("{}.  {}", num(i + 1), num(fmt_time(*m, true)))).collect();
        let ui = self.ui();
        ui.marks.set_text(&if t.is_empty() { tr("marks-hint") } else { t.join("\r\n") });
    }

    fn start(&mut self, w: Win) {
        let dir = self.folder();
        // The order comes from the strings: in Persian the timestamp goes first, or bidi rules would show the date reversed.
        let stem = tr_args("file-name", &[("stamp", Arg::from(stamp()))]);
        let (path, file) = match std::fs::create_dir_all(&dir).and_then(|_| capture::new_file(&dir, &stem)) {
            Ok(f) => f,
            Err(e) => {
                self.say(
                    &tr_args("no-file", &[("folder", Arg::from(lbf_i18n::ltr(&dir.display().to_string()))), ("error", Arg::from(io_text(e)))]),
                    TextColor::Bad,
                );
                return;
            }
        };
        self.stop_playing(w);
        let shared = Arc::new(Shared::default());
        let (s2, sys, h) = (Arc::clone(&shared), self.s.system_audio, w.handle());
        let dev = self.device_id();
        self.worker = Some(std::thread::spawn(move || {
            let _com = lbf_win::com::ComGuard::sta();
            let r = capture::record(file, sys, dev.as_deref(), &s2);
            h.post(MSG_DONE, r);
        }));
        self.shared = Some(shared);
        self.current = Some(path);
        self.marks.clear();
        self.live.clear();
        self.show_marks();
        self.say("", TextColor::Muted);
        w.set_timer(TIMER_UI, 100);
        self.sync(w);
        self.redraw_wave();
    }

    /// The recording is over, by the button or by itself.
    fn recorded(&mut self, w: Win, r: Done) {
        w.kill_timer(TIMER_UI);
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
        self.shared = None;
        self.ui().level.set_progress(0);
        let Some(p) = self.current.take() else { return };
        let error = r.trouble.map(|e| [("error", Arg::from(e))]);
        if r.frames == 0 {
            // Nothing came: the file is ours and empty. The recording before it stays on the screen.
            let _ = std::fs::remove_file(&p);
            let _ = std::fs::remove_file(marks_file(&p));
            self.ui().time.set_text(&num(fmt_time(0.0, true)));
            match self.last.clone() {
                Some((p, secs)) => self.open(w, p, secs),
                None => {
                    self.marks.clear();
                    self.show_marks();
                    self.sync(w);
                }
            }
            if let Some(e) = error {
                self.say(&tr_args("rec-failed", &e), TextColor::Bad);
            }
            return;
        }
        let secs = r.frames as f64 / RATE as f64;
        self.ui().time.set_text(&num(fmt_time(secs, true)));
        self.open(w, p, secs);
        match error {
            Some(e) => self.say(&tr_args("rec-ended", &e), TextColor::Bad),
            None => self.say(&tr("saved-wav"), TextColor::Ok),
        }
    }

    /// Shows a recording: its waveform and markers, with an empty trim range.
    fn open(&mut self, w: Win, p: PathBuf, secs: f64) {
        self.marks = std::fs::read_to_string(marks_file(&p)).map(|t| t.lines().filter_map(parse_time).collect()).unwrap_or_default();
        self.show_marks();
        self.ui().from.set_text("");
        self.ui().to.set_text("");
        self.peaks.clear();
        self.last = Some((p, secs));
        self.load_peaks(w);
        self.redraw_wave();
        self.sync(w);
    }

    /// Before the program ends: closes the recording properly and drops an unfinished export.
    fn finish(&mut self) {
        self.stop();
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
        if let Some((t, cancel)) = self.saving.take() {
            cancel.store(true, Ordering::Relaxed);
            let _ = t.join();
        }
    }

    fn stop(&mut self) {
        if let Some(s) = &self.shared {
            s.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Saves a range of `src` as `dst` in the background.
    fn save_as(&mut self, w: Win, src: PathBuf, from: f64, to: Option<f64>, dst: PathBuf, f: Format) {
        self.say(&tr("saving"), TextColor::Muted);
        let (h, cancel) = (w.handle(), Arc::new(AtomicBool::new(false)));
        let flag = Arc::clone(&cancel);
        let t = std::thread::spawn(move || {
            let _com = lbf_win::com::ComGuard::sta();
            let r = encode::save(&src, from, to, &dst, f, &flag).map(|_| dst);
            h.post(MSG_SAVED, r);
        });
        self.saving = Some((t, cancel));
        self.sync(w);
    }

    fn device_id(&self) -> Option<String> {
        if self.s.system_audio { self.s.out_device.clone() } else { self.s.mic_device.clone() }
    }

    fn device_label(&self) -> String {
        let name = self.device_id().and_then(|id| capture::devices(self.s.system_audio).into_iter().find(|d| d.0 == id).map(|d| d.1));
        format!("{} ▾", name.unwrap_or_else(|| tr("device-default")))
    }

    fn load_peaks(&self, w: Win) {
        let Some((p, _)) = self.last.clone() else { return };
        let h = w.handle();
        std::thread::spawn(move || {
            if let Ok(pk) = encode::peaks(&p, PEAK_BUCKETS) {
                h.post(MSG_PEAKS, (p, pk));
            }
        });
    }

    /// Seconds covered by the waveform, and the trim range typed in the boxes.
    fn span(&self) -> (f64, f64, f64) {
        let total = self.last.as_ref().map(|l| l.1).unwrap_or(0.0);
        let Some(ui) = &self.ui else { return (total, 0.0, 0.0) };
        let from = parse_time(&ui.from.text()).unwrap_or(0.0);
        let to = parse_time(&ui.to.text()).filter(|t| *t > 0.0).unwrap_or(total);
        (total, from, to)
    }

    fn draw_wave(&self, dis: &DRAWITEMSTRUCT) {
        let pal = lbf_ui::theme::palette();
        let rc = dis.rcItem;
        let (wd, ht) = (rc.right - rc.left, rc.bottom - rc.top);
        if wd <= 0 || ht <= 0 {
            return;
        }
        let rtl = lbf_i18n::is_rtl();
        // Time runs left to right even in a mirrored (RTL) window.
        let vx = |x: i32| if rtl { wd - 1 - x } else { x };
        let mid = ht / 2;
        let blend = |a: COLORREF, b: COLORREF, t: u32| {
            let c = |s: u32| ((a.0 >> s & 255) * (100 - t) + (b.0 >> s & 255) * t) / 100;
            COLORREF(c(0) | c(8) << 8 | c(16) << 16)
        };
        // Column → (min, max) in -1..1.
        let cols: Vec<(f32, f32)> = if self.recording() {
            let n = self.live.len();
            (0..if n == 0 { 0 } else { wd as usize })
                .map(|x| {
                    let a = x * n / wd as usize;
                    let s = &self.live[a..((x + 1) * n / wd as usize).max(a + 1).min(n)];
                    let m = s.iter().copied().max().unwrap_or(0) as f32 / 1000.0;
                    (-m, m)
                })
                .collect()
        } else if !self.peaks.is_empty() {
            let n = self.peaks.len();
            (0..wd as usize)
                .map(|x| {
                    let (a, b) = (x * n / wd as usize, ((x + 1) * n / wd as usize).max(x * n / wd as usize + 1).min(n));
                    let s = &self.peaks[a..b];
                    (s.iter().map(|p| p.0).min().unwrap_or(0) as f32 / 32768.0, s.iter().map(|p| p.1).max().unwrap_or(0) as f32 / 32768.0)
                })
                .collect()
        } else {
            vec![]
        };
        // SAFETY: drawing into the DC the control gave us; GDI objects are deleted after use.
        unsafe {
            let dc = dis.hDC;
            let bg = CreateSolidBrush(pal.ctl_bg);
            FillRect(dc, &rc, bg);
            let _ = DeleteObject(HGDIOBJ(bg.0));
            let (total, from, to) = self.span();
            if total > 0.0 && !self.recording() && (from > 0.0 || to < total) {
                let xa = (from / total * wd as f64) as i32;
                let xb = (to / total * wd as f64) as i32;
                let (l, r) = (vx(xa).min(vx(xb)), vx(xa).max(vx(xb)));
                let sel = CreateSolidBrush(blend(pal.ctl_bg, pal.accent, 25));
                FillRect(dc, &RECT { left: rc.left + l, top: rc.top, right: rc.left + r + 1, bottom: rc.bottom }, sel);
                let _ = DeleteObject(HGDIOBJ(sel.0));
            }
            let pen = CreatePen(PS_SOLID, 1, if self.recording() { pal.bad } else { pal.accent });
            let old = SelectObject(dc, HGDIOBJ(pen.0));
            let _ = MoveToEx(dc, rc.left, rc.top + mid, None);
            let _ = LineTo(dc, rc.right, rc.top + mid);
            for (x, (lo, hi)) in cols.iter().enumerate() {
                let x = rc.left + vx(x as i32);
                let _ = MoveToEx(dc, x, rc.top + mid - (hi * mid as f32) as i32, None);
                let _ = LineTo(dc, x, rc.top + mid - (lo * mid as f32) as i32 + 1);
            }
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(pen.0));
            let span = if self.recording() { self.elapsed() } else { total };
            if span > 0.0 {
                let mp = CreatePen(PS_SOLID, 2, pal.ok);
                let old = SelectObject(dc, HGDIOBJ(mp.0));
                for m in &self.marks {
                    let x = rc.left + vx((m / span * wd as f64) as i32);
                    let _ = MoveToEx(dc, x, rc.top, None);
                    let _ = LineTo(dc, x, rc.bottom);
                }
                SelectObject(dc, old);
                let _ = DeleteObject(HGDIOBJ(mp.0));
            }
        }
    }

    fn redraw_wave(&self) {
        if let Some(ui) = &self.ui {
            // SAFETY: plain invalidate of our own control.
            unsafe {
                let _ = InvalidateRect(Some(ui.wave.0), None, false);
            }
        }
    }

    /// Click on the waveform: set the start (Shift: the end) of the trim range; double-click clears it.
    fn wave_click(&self, double: bool) {
        let Some(ui) = &self.ui else { return };
        if self.recording() || self.last.is_none() {
            return;
        }
        if double {
            ui.from.set_text("");
            ui.to.set_text("");
            self.redraw_wave();
            return;
        }
        let mut pt = POINT::default();
        let mut rc = RECT::default();
        // SAFETY: plain queries on our own control.
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(ui.wave.0, &mut pt);
            let _ = GetClientRect(ui.wave.0, &mut rc);
        }
        let wd = (rc.right - rc.left).max(1);
        // ScreenToClient already mirrors in RTL; undo it so time runs left to right like the drawing.
        let x = if lbf_i18n::is_rtl() { wd - 1 - pt.x } else { pt.x };
        let (total, _, _) = self.span();
        let t = fmt_time(x.clamp(0, wd) as f64 / wd as f64 * total, true);
        // SAFETY: plain key-state query.
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        if shift {
            ui.to.set_text(&t)
        } else {
            ui.from.set_text(&t)
        }
        // Changes made here are not reported by the boxes (`EN_CHANGE`) while this runs.
        self.redraw_wave();
    }

    fn elapsed(&self) -> f64 {
        self.shared.as_ref().map(|s| s.frames.load(Ordering::Relaxed) as f64 / RATE as f64).unwrap_or(0.0)
    }
}

impl Handler for App {
    fn on_create(&mut self, w: Win) {
        let time = Ctl::label(w, ID_TIME, "0:00.0");
        time.set_font_kind(w.dpi(), FontKind::Heading);
        let marks = Ctl::edit(w, ID_MARKS, "", EditOpts { multiline: true, readonly: true, mono: false });
        let from = Ctl::edit(w, ID_FROM, "", EditOpts::default());
        from.set_cue("0:00");
        from.set_ltr();
        let to = Ctl::edit(w, ID_TO, "", EditOpts::default());
        to.set_cue(&tr("to-end"));
        to.set_ltr();
        let level = Ctl::progress(w, ID_LEVEL);
        self.ui = Some(Ui {
            mic: Ctl::button(w, ID_MIC, &tr("source-mic")),
            system: Ctl::button(w, ID_SYSTEM, &tr("source-system")),
            device: Ctl::button(w, ID_DEVICE, ""),
            wave: Ctl::raw(w, "STATIC", "", WAVE_STYLE, 0, ID_WAVE),
            folder: Ctl::button(w, ID_FOLDER, &tr("folder")),
            open: Ctl::button(w, ID_OPEN, &tr("open-folder")),
            time,
            state: Ctl::label(w, ID_STATE, ""),
            level,
            record: Ctl::default_button(w, ID_RECORD, &tr("record")),
            pause: Ctl::button(w, ID_PAUSE, &tr("pause")),
            mark: Ctl::button(w, ID_MARK, &tr("marker")),
            marks,
            last: Ctl::label(w, ID_LAST, ""),
            from_l: Ctl::label(w, ID_FROM_L, &tr("trim-from")),
            from,
            to_l: Ctl::label(w, ID_TO_L, &tr("trim-to")),
            to,
            format: Ctl::button(w, ID_FORMAT, ""),
            save: Ctl::button(w, ID_SAVE, &tr("save-as")),
            play: Ctl::button(w, ID_PLAY, &tr("play")),
            show: Ctl::button(w, ID_SHOW, &tr("show")),
            status: Ctl::label(w, ID_STATUS, ""),
        });
        self.show_marks();
        self.sync(w);
    }

    fn layout(&mut self, w: Win, client: Rect) {
        let Some(ui) = &self.ui else { return };
        let mut f = Flow::new(client, w.dpi(), 14, 8);
        let lh = f.line_h();
        f.place_auto(&ui.mic);
        f.place_auto(&ui.system);
        f.place(&ui.device, (f.right - f.x - ui.folder.preferred_width() - ui.open.preferred_width() - f.s(48) - f.gap * 3).clamp(f.s(80), f.s(260)), lh);
        let rw = ui.folder.preferred_width() + ui.open.preferred_width() + f.s(48) + f.gap * 2;
        f.x = f.right - rw;
        f.place_auto(&ui.folder);
        f.place_auto(&ui.open);
        f.newline();
        f.y += f.s(4);
        let tw = f.s(170);
        f.place(&ui.time, tw, f.s(40));
        f.place_fill(&ui.state, f.s(40));
        f.newline();
        f.place_fill(&ui.level, f.s(10));
        f.newline();
        f.place_auto(&ui.record);
        f.place_auto(&ui.pause);
        f.place_auto(&ui.mark);
        f.newline();
        let bottom = lh * 4 + f.gap * 4 + f.s(10);
        let room = (client.h - f.y - bottom - f.gap).max(f.s(100));
        f.place_fill(&ui.wave, room * 3 / 5);
        f.newline();
        f.place_fill(&ui.marks, room - room * 3 / 5);
        f.newline();
        f.place_fill(&ui.last, lh);
        f.newline();
        f.place_auto(&ui.from_l);
        f.place_edit(&ui.from, f.s(80));
        f.place_auto(&ui.to_l);
        f.place_edit(&ui.to, f.s(80));
        f.place_auto(&ui.format);
        f.newline();
        f.place_auto(&ui.save);
        f.place_auto(&ui.play);
        f.place_auto(&ui.show);
        f.newline();
        f.place_fill(&ui.status, lh);
    }

    fn on_command(&mut self, w: Win, id: u16, code: u16) {
        match id {
            // Enter in the boxes of the trim range is not meant to start a recording (code 0 comes from the key, too).
            // SAFETY: plain query.
            ID_RECORD if [self.ui().from.0, self.ui().to.0].contains(&unsafe { GetFocus() }) => {}
            ID_RECORD => {
                if self.recording() {
                    self.stop();
                } else {
                    self.start(w);
                }
            }
            ID_MIC | ID_SYSTEM if !self.recording() => {
                self.s.system_audio = id == ID_SYSTEM;
                self.save_settings();
                self.sync(w);
            }
            ID_DEVICE if !self.recording() => {
                self.devices = capture::devices(self.s.system_audio);
                let cur = self.device_id();
                let mut items: Vec<Option<(u16, String)>> =
                    vec![Some((900, format!("{}{}", if cur.is_none() { "✓ " } else { "" }, tr("device-default")))), None];
                items.extend(
                    self.devices
                        .iter()
                        .enumerate()
                        .map(|(i, d)| Some((901 + i as u16, format!("{}{}", if cur.as_deref() == Some(&d.0) { "✓ " } else { "" }, d.1)))),
                );
                let refs: Vec<tray::MenuItem> = items.iter().map(|i| i.as_ref().map(|(id, s)| (*id, s.as_str()))).collect();
                if let Some(c) = tray::popup_menu(w.hwnd, &refs) {
                    let id = if c == 900 { None } else { self.devices.get((c - 901) as usize).map(|d| d.0.clone()) };
                    if self.s.system_audio {
                        self.s.out_device = id
                    } else {
                        self.s.mic_device = id
                    }
                    self.save_settings();
                    self.sync(w);
                }
            }
            ID_WAVE => self.wave_click(code == STN_DBLCLK as u16),
            ID_FROM | ID_TO if code == EN_CHANGE as u16 => self.redraw_wave(),
            ID_PAUSE => {
                if let Some(s) = &self.shared {
                    s.paused.fetch_xor(true, Ordering::Relaxed);
                }
                self.sync(w);
            }
            ID_MARK => {
                if self.recording() {
                    self.marks.push(self.elapsed());
                    self.show_marks();
                    self.save_marks();
                }
            }
            ID_FOLDER => {
                if let Some(p) = dialogs::pick_folder(Some(w.hwnd), &tr("folder")) {
                    self.s.folder = Some(p);
                    self.save_settings();
                }
            }
            ID_OPEN => {
                let d = self.folder();
                let _ = std::fs::create_dir_all(&d);
                let _ = lbf_win::process::open_with_shell(&d.to_string_lossy());
            }
            ID_FORMAT => {
                let items: Vec<Option<(u16, String)>> =
                    Format::ALL.iter().enumerate().map(|(i, f)| Some((900 + i as u16, tr(&format!("fmt-{}", f.ext()))))).collect();
                let refs: Vec<tray::MenuItem> = items.iter().map(|i| i.as_ref().map(|(id, s)| (*id, s.as_str()))).collect();
                if let Some(c) = tray::popup_menu(w.hwnd, &refs) {
                    self.s.format = (c - 900) as usize;
                    self.save_settings();
                    self.sync(w);
                }
            }
            ID_SAVE => {
                let Some((src, secs)) = self.last.clone() else { return };
                if self.saving.is_some() {
                    return;
                }
                let ui = self.ui();
                let (ft, tt) = (ui.from.text(), ui.to.text());
                let part = |t: &str| if t.trim().is_empty() { Some(None) } else { parse_time(t).map(Some) };
                let (Some(from), Some(to)) = (part(&ft), part(&tt)) else {
                    self.say(&tr("bad-time"), TextColor::Bad);
                    return;
                };
                let from = from.unwrap_or(0.0);
                if to.unwrap_or(secs) <= from {
                    self.say(&tr("empty-range"), TextColor::Bad);
                    return;
                }
                let f = Format::ALL[self.s.format.min(2)];
                let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let trimmed = from > 0.0 || to.is_some();
                let name = if trimmed { format!("{stem} ({}).{}", tr("trimmed"), f.ext()) } else { format!("{stem}.{}", f.ext()) };
                let (fname, fspec) = (tr(&format!("fmt-{}", f.ext())), format!("*.{}", f.ext()));
                let filter: [Filter; 1] = [(fname.as_str(), fspec.as_str())];
                let Some(dst) = dialogs::save_file(Some(w.hwnd), &tr("save-as"), &name, &filter, f.ext()) else { return };
                // A name typed with another known ending decides: no MP3 with WAV inside.
                self.save_as(w, src, from, to, dst.clone(), Format::of(&dst).unwrap_or(f));
            }
            ID_PLAY => {
                if self.playing {
                    self.stop_playing(w);
                } else if let Some((p, secs)) = &self.last {
                    self.playing = play(Some(p));
                    if self.playing {
                        w.set_timer(TIMER_PLAYED, (secs * 1000.0) as u32 + 500);
                    } else {
                        self.say(&tr("cannot-play"), TextColor::Bad);
                    }
                }
                self.sync(w);
            }
            ID_SHOW => {
                if let Some((p, _)) = &self.last {
                    lbf_win::fileinfo::reveal(p);
                }
            }
            _ => {}
        }
    }

    fn on_drop_files(&mut self, w: Win, files: Vec<PathBuf>) {
        // Drop a WAV to trim/convert it.
        if self.recording() {
            return;
        }
        if let Some(p) = files.into_iter().find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav"))) {
            match encode::WavSrc::open(&p) {
                Ok(s) => {
                    self.stop_playing(w);
                    self.open(w, p, s.secs());
                    self.say(&tr("wave-hint"), TextColor::Muted);
                }
                Err(e) => self.say(&e, TextColor::Bad),
            }
        }
    }

    fn on_timer(&mut self, w: Win, id: usize) {
        if id == TIMER_PLAYED {
            w.kill_timer(TIMER_PLAYED);
            self.playing = false;
            self.sync(w);
            return;
        }
        let Some(s) = self.shared.clone() else {
            w.kill_timer(TIMER_UI);
            return;
        };
        let ui = self.ui();
        ui.time.set_text(&num(fmt_time(self.elapsed(), true)));
        // Perceptual-ish meter: square root of the peak.
        let lvl = s.level.load(Ordering::Relaxed) as f64 / 1000.0;
        ui.level.set_progress((lvl.sqrt() * 1000.0) as u32);
        if !s.paused.load(Ordering::Relaxed) {
            self.live.push((lvl.sqrt() * 1000.0) as u16);
        }
        self.redraw_wave();
    }

    fn on_app(&mut self, w: Win, msg: u32, _wparam: WPARAM, lparam: LPARAM) {
        match msg {
            MSG_DONE => {
                // SAFETY: posted with Done.
                let r = unsafe { lbf_ui::post::take::<Done>(lparam) };
                self.recorded(w, r);
            }
            MSG_PEAKS => {
                // SAFETY: posted with (PathBuf, Vec<(i16, i16)>).
                let (p, pk) = unsafe { lbf_ui::post::take::<(PathBuf, Vec<(i16, i16)>)>(lparam) };
                if self.last.as_ref().is_some_and(|l| l.0 == p) {
                    self.peaks = pk;
                    self.redraw_wave();
                }
            }
            MSG_SAVED => {
                // SAFETY: posted with Result<PathBuf, String>.
                let r = unsafe { lbf_ui::post::take::<Result<PathBuf, String>>(lparam) };
                if let Some((t, _)) = self.saving.take() {
                    let _ = t.join();
                }
                match r {
                    Ok(p) => {
                        let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        self.say(&tr_args("exported", &[("name", Arg::from(lbf_i18n::ltr(&name)))]), TextColor::Ok);
                    }
                    Err(e) => self.say(&tr_args("save-failed", &[("error", Arg::from(e))]), TextColor::Bad),
                }
                self.sync(w);
            }
            _ => {}
        }
    }

    fn on_message(&mut self, _w: Win, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        // Windows shuts down and ends the program after this message.
        if msg == WM_ENDSESSION && wparam.0 != 0 {
            self.finish();
        }
        if msg == WM_DRAWITEM {
            // SAFETY: WM_DRAWITEM carries a DRAWITEMSTRUCT pointer.
            let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            if dis.CtlID == ID_WAVE as u32 {
                self.draw_wave(dis);
                return Some(LRESULT(1));
            }
        }
        None
    }

    fn on_close(&mut self, w: Win) -> bool {
        if self.saving.as_ref().is_some_and(|(t, _)| !t.is_finished()) && !dialogs::ask_yes_no(Some(w.hwnd), &tr("close-saving"), &tr("app-title")) {
            return false;
        }
        self.finish();
        play(None);
        true
    }
}
