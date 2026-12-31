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
| `engine` | `control`: device, commands, disk guard, reconnect, and in `control/check` the check. `pump`: ring to queues, meters. `take`: a take and its one or two folders. `queue`: what waits for the encoders. `destination`: one folder with its files | all |
| `check` | The check before a service: reads its files back, judges what was found (`judge`, pure), deletes its files | all |
| `sink` | `TrackSink`: MP3 (LAME) and WAV / RF64 | all |
| `obs` | Optional: follow the recording of OBS through its WebSocket server | all |
| `alert` | Tells people who do not look at the window: `judge` decides (pure), then a message of the system, a tone, a phone | all |
| `settings`, `names` | Settings file, safe file names | all |
| `platform`, `disk` | Keep-awake, priorities, one copy per user, battery; free space and what a disk can take | all |
| `ui` | The window, written against `egui` only, so it is tested without a screen | all |
| `src/bin/gui` | `ntj-tf5-multicoder`: window, close and shutdown handling. `win`, `mac` and `linux` offer the same functions; `unix` is shared by the last two | all |
| `src/main.rs` | `ntj-tf5-multicoder-cli`: `drivers`, `probe`, `check`, `record` | all |
| `testdriver/` | A fake 34-channel ASIO driver (DLL) with faults on request. For tests only, never shipped | Windows |

## Threads

1. **Driver callback** (belongs to the driver; on Linux it is our own capture thread). Converts all inputs to `i32`, pushes one interleaved block into the ring, returns.
   No allocation, lock, file access, logging or panic.
2. **Control thread** (STA on Windows, owns the `Source`). All driver calls and the Windows message pump. Runs commands and the watchdog.
3. **Pump thread.** Drains the ring all the time (meters work without recording), computes peaks, hands chunks to the encoders.
4. **Threads of a folder.** One makes the folder and the files, waits for the others at the end and completes `take.txt`; 2 to 4
   encoder threads each own the sinks of their tracks; one flushes, one writes `take.txt`. No other thread touches the files of a
   take. A slow disk fills the ring, not the callback.
5. **Check threads.** One reads the files of a check back, judges and deletes them; one per folder deletes those of a check that was
   broken off. Neither the control thread nor the window waits for them.
6. **OBS thread**, only while the link is on. It can only send commands; its failure never reaches the recording.
7. **Alert threads**: one reads the engine's status 5 times a second and decides, and one for each way, since each may hang. They only
   read; a panic in them is caught. They start before the window and do not end with it.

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
- A disk that is stuck costs memory first (up to 256 MB, at most 30 s), then the ring, then audio. The window says so from the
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

## Safety copy

Off by default (`Settings::copy_folder`, `--copy`). A take then has two folders on two disks, and neither may hold up the other.

- Each folder has its own files, encoders, `take.txt` and state. Only the chunks in memory are shared, so that a second folder needs
  hardly more. MP3 is encoded twice, on purpose: an error in one encoder or file stays there.
- **One folder that works**: everything as without a copy. A stuck disk fills the memory, then the ring, and then audio is lost and told.
- **Two folders that work**: when the queue of one is full and the other has room, the full one is given up. The pump goes on with
  the other without a pause, so nothing is lost. When both are full it waits for the first that gets room. This holds for the main
  folder as for the copy.
- What a folder that was given up still has in memory is finished on its own threads. It counts as waiting: when the other folder
  needs the memory, the newest chunks of the one that was given up are dropped, but only those that the other one has. A folder
  that joined late does not have the older ones: only then may up to twice the usual memory be in use. `take.txt` says that such a
  folder was given up.
- A folder that failed or was given up is tried again with a growing pause (5 s to 60 s), in a new folder, whose `take.txt` says
  where in the take it begins. It is not tried while threads of the last attempt still hang on that disk.
- A take begins with one folder. The other gets 1 s to be ready too, so that both begin at the same sample; later it joins as after
  a pause.
- The disk guard (1 GB to start, 500 MB to end) counts for each disk. The take ends when no folder is left, and is then tried again
  as any take, unless both disks are full.
- Stop waits as long as it takes until one folder is finished, then 30 s more for the other; 2 s when the take goes on after the
  loss of the device or when OBS stopped it, since the next recording of OBS may begin at any moment. A folder that the pump gave
  up after Stop does not count as finished. What is not finished then is named (`TakeSummary::unfinished`, `Status::unfinished`),
  also before the window closes and after a stop without a window, and goes on in the background while the program runs. An
  operating system may keep the process until such a disk answers. The claim "one copy per user" is therefore given back as soon as
  the device is closed (`release_driver`): the program can be started again and records to the other disk.
- What is only in the memory of the last folder that works is lost if its disk never answers again. A folder that joins then has the
  audio from the place where the queue was full.
- The same folder twice is refused. Two folders on the same volume (device number, on Windows the name of the volume) only get a
  warning. Two partitions of one disk are not noticed.
- With one of two disks the window says **READY, BUT ONLY ONE DISK**, and while recording names the disk that is not written to
  (`TakeStatus::disks`). Free time is that of the fuller disk. Two folders fill it twice as fast unless their volumes are known to
  differ: the thread of a folder asks for its volume (`DiskStatus::volume`). The check, the window and the alerts count alike.
- 34 tracks as MP3 with 192 kbit/s took 14 % of one core of a server processor, with a copy 25 %.

## Check before a service

