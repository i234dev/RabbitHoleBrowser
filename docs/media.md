# Media codec support

RabbitHole 0.2.68 uses software decoders for VP9 and AV1. Standard builds
use the operating system for H.264 and ship without an H.264 decoder.

## Video

| Codec | Windows | macOS | Android | Linux |
|-------|---------|-------|---------|-------|
| AV1 | rav1d (software) | rav1d | rav1d | rav1d |
| VP9 | rusty_vp9 (software) | rusty_vp9 | rusty_vp9 | rusty_vp9 |
| VP8 | no | no | no | no |
| H.264 | Media Foundation decoder MFT (hardware where the driver offers it) | VideoToolbox | NDK `AMediaCodec` (hardware decoder of the device) | no |

- H.264 is reported by `canPlayType` and `MediaSource.isTypeSupported` only
  when the platform decoder could be created at run time (a probe runs once
  per process). Without it, `avc1` is answered as unsupported.
- In the Windows multiprocess build, Win32k lockdown can prevent OLE32 or
  Media Foundation from loading inside the renderer. The H.264 probe and
  platform AAC fallback then report no decoder. VP9, AV1 and the software
  audio decoders remain available. The browser does not relax the sandbox.
- `canPlayType` reports VP9 and AV1 as playable. The player may defer a
  typed WebM source in favor of a later native H.264 source. If that source
  fails to open, the deferred source remains available. A direct file's
  video decoder must initialize before a video element accepts its metadata.
  An audio element can still play a supported soundtrack on its own.
- `MediaSource.isTypeSupported` rejects VP8. It hides VP9 and AV1 where H.264 decodes
  natively, so adaptive players choose the hardware stream. An already
  selected VP9 or AV1 track still decodes. The `RH_VIDEO_CODECS=all`
  environment variable (desktop only) keeps them advertised to MSE.
- Decoded pictures are converted to RGBA on the CPU (NV12 / I420 input) and
  cropped to the visible size given by the SPS.
- Media Source Extensions: a later initialization segment that changes the
  codec configuration (for example an adaptive resolution switch) drains the
  decoder and builds a new one.
- Android: the decoder output is read from byte buffers. NV12 and I420
  layouts are converted. Frames in other vendor-specific layouts are skipped
  and logged once to logcat (tag `RabbitHoleMedia`). The tested devices (two
  Exynos phones, Android 9 and 11) report NV12.
- Linux: no H.264 decoder. A run-time binding to a system libavcodec was
  considered and not implemented.

## Windows AVC experiment

The optional `lab-h264` Cargo feature is for controlled test clips. The
Windows release build excludes it. Even in a build with the feature, the
browser must be launched with `RH_H264_LAB=1`. Only a Windows renderer that
has verified its sandbox may opt in, and Media Foundation has priority.
The browser process and thread mode never select the experimental decoder.
The experiment leaves VP9 and AV1 available to adaptive players.

The experiment uses `rust_h264` 0.6.1 (MIT OR Apache-2.0) with its `std`
feature. It accepts a subset of progressive 8-bit 4:2:0 AVC in MP4,
Baseline, Main or High through level 4.2, with one parameter-set pair.
The coded size is limited to 1920 × 1088, configuration to 4 KiB and
each sample to 2 MiB and 64 NAL units. In-band parameter changes are
rejected. A new Media Source Extensions initialization segment can change
the configuration. Malformed samples stop decoding.

Run these checks on Windows x64 MSVC from the workspace root. The browser
tests set the switch only for the test processes that need it.

```sh
cargo test --locked --profile ci -p rabbithole-media --features lab-h264 --lib
cargo test --locked --profile ci -p rabbithole --features lab-h264 --test windows_renderer -- --test-threads=1
cargo test --locked --profile ci -p rabbithole --features lab-h264 --test isolated_frames -- desktop_protected_renderer_ --test-threads=1
cargo test --locked --profile ci -p rabbithole --features lab-h264 --bin rabbithole -- renderer_denied_profile_file_network_and_child_process --test-threads=1
```

The tests exercise the clips in `crates/media/tests/fixtures` on loopback.
The embedded playback checks compare renderer process IDs and sandbox
reports, check cookies and storage, sample pixels from the browser's
composited output and verify removal of the video surface. Standard builds
exercise VP9 and AV1. The Windows experiment adds AVC file playback and a
Media Source Extensions stream with B-frames. A separate test checks that
the child cannot read a private file, open a direct connection or start a
second process. These tests do not measure performance or sound quality.

Review decoder safety, distribution conditions and broader stream support
before considering general use. Keep the production sandbox intact.

## Presentation

- A video gets its own compositor layer when its picture can be placed with
  a rectangular clip. New pictures then reach the window without being copied
  into the page and without repainting it. `about:media` shows the layer rate
  and, when a video cannot be a layer, the reason.
