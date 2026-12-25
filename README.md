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

## What happens when something goes wrong

| Problem | What the program does |
|---|---|
| Cable pulled, mixer off, driver restarts | Finishes the files, waits, goes on in a **new folder** when the mixer is back |
| Recording disk gone for a moment | Tries again and goes on in a **new folder** when the disk is back |
| Recording disk hangs | Keeps the audio in memory for up to 40 seconds and says **THE DISK DOES NOT ANSWER**, then **AUDIO IS BEING LOST** |
| Disk full or not plugged in | Says **NOT READY** and why. If OBS records, the recording starts as soon as the disk is right |
| The recording cannot be started when OBS starts | Says **NOT RECORDING, TRYING AGAIN** and why, and tries again until it works or you press Stop |
| Audio is lost and does not come back before the end | Says how many seconds are missing at the end; `take.txt` has it too |
| The mixer runs at another sample rate than it says | Shows a warning with both rates: check the sample rate of the mixer. Otherwise the files have the wrong speed |
| The window fails | The recording goes on, and a message says so. Press **OK** in it only to stop the recording. When the recording ends by itself, a message says why. Until you start the program again, OBS does not start or stop anything |
| Program or PC crashes | The files play up to the last seconds before it. Recording does **not** go on by itself: start the program and press Record |
| Audio is lost for a moment | Writes silence of the same length to every track, so that they stay together, and shows it. If it cannot tell how much is missing, it says so and adds nothing |
| One file cannot be written | The other tracks go on |
| Less than 500 MB free | Ends the recording cleanly |
| A ticked channel is silent from the start, or has no signal any more later | Shows a warning: check its Direct Out and its input source |
| The PC runs on its battery | Shows a warning: plug in the charger |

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

`ntj-tf5-multicoder-cli` has the commands `drivers`, `probe` and `record`; `--help` explains them. Ctrl+C finishes
the files; do that before you log off or shut down. On macOS and Linux a recording that was started with `nohup` goes on when its
terminal is closed; `kill` with its process number finishes the files.

On Linux the message in place of a failed window needs `zenity`, `kdialog` or `xmessage`. Without them the recording goes on
unseen; `pkill -f 'ntj-tf5-multicoder$'` finishes its files.

The settings are in `%APPDATA%\ntj-tf5-multicoder` on Windows, `~/Library/Application Support/ntj-tf5-multicoder` on macOS and
`~/.config/ntj-tf5-multicoder` on Linux.

## For developers

The design is in [docs/design.md](https://github.com/ntjapps/ntj-tf5-multicoder/blob/main/docs/design.md). The build runs on GitHub, started by hand:
`gh workflow run build.yml --ref <branch> -f scope=check` for lints and tests, `scope=full` also for the packages of
all systems. On Linux the build needs `libasound2-dev` and `pkg-config`.

## Licence

Apache-2.0. This program uses [LAME](https://lame.sourceforge.io), covered by the LGPL; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Independent project, not affiliated with or endorsed by Yamaha or Steinberg. ASIO is a registered trademark of Steinberg Media
Technologies GmbH.
