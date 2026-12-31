# ntj-tf5-multicoder

Records a Yamaha TF5 mixer on Windows, macOS or Linux, every channel to its own file: input channels 1 to 32 and the stereo mix, as MP3 or WAV.

**State: 0.1.0, first test version.** The recording part was tested on Windows with a simulated 34-channel driver, and on macOS and
Linux with less than that. **No system was tested with a real TF5 yet**; Windows is the best tested one. Until you have done the [test](#first-test) on your own mixer, always run your usual recording as well.

## What you need

- One of these:
  - **Windows** 10 or 11, 64 bit (Intel or AMD), with the **Yamaha Steinberg USB Driver** from Yamaha's website. Install it
    before you connect the mixer.
  - **macOS** 11 or later, on any Mac. Yamaha says that the TF needs no driver there.
  - **Linux** on Intel or AMD, Ubuntu 22.04 or later or a system as new. Yamaha does not support Linux: whether it gets all
    34 channels of a TF5 is not known.
- A USB cable from **USB TO HOST** on the back of the TF5 straight to the computer, without a hub.
- Free disk space: 32 channels need about **2.8 GB per hour** as MP3 (192 kbit/s) and about **17 GB per hour** as WAV.
- A normal graphics driver. The window does not open over some Remote Desktop connections.

## Install

Download the file for your system from the [Releases page](https://github.com/ntjapps/ntj-tf5-multicoder/releases). Do all this days
before the event, not on the day.

### Windows

1. Unpack the whole folder of the zip, for example to the desktop.
2. Start `ntj-tf5-multicoder.exe`. There is nothing to install.
3. The program is not signed, so Windows may say "Windows protected your PC". If you got it from this page, choose
   **More info**, then **Run anyway**. If the message names **Smart App Control**, Windows blocks the program and there is
   no such button; use another PC.

### macOS

1. Unpack the zip and move **TF5 Multicoder** to the Applications folder.
2. The program is not notarised by Apple, so macOS refuses it at the first start. If you got it from this page, open
   **System Settings > Privacy & Security** and choose **Open Anyway**.
3. macOS asks whether the program may use the **microphone**. It means every audio input, the mixer too: choose **Allow**. Without it
   macOS gives nothing but silence, and the program refuses to record. You can change it later under **Privacy & Security >
   Microphone**. After an update of the program macOS may ask again.

### Linux

1. Unpack the archive and start `ntj-tf5-multicoder`. `add-to-menu.sh` adds it to the menu of the desktop.
2. If the program says that it may not use the device: `sudo usermod -aG audio $USER`, then log out and in.
3. If it says that the device is in use, the sound server of the desktop has it: switch the mixer off in the sound settings, or in
   `pavucontrol` under **Configuration** (profile **Off**).
4. Choose the mixer under Settings if the program does not open it by itself. There is no driver settings window on Linux.

## Prepare the computer (once)

- Record to the computer's own SSD, not to a USB stick, a network folder, OneDrive or iCloud Drive. A disk formatted as FAT32 holds
  no file above 4 GB.
- Pause the updates of the system for the day of the event.
- Turn off sleep. On Windows also turn off **USB selective suspend** in the power plan; Yamaha advises this for its driver.
- Turn off Wi-Fi and Bluetooth if you do not need them.
- Do not make the mixer the default sound device of the computer.
- Switch on [alerts](#alerts) and press their test buttons.

## Set up the mixer (once)

The TF5 sends channels 1 to 32 to the computer through each channel's **Direct Out**. The program can only record what arrives.

1. For every channel 1 to 32: touch the channel name, open **CH VIEW**, set **Direct Out** to **ON** and its point to
   **Pre DG**. The recording then does not change with faders, mutes and EQ. The analog gain knob does change it. The source of
   each channel must be INPUT (or SLOT for a stage box over Dante), not USB, which is for playing a recording back.
2. **Store the scene.** Direct Out is part of scenes and of channel presets: recalling an old one can switch channels off for
   the PC in the middle of an event. **RECALL SAFE** protects against that.
3. Firmware 4.50 or later: **SETUP > PREFERENCE > Others > USB 1/2 Output** must be **Ch 1/2 Direct**. With the other
   choice, a mix replaces channels 1 and 2. If OBS or a stream on this PC takes its sound from the mixer, it uses USB 1/2, and
   this setting changes that sound. Then leave the mix there, and use channels 1 and 2 for nothing that needs its own track.
4. Strips 33 and 34 carry the mixer's recorder source, normally the stereo mix. **Channels 33 to 40, ST IN and the effect returns of
   the mixer have no USB output and cannot be recorded one by one**: use channels 1 to 32 for everything you need.

## Check before the service

Some time before the event, press **Check (1 minute)**. The program makes a real test recording of the ticked channels to your disks. During
this minute **have every microphone used once**. Then it shows a report, one line per point, the worst first:

- **ALL GOOD**: every point was checked and is good. The test files are deleted.
- **NOT EVERYTHING COULD BE CHECKED**, **LOOK AT THIS** or **NOT GOOD**: the lines say what is wrong and what to do. Then check again. The
  test files stay, in folders whose names begin with `Check`; the report says where. Delete them later.

It checks the mixer and its sample rate, lost audio, the files, the speed of each disk and its room for 3 hours, channels without a signal or
too loud, the charger, sleep, the safety copy, and the link to OBS if it is on. It cannot hear whether a microphone sounds right:
listen to a real recording for that.

A check is **not a recording**; the window says **CHECKING**. You need not wait for its end: **Record**, or a start from OBS, ends the check
and starts the recording at once. The report shows its age. Check again when you have changed something.

## Record

1. Start the program. It opens the mixer by itself, also when you switch the mixer on later; if not, choose it under Settings.
   The line at the bottom must name it: the Yamaha driver on Windows, the Yamaha TF on macOS and Linux. ("Test signal"
   is only for trying the program without a mixer.)
2. It says **READY** only when the mixer delivers audio and the disk can take it. Look at the meters: every microphone in use must move its meter.
3. Tick the channels. **Tick all** and **Untick all** are above the strips. 1 to 32 are ticked at first start.
4. Press **Record**. Press **Stop** at the end and wait until it says **READY** and that the files are finished.

Each recording has a folder of its own, normally in `TF5 recordings` in your Music folder, with files such as `01 CH 01.mp3` and `take.txt`,
which lists everything that happened. The path is shown under Settings. All tracks have the same length and line up when you put them at the same position in an
audio editor. If your editor offers to remove the start delay of MP3 files, use the same choice for every track.

While you record: keep the PC plugged in and the lid open, and do not open another recording program, such as a DAW.

### Safety copy to a second disk (optional)

Under Settings choose a second folder, on **another disk**, for example a good USB disk. Every recording is then written to both. If
one disk fails, fills up or hangs, the recording goes on on the other one without a gap, and the window says **ONLY ONE DISK IS
LEFT**. The program keeps trying the lost disk and goes on there in a new folder; its `take.txt` says where in the recording that
folder begins. After Stop the window says which folder is not complete: use the other one. If neither is complete, you need both.

Both disks need the free space given above. **Turn off** ends the safety copy.

## What happens when something goes wrong

| Problem | What the program does |
|---|---|
| Cable pulled, mixer off, driver restarts | Finishes the files, waits, goes on in a **new folder** when the mixer is back |
| Recording disk gone for a moment | Tries again and goes on in a **new folder** when the disk is back |
| One of two disks fails, fills up or hangs (with a safety copy) | Goes on on the other disk without a gap, and says which one is lost |
| One of two disks is missing at the start | Says **READY, BUT ONLY ONE DISK** and which. You can record, but without the safety copy |
| A disk still hangs after Stop (with a safety copy) | Waits up to 30 seconds, then names the folder whose files may be unfinished. Use the other folder. You can close the program, start it again and record: it uses the other disk. Restart the computer when there is time |
| The only recording disk hangs | Keeps the audio in memory for up to 40 seconds and says **THE DISK DOES NOT ANSWER**, then **AUDIO IS BEING LOST** |
| Disk full or not plugged in | Says **NOT READY** and why. If OBS records, the recording starts as soon as the disk is right |
| The recording cannot be started when OBS starts | Says **NOT RECORDING, TRYING AGAIN** and why, and tries again until it works or you press Stop |
| Audio is lost and does not come back before the end | Says how many seconds are missing at the end; `take.txt` has it too |
| The mixer runs at another sample rate than it says | Shows a warning with both rates: check the sample rate of the mixer. Otherwise the files have the wrong speed |
| The window fails | The recording goes on, and a message says so. Press **OK** in it only to stop the recording. When the recording ends by itself, a message says why. Until you start the program again, OBS does not start or stop anything. [Alerts](#alerts) still work, except for silent channels |
| Program or PC crashes | The files play up to the last seconds before it. Recording does **not** go on by itself: start the program and press Record |
| Audio is lost for a moment | Writes silence of the same length to every track, so that they stay together, and shows it. If it cannot tell how much is missing, it says so and adds nothing |
| One file cannot be written | The other tracks go on |
| Less than 500 MB free | Ends the recording cleanly, or goes on on the other disk |
| A ticked channel is silent from the start, or has no signal any more later | Shows a warning: check its Direct Out and its input source |
| The PC runs on its battery | Shows a warning: plug in the charger |

## Alerts

When something goes wrong during a recording, the program can tell people who do not look at its window. The settings are at the
bottom of the right side, each with a test button. An alert comes once, again after some minutes while the trouble lasts, and once
more when all is well.

- **Message on screen**: a message of the system, and the icon of the program flashes or bounces. On at first. On Linux it needs
  `notify-send` (package `libnotify-bin`). On macOS it comes under the name **Script Editor**: if the test shows nothing, allow
  messages for that name under **System Settings > Notifications**. A "do not disturb" of the system hides it.
- **Alarm tone**: off at first, because **everybody hears it if the sound of the computer goes to the loudspeakers of the room**.
  **SILENCE** at the top of the window stops it. It is not played when the sound of the computer goes to the mixer by USB, since that
  would disturb the recording.
- **Message to a phone**: off at first. Needs internet.
  1. Install the free app [ntfy](https://ntfy.sh) on the phone.
  2. Press **Make a new address** in the program. Add a subscription in the app with the last part of the address (`tf5-...`).
  3. Tick **Message to a phone** and press **Test phone**.

  **Anyone who knows the address can read the alerts and send some**, so do not replace it with a word that is easy to guess, and give
  it only to your team. An alert says only what happened, such as "Audio is being lost.": no names of folders, channels, the computer
  or you. Your own ntfy server works too: enter its address. With `https` it needs a certificate from a public authority; one that
  you made yourself is refused. `http` works only in your own network, and only with the IP address of the server or a name that ends
  in `.local`.

During the [check](#check-before-the-service) there are no alerts: its report says what is wrong.

The alerts are an extra. The network or the phone may fail, so somebody should still look at the window now and
then. The command line program has no alerts.

## OBS (optional)

The program works without OBS. If you want OBS to start and stop the recording: in OBS 28 or later open **Tools > WebSocket
Server Settings**, enable the server and copy the password. In the program tick **Follow OBS recording** and enter it.

If OBS closes or the connection is lost, the recording goes on. If you press Stop yourself, OBS does not start that recording
again. The password is stored in the settings file of your user, as OBS does it too.

## First test

1. Record one minute with a few microphones, then listen to the files.
2. Record at least as long as your longest event, on the same PC, and check the length of the files and `take.txt`.
3. Pull the USB cable for some seconds during a test recording, and switch the mixer off and on. The recording must go on by itself in a
   new folder.
4. If anything is odd: stop the recording, **close the program**, run the command below, and add its text to a
   [GitHub issue](https://github.com/ntjapps/ntj-tf5-multicoder/issues). `drivers` instead of `probe ...` lists the names of the
   devices.
   - Windows: open the folder of the program, click in the address bar, type `powershell`, press Enter:
     `.\ntj-tf5-multicoder-cli.exe probe --driver "Yamaha Steinberg USB ASIO" --seconds 60`
   - macOS, in Terminal: `"/Applications/TF5 Multicoder.app/Contents/MacOS/ntj-tf5-multicoder-cli" probe --driver "Yamaha TF" --seconds 60`
   - Linux, in the folder of the program: `./ntj-tf5-multicoder-cli probe --driver "Yamaha TF" --seconds 60`

## Command line

`ntj-tf5-multicoder-cli` has the commands `drivers`, `probe`, `check` and `record`; `--help` explains them. `check` makes
the check described above and ends with 0 only when all is good. `record --copy <folder>` makes the
safety copy. Ctrl+C finishes
the files; do that before you log off or shut down. On macOS and Linux a recording that was started with `nohup` goes on when its
terminal is closed; `kill` with its process number finishes the files.

On Linux the message in place of a failed window needs `zenity`, `kdialog` or `xmessage`. Without them the recording goes on
unseen; `pkill -f 'ntj-tf5-multicoder$'` finishes its files.

The settings are in `%APPDATA%\ntj-tf5-multicoder` on Windows, `~/Library/Application Support/ntj-tf5-multicoder` on macOS and
`~/.config/ntj-tf5-multicoder` on Linux.

### Debugging with an MCP client

`ntj-tf5-multicoder-cli mcp` is a read-only server for an MCP client such as Claude Code, over standard input and output. It opens
no port and no device and writes no file, so it may run during a recording. It has three tools: `settings_summary`,
`list_takes` and `take_report` (what `take.txt` says, and what can be seen to be wrong with the files).

```
claude mcp add --scope local tf5-multicoder-debug -- /path/to/ntj-tf5-multicoder-cli mcp
```

It looks in the folders of your settings. If you never chose a recording folder, or to look at takes copied from another PC, add
`--takes <folder>`, once for each folder. For a build of this repository, `.mcp.json` starts it.

No result has the OBS password, an OBS address on another computer, the alert address, a folder path or the name of your user
folder. When the settings file is there but cannot be read, `list_takes` and `take_report` refuse, also with `--takes`, because
what to hide is not known. **Channel names are part of file names and events and are sent to the client**, as is what else `take.txt` says.

## For developers

The design is in [docs/design.md](https://github.com/ntjapps/ntj-tf5-multicoder/blob/main/docs/design.md). The main build runs on
GitHub Actions with GitHub-hosted runners, started by hand: `gh workflow run build.yml --ref <branch> -f scope=check` for lints
and tests, `scope=full` also for the packages of all systems. Releases come from there. On Linux the build needs
`libasound2-dev` and `pkg-config`.

Codemagic and CircleCI are the second option for Windows and macOS, also started by hand only:

- **macOS package:** Codemagic (`codemagic.yaml`, workflow `macos-package`). In the Codemagic web app choose **Start new build**
  and the branch. The universal zip and its checksum are build artifacts.
- **macOS tests, Windows tests and packages:** CircleCI (`.circleci/config.yml`). In the CircleCI web app, open the project, choose
  **Trigger Pipeline** and the branch, add the parameter `target` = `windows`, `macos` (tests only) or `all`, then **Run
  Pipeline**. A tag is started through the CircleCI API. Estimated, not measured: Windows about 1,200 credits, macOS up to about
  4,000. The Windows zip is a job artifact and, like the logs, public.

## Licence

Apache-2.0. This program uses [LAME](https://lame.sourceforge.io), covered by the LGPL; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Independent project, not affiliated with or endorsed by Yamaha or Steinberg. ASIO is a registered trademark of Steinberg Media
Technologies GmbH.
