# LBF Rec

**Record the microphone or whatever your PC is playing** — part of [LBF Tools](https://github.com/LBF-Tools).

[فارسی](README.fa.md)

- **Two sources:** a microphone, or system audio (WASAPI loopback — calls, streams, anything you hear); pick any
  input or output device, or follow the Windows default.
- **Record, pause, resume, stop** (Enter starts and stops); live time and level meter.
- **Markers** while recording; they are saved next to the file (`… .markers.txt`).
- Recordings are written straight to disk as WAV (48 kHz, 16-bit stereo) in *Music\LBF Rec* (or a folder you choose),
  and the file is kept playable every few seconds. A full disk or an unplugged device ends the recording but keeps it. After
  a crash, other programs may miss the last 3 seconds; dropped on this window, the file is complete. An existing recording
  is never replaced.
- **Long recordings:** above 4 GB (6 hours) the file becomes RF64, the large form of WAV. VLC, Audacity and LBF Rec read it;
  some other programs do not, so save it as M4A or MP3 for them.
- **Waveform:** see the recording build up live; afterwards click to set the start of the trim range, Shift+click for
  the end, double-click to clear. Markers show as lines.
- **Trim and convert:** save any range (`1:30` to `2:05`) as WAV, M4A (AAC) or MP3 using the encoders built into
  Windows, streaming (hour-long recordings need no extra memory); drop any 16-bit WAV file (mono or stereo)
  on the window to trim or convert it. M4A needs 44.1 or 48 kHz, MP3 32, 44.1 or 48 kHz.

## Install

Portable: download the zip from [Releases](https://github.com/LBF-Tools/lbf-rec/releases), extract it anywhere and run
`lbfrec.exe`. The program is not signed yet, so Windows SmartScreen may warn on first start; `SHA256SUMS` on the release
page lets you check the download.

## Uninstall

1. Close the program and delete the folder you extracted it to.
2. To delete your settings and data too, delete `%APPDATA%\LBF\rec` and `%LOCALAPPDATA%\LBF\rec`, as far as they exist. Your recordings are not in them and stay.

With a file named `portable` next to the program, its data is in the `data` folder there instead. Preferences shared by all LBF
tools are in `%APPDATA%\LBF\common.toml`.

[Code signing policy](https://github.com/LBF-Tools/.github/blob/main/CODE_SIGNING.md) · [Privacy](https://github.com/LBF-Tools/.github/blob/main/PRIVACY.md)

MIT License.
