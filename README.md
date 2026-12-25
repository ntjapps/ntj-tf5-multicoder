# ntj-tf5-multicoder

Records a Yamaha TF5 mixer on a Windows PC, every channel to its own file: input channels 1 to 32 and the stereo mix, as MP3 or WAV.

**State: 0.1.0, first test version.** The recording part was tested on Windows with a simulated 34-channel driver, **not yet with
a real TF5**. Until you have done the [test](#first-test) on your own mixer, always run your usual recording as well.

## What you need

- Windows 10 or 11, 64 bit (Intel or AMD).
- The **Yamaha Steinberg USB Driver** from Yamaha's website. Install it before you connect the mixer.
- A USB cable from **USB TO HOST** on the back of the TF5 straight to the PC, without a hub.
- Free disk space: 32 channels need about **2.8 GB per hour** as MP3 (192 kbit/s) and about **17 GB per hour** as WAV.
- A normal graphics driver. The window does not open over some Remote Desktop connections.

## Install

1. Download the zip from the [Releases page](https://github.com/ntjapps/ntj-tf5-multicoder/releases) and unpack the whole folder,
   for example to the desktop.
2. Start `ntj-tf5-multicoder.exe`. There is nothing to install.
3. The program is not signed, so Windows may say "Windows protected your PC". If you got it from this page, choose
   **More info**, then **Run anyway**. If the message names **Smart App Control**, Windows blocks the program and there is
   no such button; use another PC.

Do this days before the event, not on the day.

## Prepare the PC (once)

- Record to the PC's own SSD, not to a USB stick, a network folder or OneDrive.
- Pause Windows updates for the day of the event.
- In the power plan turn off sleep and **USB selective suspend**. Yamaha advises this for its driver.
- Turn off Wi-Fi and Bluetooth if you do not need them.
- Do not make the mixer the default sound device of Windows.

## Set up the mixer (once)

The TF5 sends channels 1 to 32 to the PC through each channel's **Direct Out**. The program can only record what arrives.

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

1. Start the program. It opens the Yamaha driver by itself; if not, choose it under Settings. The line at the bottom must name the
   Yamaha driver. ("Test signal" is only for trying the program without a mixer.)
2. Look at the meters: every microphone in use must move its meter.
3. Tick the channels. **Tick all** and **Untick all** are above the strips. 1 to 32 are ticked at first start.
4. Press **Record**. Press **Stop** at the end and wait until it says **READY** and that the files are finished.

Each recording has a folder of its own, normally in `Music\TF5 recordings`, with files such as `01 CH 01.mp3` and `take.txt`,
which lists everything that happened. The path is shown under Settings. All tracks have the same length and line up when you put them at the same position in an
audio editor. If your editor offers to remove the start delay of MP3 files, use the same choice for every track.

While you record: keep the PC plugged in and the lid open, and do not open another ASIO program, such as a DAW.

## What happens when something goes wrong

| Problem | What the program does |
|---|---|
| Cable pulled, mixer off, driver restarts | Finishes the files, waits, goes on in a **new folder** when the mixer is back |
| Recording disk gone for a moment | Tries again and goes on in a **new folder** when the disk is back |
| Program or PC crashes | The files play up to the last seconds before it. Recording does **not** go on by itself: start the program and press Record |
| Audio is lost for a moment | Writes silence of the same length to every track, so that they stay together, and shows it |
| One file cannot be written | The other tracks go on |
| Less than 500 MB free | Ends the recording cleanly |
| A ticked channel is silent from the start, or has no signal any more later | Shows a warning: check its Direct Out and its input source |
| The PC runs on its battery | Shows a warning: plug in the charger |

## OBS (optional)

The program works without OBS. If you want OBS to start and stop the recording: in OBS 28 or later open **Tools > WebSocket
Server Settings**, enable the server and copy the password. In the program tick **Follow OBS recording** and enter it.

If OBS closes or the connection is lost, the recording goes on. If you press Stop yourself, OBS does not start that recording
again. The password is stored in the settings file of your Windows user, as OBS does it too.

## First test

1. Record one minute with a few microphones, then listen to the files.
2. Record at least as long as your longest event, on the same PC, and check the length of the files and `take.txt`.
3. If anything is odd: stop the recording and **close the program**. Open its folder, click in the address bar, type `powershell`, press
   Enter, run this, and add the text to a [GitHub issue](https://github.com/ntjapps/ntj-tf5-multicoder/issues):
   `.\ntj-tf5-multicoder-cli.exe probe --driver "Yamaha Steinberg USB ASIO" --seconds 60`

## Command line

`ntj-tf5-multicoder-cli.exe` has the commands `drivers`, `probe` and `record`; `--help` explains them. Ctrl+C finishes
the files; do that before you log off or shut down.

## For developers

The design is in [docs/design.md](https://github.com/ntjapps/ntj-tf5-multicoder/blob/main/docs/design.md). The build runs on GitHub, started by hand:
`gh workflow run build.yml --ref <branch> -f scope=check` for lints and tests, `scope=full` also for the zip.

## Licence

Apache-2.0. This program uses [LAME](https://lame.sourceforge.io), covered by the LGPL; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Independent project, not affiliated with or endorsed by Yamaha or Steinberg. ASIO is a registered trademark of Steinberg Media
Technologies GmbH.
