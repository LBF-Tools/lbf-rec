# LBF Rec

**Record the microphone or whatever your PC is playing** — part of [LBF Tools](https://github.com/LBF-Tools).

[فارسی](README.fa.md)

- **Two sources:** a microphone, or system audio (WASAPI loopback — calls, streams, anything you hear); pick any
  input or output device, or follow the Windows default.
- **Record, pause, resume, stop** (Enter starts and stops); live time and level meter.
- **Markers** while recording; they are saved next to the file (`… .markers.txt`).
- Recordings are written straight to disk as WAV (48 kHz, 16-bit stereo) in *Music\LBF Rec* (or a folder you choose),
  with the header kept valid every few seconds — a crash never loses the recording.
- **Waveform:** see the recording build up live; afterwards click to set the start of the trim range, Shift+click for
  the end, double-click to clear. Markers show as lines.
- **Trim and convert:** save any range (`1:30` to `2:05`) as WAV, M4A (AAC) or MP3 using the encoders built into
  Windows, streaming (hour-long recordings need no extra memory); drop any 16-bit WAV file (mono or stereo, any rate)
  on the window to trim or convert it.

MIT License.