- Videos inside iframes (same-origin, cross-origin and nested) get layers
  too, provided the frame is drawn at its own size with nothing painted over
  the video and the video is not cut by the frame's edge. Otherwise the video
  falls back to copying each picture into the frame, which rasterizes the
  frame again and repaints the page. Known fallbacks: scaled or transformed
  iframes, a video partly hidden by the frame's edge or an overflow clip of
  the page, and ink painted over the video.
- A `backdrop-filter` box inside the video's rectangle (a player's control
  bar) keeps the layer: its filter is applied to each new picture when the
  layer is composited. Boxes that reach outside the video, use `url()` or
  `drop-shadow()`, sit in an opacity group or under a rotation fall back.
- The browser's focus ring is drawn only for keyboard focus
  (`:focus-visible`) and never around a focused iframe, so tapping a
  player's controls keeps the layer.
- `about:media` counts the reasons a video could not be a layer in each
  ten-second window.
- When a video loses its layer, the page copy of its picture is refreshed at
  the next paint.
- A media element that stays out of the document for 10 s releases its
  player and platform decoder. Inserting or playing it again loads it from
  where it stopped. A Media Source Extensions element released this way does
  not resume unless the page attaches a source again.
- `about:media` lists the open decoders with how long each has been open.

## Playback quality counters

- `getVideoPlaybackQuality()` reports what the player did with the pictures
  it decoded: `totalVideoFrames` is the pictures put up for the page
  (`shown`) plus the pictures the player skipped as late (`dropped`), and
  `droppedVideoFrames` is only the latter. A picture that reached the page
  or a video layer counts as presented even when the page then replaced it
  before painting it: when the page's copy path cannot keep up (for example
  8 of 24 pictures per second painted), those pictures are not reported as
  dropped. Adaptive players step their quality down on the dropped ratio, so
  reporting page-side overwrites as drops would lower the quality of a
  stream the decoder handles. `about:media` shows the overwritten-unread
  count separately.
- A slow decoder shows up as fewer pictures, not as drops: pictures that
  arrive late are presented late, and only pictures superseded by a later
  due picture are dropped. `corruptedVideoFrames` is always 0.
- `navigator.mediaCapabilities.decodingInfo()` answers `supported`, `smooth`
  and `powerEfficient` alike from the codec check; it does not look at the
  frame size.

## Response bodies

- Streamed `fetch()` bodies are read through the network thread. Reads that
  the page issues one after another (media players that fetch segments part
  by part) are served within the same turn of the event loop when their data
  has already arrived (8 ms budget per turn), instead of one read per turn.
  On a page whose turns take a second or more, one read per turn starved
  segment-by-segment players: the first segment never reached
  `SourceBuffer.appendBuffer` and the video stayed black.

## Audio

| Codec | All platforms |
|-------|---------------|
| MP3, FLAC, Vorbis, ALAC, PCM, ADPCM | Symphonia |
| AAC-LC | Symphonia |
| HE-AAC (v1/v2) | Symphonia decodes the AAC-LC core only (no SBR/PS: half the sample rate and bandwidth) |
| Opus | libopus |

- Windows and Android have a platform AAC fallback (Media Foundation,
  `AMediaCodec`). It is used only for AAC streams Symphonia refuses. HE-AAC
  streams are accepted by Symphonia, so in practice they play as the AAC-LC
  core on every platform.

## Audio output

| Platform | Output |
|----------|--------|
| Windows | WASAPI |
| macOS | AudioQueue |
| Linux | PulseAudio, else ALSA |
| Android | AAudio (`libaaudio.so`, loaded at run time) |

- Until the 0.2.66 development cycle Android had no audio output: every
  media element played silently.
- `about:media` lists the audio output (backend, rate, channels, frames
  written and underruns in the last ten seconds) and the audio decoders in
  use.

## Validation (0.2.65 development, 2026-12-09)

- Unit and fixture tests in `crates/media` (`green-h264-frag.mp4` 64x48
  baseline, `blue-h264-bframes-frag.mp4` 66x42 High profile with B-frames)
  run against the real decoder on hosts that have one. They passed in CI on
  Windows (Media Foundation) and on an M5 Mac (VideoToolbox). On Linux they
  are skipped.
- macOS, M5, release build: 2.12 ms per frame for decode plus RGBA conversion
  of a 1280x720 Main profile clip (180 frames).
- Android: local test pages (generated 640x360 High and 1280x720 Main
  clips, progressive MP4 and MSE fragmented MP4) played with moving pictures
  and no dropped frames on a Galaxy A50 (Android 11) and a Galaxy S8
  (Android 9). The APK grew by about 20 KiB.
