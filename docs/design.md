# Design

Records every input of a Yamaha TF5 over USB to one file per channel: through ASIO on Windows, Core Audio on macOS and ALSA on
Linux. It is used live, for hours,
by volunteers. **A lost or damaged recording is the worst failure**; every choice below follows from that.

## Parts

| Module | Job | Platform |
|---|---|---|
| `capture` | Lock-free path from the audio callback to the engine: samples, gaps, overflow | all |
| `source` | What a driver looks like to the engine (`Source`), list and open by name | all |
| `asio` | Own ASIO host: `abi`, `registry`, `host`. No Steinberg SDK in the source or the binary | Windows |
| `coreaudio` | Core Audio HAL, not AUHAL. `names`, `positions` and `samples` are pure and tested everywhere | macOS |
| `alsa_input` | ALSA: `cards`, `pcm`, `stream`, `timeline`, `sample` | Linux |
| `positions` | Finds lost audio from the sample position and the clock; pure arithmetic | all |
| `sim` | "Test signal" source with 34 channels, for tests and for trying the window without a mixer | all |
| `engine` | Control thread, pump thread, encoder threads, takes, meters, disk guard, reconnect | all |
| `sink` | `TrackSink`: MP3 (LAME) and WAV / RF64 | all |
| `obs` | Optional: follow the recording of OBS through its WebSocket server | all |
| `settings`, `names` | Settings file, safe file names | all |
| `platform`, `disk` | Keep-awake, priorities, one copy per user, battery; free space and what a disk can take | all |
| `ui` | The window, written against `egui` only, so it is tested without a screen | all |
| `src/bin/gui` | `ntj-tf5-multicoder`: window, close and shutdown handling. `win`, `mac` and `linux` offer the same functions; `unix` is shared by the last two | all |
| `src/main.rs` | `ntj-tf5-multicoder-cli`: `drivers`, `probe`, `record` | all |
| `testdriver/` | A fake 34-channel ASIO driver (DLL) with faults on request. For tests only, never shipped | Windows |

## Threads

1. **Driver callback** (belongs to the driver; on Linux it is our own capture thread). Converts all inputs to `i32`, pushes one interleaved block into the ring, returns.
   No allocation, lock, file access, logging or panic.
2. **Control thread** (STA on Windows, owns the `Source`). All driver calls and the Windows message pump. Runs commands and the watchdog.
3. **Pump thread.** Drains the ring all the time (meters work without recording), computes peaks, hands chunks to the encoders.
4. **Encoder threads** (2 to 4). Each owns the sinks of its tracks. A slow disk fills the ring, not the callback.
5. **OBS thread**, only while the link is on. It can only send commands; its failure never reaches the recording.

## Rules of the audio path

- One ring carries whole blocks of all channels, so whatever is lost is lost on every track at the same place.
- The ring holds at least 10 seconds.
- Lost audio is measured, not guessed: a jump in the driver's sample position, or a full ring, becomes `gap_before` of the next
  block. The engine writes silence of exactly that length to every track, so that the tracks stay aligned, and counts it.
- What was lost after the last block of a take has no next block. It is counted at Stop, noted in `take.txt` as the missing end, and
  named in the reason of the end and in a warning. What is lost while the files are finished is not part of the take.
- The sample position is believed after three blocks that followed each other exactly, and a jump counts from half a buffer on: a
  driver that counts in its own way must never put silence into good audio. A jump that the clock clearly disproves (the audio would
  have come more than 50 ms or four buffers too early) adds no silence, but is noted and shown. A late callback never disproves one.
- What was delivered is compared with the clock every second. If it falls behind by more than 50 ms or four buffers for a whole
  second, audio is missing that the driver did not tell of: noted and shown, without silence. Up to 300 ppm of drift is followed.
- The engine measures the rate of every device over 10 s. Three times in a row more than 2 % off to the same side is a device that runs
  at another rate than it says (`Status::real_rate`): the window names both rates. It stays READY, since a false alarm must not stop a
  recording and the right rate in an editor repairs the files.
- Samples are `i32`, full scale, from the callback to the sink.

## Devices on every system