**Check (1 minute)** in the window and `check` in the command line program: a real recording of the ticked channels, with the present
settings, through the same path as a take and to every folder of it. It is never a take: `Status::check` and `Status::last_check` are
its own, its folders are called `Check 2026-12-25 09-00-12`, the window says **CHECKING**, and OBS neither starts nor stops it.

- **It gives way at once.** Record, a start from OBS, another device and the end of the program break it off, at any stage. The
  control thread never waits for a disk of a check: its folders are opened without waiting, its queues are closed, which frees the
  pump, and a thread per folder deletes the files when their encoders let go of them. A take may use the folder of a check that is
  still being finished, but not a disk that hangs. A disk that kept up until then is only called stuck after 30 s.
- It begins only when 1 GB is still free after it, on one disk for both folders: its files must never be the reason why a take is
  refused.
- A folder of a check that fails is not tried again: one failure is what the check is for.
- It ends after the length of audio that was asked for, or 15 s later if the device delivers too little.
- The engine only measures (`CheckTake`). `Checker` reads every file back on its own thread, asks for the disks, and `judge` makes a
  point of each fact: good, not known, look at this, or bad. The worst one is the result. **ALL GOOD needs every point to be good**; what
  could not be found out is never good. Files that are not read back within 60 s are
  not known.
- Points: the device and its rate (measured against the clock, from 10 s on), lost audio, the files (all there, readable, of exactly
  the length that was written), how far a disk was behind (2 s: look, 8 s: bad), room for 3 hours, channels without any signal
  (-120 dBFS) or with hardly any (-50 dBFS), clipped channels, battery, sleep, the safety copy, OBS if its link is on.
  No safety copy is good, since it is a choice, but the report says so. The test signal is bad.
- MP3 is read frame by frame and compared with the length in its Info tag; the sound itself is not decoded. The files were flushed
  to the disk before, but the system may answer from its memory: reading back finds what was written wrongly, not a worn disk.
- Its files are deleted when all is good or when nobody waits for the report: only the names that the check made, and a folder only when it
  is empty then. Otherwise they stay and the report says where.
- The report stays, with its age, until it is closed or a take begins, and says when the settings or the device have changed since then.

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
**Untick all** with a count ("32 of 34 channels will be recorded"); settings; health line (time left on the disk, both folders, lost audio,
device, OBS). Inputs 1 to 32 are ticked at first start. Ticks, names and settings are remembered, and locked while recording and during
a check, except the settings of the alerts.
With nothing ticked, Record is disabled and says why. Closing while recording asks first; a check is no reason to ask.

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

## Alerts

Told while a take runs or waits, when it ended by itself, or when its files stay unfinished; never else while idle, and never what
the user did.

| Level | Trouble |
|---|---|
| Alarm | Mixer gone, take cannot be started, interrupted or ended by itself, audio lost, disk stuck, files failed, recorder hangs or died, no signal on any channel (any more, or since the start), OBS records and this program does not |
| Notice | Disk full within 30 minutes, battery, a ticked channel without a signal any more for 90 s, only one of two disks still has everything (for 10 s), files that are not finished 15 s after the end of a take, or on one disk 15 s after nobody waits for it any more (`Status::unfinished`), whoever ended it |

- A state must last (2 s for the mixer and the disk, 10 s for OBS); audio that is lost is told at once. A take that broke off and went
  on within that time is told as interrupted, since audio is missing.
- One alert per trouble; again after 5 minutes, then 10, 20 and so on. "All is well again" once, when a take has run well for 30 s; that
  time doubles up to 10 minutes, so that a loose plug does not flood a phone.
- The window adds what only it knows (`Facts`) and flashes its icon. Facts older than 5 s do not count: the window has failed. The
  signal of the channels and OBS are not watched then. The program ends only after the last alerts are out, or 20 s.
- A track that failed in one of two folders is a matter of "one disk"; it is "not recorded" only when no folder has it
  (`TakeStatus::nowhere`). A check is no recording and gives no alerts.
- **Message of the system.** Balloon of an icon beside the clock on Windows, `osascript` on macOS (an app without a signature has no
  right to its own), `notify-send` on Linux. Always without a sound.
- **Tone.** Off by default. Played through the sound system of the computer, never through ASIO or `hw:`, for about a second at a time.
  Before every time the name of the default output is asked for, without opening it. If it looks like the recorded device or a mixer,
  or is not known, nothing is played: opening it could change its rate. Windows makes a device that is plugged in the default one,
  so once at the start is not enough. Without a window nobody can silence it, so it stops after a minute.
- **Phone.** Off by default. A POST in the format of ntfy; `https` only, except for addresses in the local network; redirects are not
  followed. It says only what happened, no names. 15 s for a try, then a pause from 2 to 60 s; given up after 15 minutes. The address
  counts as a secret: it is not in the log.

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

## MCP server

`mcp` is a read-only MCP server over stdio (`src/mcp/`), for debugging with the settings file and the take folders. It claims no
driver, takes no raised priority and reads little, so that it may run during a take. It must not call what writes while it reads:
`Settings::load` renames a damaged file and `disk::look` may make a folder. Every result and error is redacted at one place. It
reads `take.txt`: a change of what the engine writes there needs the same change in `src/mcp/take_txt.rs`.
`src/mcp/protocol.rs` is the same code as in the project tetherlink.

## Not in this version

Playback, mixing, editing, reading channel names from the console, code signing and notarising, Linux on ARM.
