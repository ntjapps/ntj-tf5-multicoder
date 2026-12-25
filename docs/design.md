# Design

Records every input of a Yamaha TF5 (USB, through its ASIO driver) to one file per channel. It is used live, for hours,
by volunteers. **A lost or damaged recording is the worst failure**; every choice below follows from that.

## Parts

| Module | Job | Platform |
|---|---|---|
| `capture` | Lock-free path from the audio callback to the engine: samples, gaps, overflow | all |
| `source` | What a driver looks like to the engine (`Source`), list and open by name | all |
| `asio` | Own ASIO host: `abi`, `registry`, `host`. No Steinberg SDK in the source or the binary | Windows |
| `sim` | "Test signal" source with 34 channels, for tests and for trying the window without a mixer | all |
| `engine` | Control thread, pump thread, encoder threads, takes, meters, disk guard, reconnect | all |
| `sink` | `TrackSink`: MP3 (LAME) and WAV / RF64 | all |
| `obs` | Optional: follow the recording of OBS through its WebSocket server | all |
| `settings`, `names`, `platform` | Settings file, safe file names, keep-awake / disk space / priorities | all |
| `ui` | The window, written against `egui` only, so it is tested on Linux | all |
| `src/bin/gui` | `ntj-tf5-multicoder.exe`: window, close and shutdown handling | Windows |
| `src/main.rs` | `ntj-tf5-multicoder-cli.exe`: `drivers`, `probe`, `record` | all |
| `testdriver/` | A fake 34-channel ASIO driver (DLL) with faults on request. For tests only, never shipped | Windows |

## Threads

1. **Driver callback** (belongs to the driver). Converts all inputs to `i32`, pushes one interleaved block into the ring, returns.
   No allocation, lock, file access, logging or panic.
2. **Control thread** (STA, owns the `Source`). All driver calls and the Windows message pump. Runs commands and the watchdog.
3. **Pump thread.** Drains the ring all the time (meters work without recording), computes peaks, hands chunks to the encoders.
4. **Encoder threads** (2 to 4). Each owns the sinks of its tracks. A slow disk fills the ring, not the callback.
5. **OBS thread**, only while the link is on. It can only send commands; its failure never reaches the recording.

## Rules of the audio path

- One ring carries whole blocks of all channels, so whatever is lost is lost on every track at the same place.
- The ring holds at least 10 seconds.
- Lost audio is measured, not guessed: a jump in the driver's sample position, or a full ring, becomes `gap_before` of the next
  block. The engine writes silence of exactly that length to every track, so that the tracks stay aligned, and counts it.
- The sample position is believed only while it is exact, and a jump counts from half a buffer on: a driver that counts in its
  own way must never put silence into good audio. Many losses in a row are believed while they agree with the clock. A good count
  that leaps in another way adds no silence, but is noted and shown.
- Samples are `i32`, full scale, from the callback to the sink.

## Driver

- List names from the registry only; load only the driver that was chosen. Preferred: a name that starts with
  `Yamaha Steinberg USB`, then `Dante Virtual Soundcard`.
- Never assume 34 channels, a sample type or a buffer size: ask. Use the preferred buffer size. The panel of the driver changes it.
- Ask for 48000 Hz and read the rate back. Record at whatever rate the driver then reports (44100 and 48000; others are refused).
- Create inputs only; if the driver refuses, or starts but never calls back, add two silent outputs.
- A driver that is registered without a threading model is loaded through the class factory of its DLL: COM would create it on the
  thread of the window and could not hand it over.
- Reset request, rate change, or no callback for 2 s while running: finish the files, close, open again (with a pause that grows
  to 5 s), and go on in a new take folder. The user sees it.
- A reset request in the first 5 s of a stream is ignored when rate, buffer size and channels are unchanged. Some drivers ask each
  time they are started, and would be opened again for ever.
- Files must be safe, and the lost device must be shown, before `stop`, `disposeBuffers` and `Release` are called: a driver may hang
  or crash there when the cable was pulled. An exception in them is caught (`guard.c`), and the object is left behind.
- The control thread shows a sign of life. After 10 s without one the window says that the recorder does not answer, and closing
  the program does not wait for the driver once the files are finished.

## Takes and files

- `<folder>/2026-12-25 09-00-12/01 CH 01.mp3`, one file per ticked channel, plus `take.txt` (start, driver, rate, tracks, every
  gap and event, reason of the stop). A folder or file that exists is never overwritten.
- MP3: mono, constant bitrate, 192 kbps by default (128, 160, 192, 256, 320). All tracks have the same encoder delay, so they line up.
- WAV: mono, 24 bit. The header is correct on disk every 2 seconds; above 4 GB it becomes RF64.
- After a crash or power cut everything up to the last seconds plays. Data is flushed to the disk about every 10 s, not by the encoders.
- One failed track does not stop the others. When all fail after the take had worked, the disk may be gone for a moment: the engine
  tries again with a growing pause, in a new folder.
- A disk that is stuck costs memory first (up to 256 MB, about 40 s), then the ring, then audio.
- Files are open for others to read, not to delete or rename.
- No start below 1 GB of free space; a take ends cleanly below 500 MB.
- The PC and its screen do not go to sleep while recording. The window warns when the PC runs on its battery.

## OBS link

Off by default; the program never needs OBS. It is a client of obs-websocket 5 (OBS 28 or later, port 4455, password).

| Event | Action |
|---|---|
| OBS starts recording | Start a take, unless one is running |
| OBS stops recording | Stop the take **only if OBS started it** |
| OBS pauses | Nothing; recording goes on |
| Connection lost, OBS closed | Recording goes on; warn; reconnect with a growing pause |
| Connected, and OBS is already recording | Start a take, unless the user stopped one during this OBS recording |
| User presses Record or Stop | Always wins; OBS does not start again what the user stopped |

The recorder never starts or stops OBS. It does not follow the stream.

## Window

Record / Stop, elapsed time, state in words; a strip per input with meter, peak hold, clip mark, name and tick; **Tick all** and
**Untick all** with a count ("32 of 34 channels will be recorded"); settings; health line (time left on the disk, lost audio,
device, OBS). Inputs 1 to 32 are ticked at first start. Ticks, names and settings are locked while recording and remembered.
With nothing ticked, Record is disabled and says why. Closing while recording asks first.

The state words come from the engine's status only, never from a guess: a take that waits for the mixer or the disk is
`Status::waiting`, a recorder that hangs or died is `Status::health`. The window failing does not end a take: it is opened again. The
test signal has a red line and is never remembered as the driver.

## Not in this version

Playback, mixing, editing, macOS or Linux audio input, reading channel names from the console, code signing.
