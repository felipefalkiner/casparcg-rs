# casparcg-rs

[Português (Brasil)](README_pt-br.md)

A **test** server written in Rust that speaks the CasparCG AMCP protocol and targets macOS. It plays
video, runs HTML templates through `CG`, shows the channel in a window and sends it over NDI.

It is not meant for air. Always do the final check of a template on a real CasparCG Server.

This is an independent project, not affiliated with or endorsed by the CasparCG project. Log messages and
code comments are in Brazilian Portuguese.

## Installing on a Mac

You need [Homebrew](https://brew.sh). The script installs Rust, FFmpeg and Node if they are missing, then
builds the server:

```sh
./scripts/setup-mac.sh
node scripts/smoke-test.mjs      # checks the installation (about a minute)
./target/release/casparcg-rs     # uses casparcg.config from the current folder
```

For NDI: `brew install --cask libndi`. Without it the server logs a warning and carries on with the other
outputs.

On first run macOS may ask for permission to use the network. NDI and clients on other machines need it.

## Usage

Videos and images go in `media/`, templates in `template/`. AMCP clients connect on port 5250. From a
terminal:

```
$ nc localhost 5250
PLAY 1-10 MYVIDEO LOOP
CG 1-20 ADD 1 exemplo 1 "{\"nome\":\"Ana Souza\",\"cargo\":\"Reporter\"}"
CG 1-20 UPDATE 1 "{\"nome\":\"Another name\"}"
CG 1-20 STOP 1
```

In the preview window, `F` toggles full screen and `Esc` leaves it. `console.log` output from templates
shows up in the server log. To use DevTools, set
`<html><remote-debugging-port>9222</remote-debugging-port></html>` and open `chrome://inspect` in Chrome.

As in the original, AMCP has no password: use it on a trusted network.

### Using an existing CasparCG configuration

`casparcg.config` uses the same format, including custom modes in `<video-modes>`. Copy your `template/`
and `media/` folders here and pass the file:

```sh
./target/release/casparcg-rs casparcg.laic27.config   # 3 channels, 5040x1680 at 30 fps
```

## What works

| Area | Commands |
|---|---|
| Playback | `LOAD` `LOADBG` `PLAY` `PAUSE` `RESUME` `STOP` `CLEAR` `CALL` `CALLBG` `SWAP` |
| Parameters | `LOOP` `SEEK` `IN` `OUT` `LENGTH` `AUTO` `VF` `AF` `SCALE_MODE` `CLEAR_ON_404` |
| Transitions | `CUT` `MIX` `PUSH` `SLIDE` `WIPE` `FADECUT` `CUTFADE` `VFADE`, with the original tweens |
| Templates | `CG ADD` `PLAY` `STOP` `NEXT` `UPDATE` `INVOKE` `REMOVE` `CLEAR`, and `PLAY 1-10 [HTML] url` |
| Mixer | `FILL` `CLIP` `CROP` `ANCHOR` `ROTATION` `PERSPECTIVE` `OPACITY` `BLEND` `KEYER` `INVERT` `BRIGHTNESS` `SATURATION` `CONTRAST` `LEVELS` `VOLUME` `MASTERVOLUME` `GRID` `CLEAR`, with `DEFER`/`COMMIT` |
| Outputs | `ADD`/`REMOVE` for `SCREEN`, `NDI` and `AUDIO`; `PRINT` |
| Other | `BEGIN`/`COMMIT`/`DISCARD`, `REQ`, `DATA`, `CLS`, `CINF`, `TLS`, `INFO`, `SET MODE`, OSC |

## Differences from CasparCG

- **Sound from HTML templates** plays straight to the system's default device. It does not go through the
  mixer or NDI.
- Audio is stereo only and video is 8-bit.
- Interlaced modes (`1080i5000`) run progressive at the field rate.
- Templates run on Electron's Chromium, which may be newer than the one in your CasparCG.
- The server answers `CLS` and `CINF` itself, without media-scanner. There are no thumbnails.
- Not available: Flash, Decklink, `route://`, NDI input, `STING`, chroma key, colour grading (`LIFT`,
  `CDL`...), `LOCK`, `APPLY` and recording to file. Unsupported commands answer `600` or `404`, never `OK`.

## How it works

- `src/channel.rs`: channel clock; `src/stage.rs`: layers; `src/compositor.rs`: compositing on the CPU (the
  original needs OpenGL 4.5, which macOS does not have).
- `src/ffmpeg.rs`: one FFmpeg process per clip, with video over a pipe and audio over a local socket.
- `src/html.rs` and `html-host/`: an Electron process renders the templates off screen, with alpha.
- `src/amcp.rs`: the protocol. `src/ndi.rs`, `src/screen.rs`, `src/audio.rs`: outputs.

## License

GPLv3 or later, like [CasparCG Server](https://github.com/CasparCG/server), whose behaviour this project is
based on. NDI® is a registered trademark of Vizrt NDI AB.
