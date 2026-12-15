# Changelog

All notable changes to RustKam are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [1.0.1] - 2026-12-15

Hotfix for [issue #1](https://github.com/IbnkbarProject/RustKam/issues/1).

### Fixed

- Browser Source: widgets from Indofinity, Fugitech, TikFinity, StreamElements and other sites
  that redirect or move the page to another renderer no longer stop at
  `Page.startScreencast: {"code":-32000,"message":"Not attached to an active page"}`. The page
  is now waited for after it is opened (4.5 s at most, for widgets kept open by a stream), the
  screencast is tried again while the page is between two documents, and the page is attached
  again from the browser's page list when its connection loses it. A redirect or reload while
  live gets its size, clear background and custom CSS again, and the screencast goes on.
- Browser Source: the page shown is the browser's blank page (or the one shown before), never an
  extension, DevTools or `edge://` page; a blank one is opened if the browser lists none.
- Browser Source: the page no longer reports itself as a headless or automated browser
  (`HeadlessChrome`/`HeadlessEdg` removed from the user agent, no `navigator.webdriver`), which
  some widgets refused. Events that arrive while a command is answered are no longer dropped,
  so a screencast frame is never left unacknowledged.
- Browser Source & TikTok LIVE: starting RustKam from the Windows Start Menu or Explorer
  (where Windows sets `__COMPAT_LAYER=DetectorsAppHealth`) no longer fails with
  `The browser did not respond.`. `__COMPAT_LAYER` is stripped from the browser's environment so
  Edge/Chrome does not exit to relaunch itself, and the browser job now checks all active
  processes in the Windows Job Object rather than only the initial launcher PID.
- Browser Source: animated alerts (Sociabuzz, Saweria, Indofinity, etc.) no longer freeze on screen
  after finishing. Every in-flight `Page.screencastFrame` is now queued and acknowledged so
  Chromium never stalls on its in-flight limit, and a single settle screenshot runs once the page
  goes quiet so a dropped end-of-animation clear frame always reaches the canvas.

### Added

- Image layers read JPEG/JPG, WebP and BMP as well as PNG, known by the file's content rather
  than its name (a `.JPG`, or a JPEG named `.png`, opens). A JPEG is turned upright as its EXIF
  orientation says. The size limits (8192 a side, no more pixels than 8K) are checked from the
  header before any pixel memory is taken, as for PNG.
- The image file dialog offers PNG, JPG, JPEG, WebP and BMP.

### Changed

- Image error messages say "image" instead of "PNG" (all 12 languages).

## [1.0.0] - 2026-12-14

First standalone release of **RustKam**, built on the MIT-licensed
[Obs Lite](https://github.com/25Dark25/ObsLite) codebase.

### Added

- New identity: the RustKam name and logo (`assets/icon.png`), used for the executable, the
  window, the installer and the tray. The tray shows a red dot while recording and a red bar while
  live, and both stay legible at 16 px.
- Multi-scene compositing on the GPU (Direct3D 11): scenes, sources, transforms and transitions.
- Livestreaming over RTMP/RTMPS, multistreaming to several targets at once, and a stream delay.
- TikTok LIVE: sign in, room set-up, and category/game tag selection.
- Browser sources rendered by a headless Microsoft Edge with its own profile.
- Audio DSP filters per channel, multi-track MP4 recording, and audio monitoring.
- H.264, HEVC and AV1 encoding, with a choice of GPU and encoder (NVENC, Quick Sync, AMF, or the
  software fallback).
- Font Browser: fonts downloaded only when you choose them, for text sources.
- Smooth motion blur on the GPU for capture sources.
- Optional post-record upscale to 1440p or 4K with FFmpeg (Lanczos scaling plus CAS sharpening).
- Named profiles to switch between set-ups.
- Stream keys encrypted at rest with Windows DPAPI.
- Interface in 12 languages, including Bahasa Indonesia.

### Changed

- Settings live in `%APPDATA%\rustkam`, and the installer puts the app in
  `%LOCALAPPDATA%\Programs\rustkam`. The first start copies the settings, profiles and installed
  fonts from an existing `%APPDATA%\obs-lite` folder, if there is one; that folder is left as
  it was.
- Update checks look only at RustKam's own releases
  (`github.com/IbnkbarProject/RustKam`). An upstream Obs Lite release is never offered or
  installed.

[Unreleased]: https://github.com/IbnkbarProject/RustKam/compare/v1.0.1...HEAD
[1.0.1]: https://github.com/IbnkbarProject/RustKam/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/IbnkbarProject/RustKam/releases/tag/v1.0.0