- Never assume 34 channels, a sample type or a buffer size: ask.
- Ask for 48000 Hz and read the rate back. Record at whatever rate the device then has (44100 and 48000; others are refused).
- The Yamaha comes first in the list, then `Dante Virtual Soundcard`; only these are opened unasked (`source::is_preferred`). Inputs
  that are built into a computer come last.
- On macOS and Linux a device that is off is not in the list. While the user has not chosen a driver, now or earlier, and no take runs
  or waits, the window lists the devices every 3 s on a thread of its own. It opens a preferred one if none is open or if it comes
  before the one that was opened unasked, never one that is only as good: a mixer that is away is not given up for Dante.
- A device runs when it delivers audio, not when it starts without an error. Until then it is `Opening` (or still `Lost`), and a take
  that is asked for waits.
- Device gone, rate change, or no block for 2 s while running: finish the files, close, open again (with a pause that grows to 5 s),
  and go on in a new take folder. The user sees it.
- The control thread shows a sign of life. After 10 s without one the window says that the recorder does not answer, and closing
  the program does not wait for the driver once the files are finished.

## ASIO (Windows)

- List names from the registry only; load only the driver that was chosen.
- Use the preferred buffer size. The panel of the driver changes it.
- Create inputs only; if the driver refuses, fails to start or starts but never calls back, add two silent outputs.
- Every loaded driver has callback functions of its own, from a fixed pool of 64. One that had to be left behind keeps them for ever,
  so it cannot reach the next stream. When all are used up the program asks to be started again.
- A driver that is registered without a threading model is loaded through the class factory of its DLL: COM would create it on the
  thread of the window and could not hand it over.
- A reset request in the first 5 s of a stream is ignored when rate, buffer size and channels are unchanged. Some drivers ask each
  time they are started, and would be opened again for ever.
- Files must be safe, and the lost device must be shown, before `stop`, `disposeBuffers` and `Release` are called: a driver may hang
  or crash there when the cable was pulled. An exception in any call from the control thread is caught (`guard.c`), and the object is
  left behind. Its DLL then stays loaded until the program ends, since its threads may still run.

## Core Audio (macOS)

- Without the permission for the microphone macOS delivers zeros and no error, which would be a silent recording. The permission is
  checked before a device is opened, and again whenever every input was exactly zero for 5 s.
- The input is read out of a ring that is addressed by the sample time, so a jump forward is exactly the missing audio. The arithmetic is
  that of ASIO (`positions`) with rules of its own: a jump counts from 2 frames on, the clock disproves one that would come more than
  20 ms or two buffers too early, and up to 1500 ppm of drift is followed. Audio that falls behind the clock without a jump is noted
  and shown.
- Callbacks and listeners point to a small gate that is never freed. The calls that end a stream run on a thread that is left behind
  after 3 s; the files are finished before that.
- Opened again after a change of rate, layout or format, an abnormal stop, and after the Mac slept. Listeners only set atomics.
- Devices with the same name get a mark from their UID.

## ALSA (Linux)

- The hardware device (`hw:`), never `default`: no resampling, no mixing down. The names come from `/proc/asound`, which opens nothing.
- 48000 Hz first, then 44100; the most channels at that rate; S32, S24, S24_3LE or S16. A period near 1024 frames and a buffer of up
  to 1 s.
- The device keeps running when its buffer is full. Only the oldest audio is lost, and the count of the device says how much.
- After an error or a sleep of the computer the loss is measured by the clock.
- Devices with the same name are told apart by their USB socket. When a second one comes during a recording, the first is opened again.
  When only the second one is there, it is taken: it cannot be told from a mixer that was moved to another socket.
- `stop` takes the writer away first and waits at most 2 s for the device to close.

## Takes and files

- `<folder>/2026-12-25 09-00-12/01 CH 01.mp3`, one file per ticked channel, plus `take.txt` (start, driver, rate, tracks, every
  gap and event, reason of the stop). It has room for 2000 events and, apart from them, for 2000 losses; failed files are always
  listed. A leap in the driver's count is noted once in 10 s. A folder or file that exists is never overwritten.
- MP3: mono, constant bitrate, 192 kbps by default (128, 160, 192, 256, 320). All tracks have the same encoder delay, so they line up.
- WAV: mono, 24 bit. The header is correct on disk every 2 seconds; above 4 GB it becomes RF64.
- After a crash or power cut everything up to the last seconds plays. Data is flushed to the disk about every 10 s, not by the encoders.
- One failed track does not stop the others. When all fail after the take had worked, the disk may be gone for a moment: the engine
  tries again, the first time at once and then with a growing pause, in a new folder.
