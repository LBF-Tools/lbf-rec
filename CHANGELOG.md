# Changelog

## 0.1.0 — unreleased

- WASAPI capture of the default microphone or system audio (loopback, silence-padded), straight to WAV with a crash-safe header.
- Pause/resume, markers (saved as a sidecar text file), live level meter.
- Trim by time range and save as WAV, M4A (AAC) or MP3 via Media Foundation; drop a WAV to trim/convert it; playback, show in folder.
- Device picker (any input, or any output for loopback; unplugged devices fall back to the default).
- Waveform: live while recording; afterwards with markers and the trim range; click / Shift+click / double-click to set it.
- Streaming export (no whole-file load); any 16-bit PCM WAV can be opened. Persian file names put the timestamp first so it
  is not shown reversed.
- English and Persian UI.
- Not yet: mic + system mix, FLAC/Opus, global hotkey, noise suppression.
