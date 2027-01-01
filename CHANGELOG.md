# Changelog

## 0.1.0 — 2027-01-01

- WASAPI capture of the default microphone or system audio (loopback, silence-padded), straight to WAV with a crash-safe header.
- Pause/resume, markers (saved as a sidecar text file), live level meter.
- Trim by time range and save as WAV, M4A (AAC) or MP3 via Media Foundation; drop a WAV to trim/convert it; playback, show in folder.
- Device picker (any input, or any output for loopback; unplugged devices fall back to the default).
- Waveform: live while recording; afterwards with markers and the trim range; click / Shift+click / double-click to set it.
- Streaming export (no whole-file load); any 16-bit PCM WAV can be opened. Persian file names put the timestamp first so it
  is not shown reversed.
- English and Persian UI.
- Checked before the first release (2027-01-01), fixed:
  - a second recording started within the same second replaced the first one;
  - saving a trimmed part under the name of the original in other letter case replaced the original;
  - when the device was unplugged or the disk was full, the recording was reported as failed, its markers were lost and its end was missing;
  - closing the window while recording lost the markers; now each marker is saved at once. Shutting Windows down closes the file properly;
  - recordings above 4 GB (6 hours) were only readable up to 4 GB;
  - a slow disk could cause gaps in the sound; system audio got short silent gaps in long recordings, and hours of silence after sleep;
  - an empty or reversed range was saved as an empty file, and times like `nan` or `-5` were taken; "to 0" meant "to the end";
  - a chosen device that was unplugged made recording fail instead of falling back to the default device;
  - closing the window while saving left a broken partial file without a word; "Saving…" stayed there after an error;
  - compressed sound inside an extended WAV header is refused instead of being read as noise;
  - the level meter only reached a tenth of its width; a click on the waveform did not show the new range;
  - "Stop playing" stayed after the end; Enter in the trim boxes started a recording; errors were in English in the Persian UI.
- Not yet: mic + system mix, FLAC/Opus, global hotkey, noise suppression.