- A disk that is stuck costs memory first (up to 256 MB, about 40 s), then the ring, then audio. The window says so from the
  control thread's own counts (`Status::writing`), because the pump stands still with the disk. `take.txt` has its own thread, so
  that a line in it never holds up the pump or the control thread.
- FAT32 has no files above 4 GB: the window warns when WAV is chosen. A take that runs into the limit goes on in a new folder.
- Files are open for others to read, not to delete or rename.
- No start below 1 GB of free space, and none in a folder that cannot be written to. The window says it before Record is pressed:
  it asks the system for the right to make a folder, and on Windows, where that is refused, tries it. What a protection program
  blocks may show only when Record is pressed. A take ends cleanly below 500 MB.
- A start from OBS waits until the disk is right. One that fails anyway is `waiting` and tried again with a growing pause; Stop, by OBS
  or the user, ends that.
- The computer and its screen do not go to sleep while recording. The window warns when it runs on its battery.

## OBS link

Off by default; the program never needs OBS. It is a client of obs-websocket 5 (OBS 28 or later, port 4455, password).

| Event | Action |
|---|---|
| OBS starts recording | Start a take, unless one is running |
| OBS stops recording | Stop the take **only if OBS started it**, also one that waits or whose files are being finished after a loss |
| OBS pauses | Nothing; recording goes on |
| Connection lost, OBS closed | Recording goes on; warn; reconnect with a growing pause |
| Connected, and OBS is already recording | Start a take, unless the user stopped one during this OBS recording |
| Connected again, and the recording of OBS is younger than the loss of the link | A new recording: start a take |
| User presses Record or Stop | Always wins; OBS does not start again what the user stopped |

The recorder never starts or stops OBS. It does not follow the stream.

## Window

Record / Stop, elapsed time, state in words; a strip per input with meter, peak hold, clip mark, name and tick; **Tick all** and
**Untick all** with a count ("32 of 34 channels will be recorded"); settings; health line (time left on the disk, lost audio,
device, OBS). Inputs 1 to 32 are ticked at first start. Ticks, names and settings are locked while recording and remembered.
With nothing ticked, Record is disabled and says why. Closing while recording asks first.

The state words come from the engine's status only, never from a guess: a take that waits for the mixer or the disk is
`Status::waiting`, one whose files are being finished `Status::finishing`, a disk that takes nothing `Status::writing`, a recorder
that hangs or died is `Status::health`. The test signal has a red line and is never remembered as the driver.

The window failing does not end a take. It is opened again up to three times, which helps when only the graphics driver failed.
When the display itself was lost, or after a panic, the libraries cannot make another window in the same process. Then a dialog of
the system stands in for it (`outlive_window`): it says whether the recording goes on, waits or is stuck, is replaced when that
changes, and a last one says that the recording has ended and why. Only OK in it stops the take, and Cancel is the default (KDE
asks a second time, since its exit code for OK is also that of a lost display). A dialog that fails or cannot be shown is no
answer: it is tried again every few seconds, so on Linux it appears when the display is back. OBS is not followed without the
window.

## Ending the program

The engine is not owned by the window, so the files can be finished from outside it, on any thread.

- Windows: shut down and log off are held up while a take runs, and finish the files if they happen anyway.
- macOS: winit does not answer `applicationShouldTerminate`, so it is added. While a take runs, Quit, log out and shut down are refused
  and the window asks.
- macOS and Linux: SIGTERM, SIGINT and SIGHUP finish the files and end the program without a question. SIGHUP does nothing when it was
  ignored at the start, as under `nohup`; this holds for the command line program too.
- A library may call `exit`. On Linux Xlib does so when the display is gone: a take then goes on inside `exit`, with the dialog
  in place of the window. On macOS AppKit does so when the user quits: the files are finished.
- One copy per user: a mutex on Windows, a lock on `in-use.lock` beside the settings elsewhere. A crash leaves nothing locked.

## Settings

Settings that could not be read are never written over: the old file is kept beside the new one.

## Not in this version

Playback, mixing, editing, reading channel names from the console, code signing and notarising, Linux on ARM.
