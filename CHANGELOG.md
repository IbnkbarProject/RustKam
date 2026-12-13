# Changelog

All notable changes to RustKam are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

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

[Unreleased]: https://github.com/IbnkbarProject/RustKam/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/IbnkbarProject/RustKam/releases/tag/v1.0.0
