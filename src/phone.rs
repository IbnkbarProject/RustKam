//! Phone Mirroring, Easy mode: the phone streams its screen (or camera) with an RTMP app over
//! Wi-Fi or a USB tethering cable to RustKam's own RTMP server (`rtmp_ingest`), and the
//! receiver here decodes it (H.264 to RGBA pictures, AAC to 48 kHz stereo) for the scene's Phone
//! Mirroring layer and the mixer's Phone Audio channel. No ADB, no driver, no other program:
//! Android and iPhone alike.
//!
//! Also here: the computer's IPv4 addresses phones can reach (Wi-Fi, Ethernet, USB tethering),
//! the URLs to type or scan, and the pure pieces of the decoding (NV12 to RGBA, resampling),
//! tested without a phone.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::audio::InputShared;
use crate::overlay::Bitmap;
use crate::rtmp_ingest::{self, AvcConfig, Ingest, RtmpIngestServer};
#[cfg(not(windows))]
use crate::rtmp_ingest::AacConfig;

/// The default stream key: short to type; a random one is a click away (`random_key`).
pub const DEFAULT_KEY: &str = "mirror";
/// The largest picture taken, either way round.
pub const MAX_SIDE: (u32, u32) = (3840, 2160);

// ------------------------------------------------------------------ the computer's addresses

/// What kind of network a phone reaches the computer over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InterfaceKind {
    /// A phone's USB tethering (Android RNDIS) or Personal Hotspot over USB (iPhone).
    UsbTethering,
    WiFi,
    Ethernet,
    Other,
}

/// An IPv4 address of this computer on a network adapter that is up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalInterface {
    /// The adapter's name as Windows shows it ("Wi-Fi", "Ethernet 2").
    pub name: String,
    pub ip: Ipv4Addr,
    pub kind: InterfaceKind,
}

/// The kind of an adapter, from its interface type (IANA ifType) and its description.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn classify(if_type: u32, description: &str) -> InterfaceKind {
    const ETHERNET: u32 = 6;
    const IEEE80211: u32 = 71;
    let d = description.to_ascii_lowercase();
    if d.contains("rndis") || d.contains("remote ndis") || d.contains("apple mobile device ethernet") || d.contains("usb tether") {
        InterfaceKind::UsbTethering
    } else if if_type == IEEE80211 || d.contains("wi-fi") || d.contains("wireless") || d.contains("802.11") {
        InterfaceKind::WiFi
    } else if if_type == ETHERNET && !["virtual", "hyper-v", "vmware", "virtualbox", "vpn", "tap-", "wan miniport"].iter().any(|v| d.contains(v)) {
        InterfaceKind::Ethernet
    } else {
        InterfaceKind::Other
    }
}

/// Whether a phone could reach `ip`: not loopback, link-local, unspecified or multicast.
pub fn reachable(ip: Ipv4Addr) -> bool {
    !(ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast())
}

/// The addresses phones can reach, the likeliest first: USB tethering, Wi-Fi, Ethernet, others.
pub fn local_interfaces() -> Vec<LocalInterface> {
    let mut list: Vec<LocalInterface> = adapters().into_iter().filter(|i| reachable(i.ip)).collect();
    if list.is_empty() {
        // No adapter list (another system): the address the default route leaves from.
        if let Some(ip) = default_route_ip() {
            list.push(LocalInterface { name: "Network".into(), ip, kind: InterfaceKind::Other });
        }
    }
    list.sort_by_key(|i| (i.kind, u8::from(!i.ip.is_private())));
    list.dedup_by(|a, b| a.ip == b.ip);
    list
}

#[cfg(windows)]
fn adapters() -> Vec<LocalInterface> {
    crate::platform::sys::ipv4_adapters()
        .into_iter()
        .map(|(name, description, if_type, ip)| LocalInterface { kind: classify(if_type, &description), name, ip })
        .collect()
}

#[cfg(not(windows))]
fn adapters() -> Vec<LocalInterface> {
    Vec::new()
}

/// The local address of a UDP socket "connected" to a public address: no packet is sent.
fn default_route_ip() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:53").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if reachable(ip) => Some(ip),
        _ => None,
    }
}

/// `rtmp://<ip>:<port>/live`: the Server (URL) field of a phone app.
pub fn server_url(ip: Ipv4Addr, port: u16) -> String {
    format!("rtmp://{ip}:{port}/{}", rtmp_ingest::APP)
}

/// `rtmp://<ip>:<port>/live/<key>`: for apps with one field for everything.
pub fn full_url(ip: Ipv4Addr, port: u16, key: &str) -> String {
    format!("{}/{key}", server_url(ip, port))
}

/// Whether `key` can be a stream key: 1 to 64 letters, digits, `-` or `_`.
pub fn valid_key(key: &str) -> bool {
    (1..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A random key of `len` characters, without look-alikes (0/O, 1/l/I) to type from a screen.
pub fn random_key(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    // Mixed with an address on the stack, so two keys in the same instant differ too.
    seed ^= ((&raw const seed).addr() as u64).rotate_left(29) ^ 0x9E37_79B9_7F4A_7C15;
    (0..len)
        .map(|_| {
            // splitmix64
            seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ALPHABET[((z ^ (z >> 31)) % ALPHABET.len() as u64) as usize] as char
        })
        .collect()
}

// ------------------------------------------------------------------ pictures and sound

/// The colours a decoder's YUV means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum YuvMatrix {
    Bt601,
    Bt709,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl YuvMatrix {
    /// The usual guess without a signal in the stream: HD and up is BT.709.
    pub fn for_size(width: u32, height: u32) -> Self {
        if width.max(height) >= 1280 || width.min(height) >= 720 { Self::Bt709 } else { Self::Bt601 }
    }
}

/// The part of a decoded picture that is shown (the rest is the codec's padding to 16 lines).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// NV12 (a Y plane, then interleaved U/V at half size) to RGBA, the `crop` of it. `stride` is
/// the bytes per row of both planes (it may be more than the width); `uv` starts at the UV plane.
/// `None` if the planes are too small for the crop.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn nv12_to_rgba(y_plane: &[u8], uv_plane: &[u8], stride: usize, crop: Crop, matrix: YuvMatrix, full_range: bool) -> Option<Vec<u8>> {
    let (w, h) = (crop.width as usize, crop.height as usize);
    let (x0, y0) = (crop.x as usize, crop.y as usize);
    if w == 0 || h == 0 || x0 + w > stride {
        return None;
    }
    let last_row = y0 + h - 1;
    if y_plane.len() < last_row * stride + x0 + w || uv_plane.len() < (last_row / 2) * stride + ((x0 + w - 1) / 2) * 2 + 2 {
        return None;
    }
    // 16.16 fixed point: luma scale and offset, then the chroma weights.
    let (ys, yo) = if full_range { (65_536, 0) } else { (76_309, 16) };
    let (rv, gu, gv, bu) = match (matrix, full_range) {
        (YuvMatrix::Bt709, false) => (117_489, 13_975, 34_925, 138_438),
        (YuvMatrix::Bt709, true) => (103_206, 12_276, 30_679, 121_609),
        (YuvMatrix::Bt601, false) => (104_597, 25_675, 53_279, 132_201),
        (YuvMatrix::Bt601, true) => (91_881, 22_553, 46_802, 116_130),
    };
    let clamp = |v: i32| (v.clamp(0, 255 << 16) >> 16) as u8;
    let mut out = vec![0u8; w * h * 4];
    for (row, line) in out.chunks_exact_mut(w * 4).enumerate() {
        let sy = y0 + row;
        let luma = &y_plane[sy * stride + x0..sy * stride + x0 + w];
        let chroma = &uv_plane[(sy / 2) * stride..];
        for (col, (px, &yv)) in line.as_chunks_mut::<4>().0.iter_mut().zip(luma).enumerate() {
            let cx = (x0 + col) / 2 * 2;
            let (u, v) = (i32::from(chroma[cx]) - 128, i32::from(chroma[cx + 1]) - 128);
            let l = (i32::from(yv) - yo) * ys + 32_768;
            px[0] = clamp(l + rv * v);
            px[1] = clamp(l - gu * u - gv * v);
            px[2] = clamp(l + bu * u);
            px[3] = 255;
        }
    }
    Some(out)
}

/// Whether a `width` × `height` picture is within what is taken (4K either way round).
pub fn size_allowed(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width.max(height) <= MAX_SIDE.0 && width.min(height) <= MAX_SIDE.1
}

/// Interleaved audio of any rate and channel count to 48 kHz stereo, by linear interpolation,
/// block after block without a seam.
pub struct Resampler {
    rate: u32,
    /// The last stereo frame of the previous block: the first one this block interpolates from.
    last: Option<[f32; 2]>,
    /// Where the next output frame falls, in input frames after `last`.
    pos: f64,
}

impl Resampler {
    pub fn new(rate: u32) -> Self {
        Self { rate: rate.max(1), last: None, pos: 0.0 }
    }

    /// `samples` (interleaved, `channels` of them) as 48 kHz stereo: mono goes to both sides,
    /// past two channels the first two are kept.
    pub fn process(&mut self, samples: &[f32], channels: usize) -> Vec<f32> {
        let channels = channels.max(1);
        let frames: Vec<[f32; 2]> = samples.chunks_exact(channels).map(|f| if channels == 1 { [f[0], f[0]] } else { [f[0], f[1]] }).collect();
        if self.rate == crate::audio::SAMPLE_RATE {
            return frames.into_iter().flatten().collect();
        }
        if frames.is_empty() {
            return Vec::new();
        }
        // The previous block's last frame first: `pos` counts from it (from this block's first
        // frame at the very start).
        let mut all = Vec::with_capacity(frames.len() + 1);
        all.extend(self.last);
        all.extend_from_slice(&frames);
        let step = f64::from(self.rate) / f64::from(crate::audio::SAMPLE_RATE);
        let mut out = Vec::with_capacity((frames.len() as f64 / step) as usize * 2 + 4);
        while self.pos + 1.0 < all.len() as f64 {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            let (a, b) = (all[i], all[i + 1]);
            out.push(a[0] + (b[0] - a[0]) * t);
            out.push(a[1] + (b[1] - a[1]) * t);
            self.pos += step;
        }
        self.pos -= (all.len() - 1) as f64;
        self.last = all.last().copied();
        out
    }
}

/// Decoded sound: interleaved f32 samples and their format.
pub struct Pcm {
    pub samples: Vec<f32>,
    pub rate: u32,
    pub channels: usize,
}

#[cfg(windows)]
use crate::platform::phone_decode::{AacDecoder, H264Decoder};

/// Without Media Foundation there is nothing to decode with yet: the decoders are never made.
#[cfg(not(windows))]
#[allow(dead_code)]
mod unavailable {
    use super::*;

    const WHY: &str = "Phone Mirroring decoding needs Windows (Media Foundation).";

    pub struct H264Decoder {
        pub oversize: Option<(u32, u32)>,
    }

    impl H264Decoder {
        pub fn new() -> Result<Self, String> {
            Err(WHY.into())
        }

        pub fn decode(&mut self, _annex_b: &[u8], _time: i64) -> Result<Vec<Bitmap>, String> {
            Err(WHY.into())
        }
    }

    pub struct AacDecoder;

    impl AacDecoder {
        pub fn new(_config: &AacConfig) -> Result<Self, String> {
            Err(WHY.into())
        }

        pub fn decode(&mut self, _raw: &[u8]) -> Result<Option<Pcm>, String> {
            Err(WHY.into())
        }
    }
}
#[cfg(not(windows))]
use unavailable::{AacDecoder, H264Decoder};

// ------------------------------------------------------------------ the receiver

/// The phone that is mirroring now.
#[derive(Clone, Debug, PartialEq)]
pub struct Mirroring {
    pub peer: IpAddr,
    /// What the app says it is (`flashVer`), when it says.
    pub encoder: Option<String>,
    /// The picture's size, once one is decoded (or the size `onMetaData` gave until then).
    pub size: Option<(u32, u32)>,
    /// Pictures decoded per second, over the last second.
    pub fps: f32,
    /// Pictures decoded since the phone started.
    pub pictures: u64,
    pub audio: bool,
}

/// Something to tell the user about the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The phone sends a codec that cannot be shown, by name.
    UnsupportedVideo(String),
    UnsupportedAudio(String),
    /// A phone was turned away: with a wrong key, or while another one mirrors.
    Rejected { wrong_key: bool },
    /// The decoder failed.
    Decoder(String),
    /// The last phone stopped, with why when it was not the phone that stopped.
    Disconnected(Option<String>),
    /// A picture larger than 4K was left out.
    TooLarge(u32, u32),
}

/// What the receiver shows in the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReceiverState {
    pub mirroring: Option<Mirroring>,
    pub notice: Option<Notice>,
}

struct Shared {
    stop: AtomicBool,
    frame: Mutex<Option<Arc<Bitmap>>>,
    state: Mutex<ReceiverState>,
}

/// The RTMP server and the decoding thread, until dropped.
pub struct PhoneMirrorReceiver {
    /// Where it listens (the port it got, when asked for port 0).
    pub addr: SocketAddr,
    shared: Arc<Shared>,
    /// Dropped first, so the connections end (and say so) while the decoder still listens.
    server: Option<RtmpIngestServer>,
    worker: Option<JoinHandle<()>>,
}

impl PhoneMirrorReceiver {
    /// Listens on `bind` for a phone publishing with `key`; its sound goes to `audio` (the Phone
    /// Audio channel). `ctx` is woken at each new picture.
    pub fn start(bind: SocketAddr, key: &str, audio: Option<Arc<InputShared>>, ctx: Option<eframe::egui::Context>) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(rtmp_ingest::EVENT_QUEUE);
        let server = RtmpIngestServer::start(bind, key, tx)?;
        let shared = Arc::new(Shared { stop: AtomicBool::new(false), frame: Mutex::new(None), state: Mutex::new(ReceiverState::default()) });
        let worker = thread::Builder::new().name("phone-decode".into()).spawn({
            let shared = shared.clone();
            move || decode_loop(&rx, &shared, audio.as_deref(), ctx.as_ref())
        })?;
        Ok(Self { addr: server.local_addr(), shared, server: Some(server), worker: Some(worker) })
    }

    /// The phone's last picture, while one is mirroring.
    pub fn frame(&self) -> Option<Arc<Bitmap>> {
        self.shared.frame.lock().unwrap().clone()
    }

    pub fn state(&self) -> ReceiverState {
        self.shared.state.lock().unwrap().clone()
    }
}

impl Drop for PhoneMirrorReceiver {
    fn drop(&mut self) {
        drop(self.server.take());
        self.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Pictures a second, counted over the last second.
#[derive(Default)]
struct RateMeter {
    times: std::collections::VecDeque<Instant>,
}

impl RateMeter {
    fn tick(&mut self, now: Instant) -> f32 {
        self.times.push_back(now);
        while self.times.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(1)) {
            self.times.pop_front();
        }
        self.times.len() as f32
    }
}

/// What the decoding thread keeps for the phone that publishes.
#[derive(Default)]
struct Session {
    avc: Option<AvcConfig>,
    video: Option<H264Decoder>,
    /// A decoder failed: it is made again at the next keyframe.
    wait_key: bool,
    audio: Option<(AacDecoder, Resampler)>,
    rate: RateMeter,
}

fn decode_loop(rx: &Receiver<Ingest>, shared: &Shared, audio: Option<&InputShared>, ctx: Option<&eframe::egui::Context>) {
    #[cfg(windows)]
    crate::platform::sys::init_com();
    #[cfg(windows)]
    let _media = crate::platform::mf::Media::start();
    let mut session = Session::default();
    let set = |f: &dyn Fn(&mut ReceiverState)| {
        f(&mut shared.state.lock().unwrap());
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    };
    loop {
        let event = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) if shared.stop.load(Ordering::Acquire) => break,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match event {
            Ingest::Started { peer, encoder } => {
                session = Session::default();
                set(&|s| {
                    s.mirroring = Some(Mirroring { peer: peer.ip(), encoder: encoder.clone(), size: None, fps: 0.0, pictures: 0, audio: false });
                    s.notice = None;
                });
            }
            Ingest::Metadata { width, height, .. } => {
                if size_allowed(width, height) {
                    set(&|s| {
                        if let Some(m) = &mut s.mirroring
                            && m.size.is_none()
                        {
                            m.size = Some((width, height));
                        }
                    });
                }
            }
            Ingest::VideoConfig(config) => {
                // New parameter sets (the phone turned, the app restarted its encoder): the
                // decoder follows them at the next keyframe, which carries them.
                if session.avc.as_ref() != Some(&config) {
                    session.avc = Some(config);
                }
            }
            Ingest::Video(frame) => {
                let Some(avc) = &session.avc else { continue };
                if session.wait_key && !frame.keyframe {
                    continue;
                }
                if session.video.is_none() {
                    if !frame.keyframe {
                        continue;
                    }
                    match H264Decoder::new() {
                        Ok(d) => session.video = Some(d),
                        Err(e) => {
                            set(&|s| s.notice = Some(Notice::Decoder(e.clone())));
                            session.wait_key = true;
                            continue;
                        }
                    }
                }
                let data = if frame.keyframe { [avc.annex_b(), frame.annex_b].concat() } else { frame.annex_b };
                let time = frame.pts_ms.max(0) * 10_000;
                let decoder = session.video.as_mut().expect("made above");
                match decoder.decode(&data, time) {
                    Ok(pictures) => {
                        session.wait_key = false;
                        if let Some((w, h)) = decoder.oversize.take() {
                            set(&|s| s.notice = Some(Notice::TooLarge(w, h)));
                        }
                        for picture in pictures {
                            let (w, h) = (picture.width, picture.height);
                            if !size_allowed(w, h) {
                                set(&|s| s.notice = Some(Notice::TooLarge(w, h)));
                                continue;
                            }
                            *shared.frame.lock().unwrap() = Some(Arc::new(picture));
                            let fps = session.rate.tick(Instant::now());
                            set(&|s| {
                                if let Some(m) = &mut s.mirroring {
                                    (m.size, m.fps) = (Some((w, h)), fps);
                                    m.pictures += 1;
                                }
                            });
                        }
                    }
                    Err(e) => {
                        session.video = None;
                        session.wait_key = true;
                        set(&|s| s.notice = Some(Notice::Decoder(e.clone())));
                    }
                }
            }
            Ingest::AudioConfig(config) => {
                session.audio = match AacDecoder::new(&config) {
                    Ok(d) => Some((d, Resampler::new(config.sample_rate))),
                    Err(e) => {
                        set(&|s| s.notice = Some(Notice::Decoder(e.clone())));
                        None
                    }
                };
            }
            Ingest::Audio(frame) => {
                let Some((decoder, resampler)) = &mut session.audio else { continue };
                match decoder.decode(&frame.data) {
                    Ok(Some(pcm)) => {
                        // The decoder's own rate wins (HE-AAC decodes to twice the core rate).
                        if pcm.rate != resampler.rate {
                            *resampler = Resampler::new(pcm.rate);
                        }
                        let stereo = resampler.process(&pcm.samples, pcm.channels);
                        if let Some(input) = audio
                            && !stereo.is_empty()
                        {
                            input.deliver(stereo);
                        }
                        let first = shared.state.lock().unwrap().mirroring.as_ref().is_some_and(|m| !m.audio);
                        if first {
                            set(&|s| {
                                if let Some(m) = &mut s.mirroring {
                                    m.audio = true;
                                }
                            });
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        session.audio = None;
                        set(&|s| s.notice = Some(Notice::Decoder(e.clone())));
                    }
                }
            }
            Ingest::UnsupportedVideo(codec) => set(&|s| s.notice = Some(Notice::UnsupportedVideo(codec.clone()))),
            Ingest::UnsupportedAudio(codec) => set(&|s| s.notice = Some(Notice::UnsupportedAudio(codec.clone()))),
            Ingest::Rejected(why) => {
                let wrong_key = why.contains("wrong stream key");
                set(&|s| s.notice = Some(Notice::Rejected { wrong_key }));
            }
            Ingest::Ended(why) => {
                session = Session::default();
                *shared.frame.lock().unwrap() = None;
                if let Some(input) = audio {
                    input.silent();
                }
                set(&|s| {
                    s.mirroring = None;
                    s.notice = Some(Notice::Disconnected(why.clone()));
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapters_are_told_apart() {
        assert_eq!(classify(6, "Remote NDIS based Internet Sharing Device"), InterfaceKind::UsbTethering);
        assert_eq!(classify(6, "Apple Mobile Device Ethernet"), InterfaceKind::UsbTethering);
        assert_eq!(classify(71, "Intel(R) Wi-Fi 6 AX201 160MHz"), InterfaceKind::WiFi);
        assert_eq!(classify(6, "Realtek PCIe GbE Family Controller"), InterfaceKind::Ethernet);
        assert_eq!(classify(6, "Hyper-V Virtual Ethernet Adapter"), InterfaceKind::Other);
        assert_eq!(classify(53, "TAP-Windows Adapter V9"), InterfaceKind::Other);
        assert!(InterfaceKind::UsbTethering < InterfaceKind::WiFi && InterfaceKind::WiFi < InterfaceKind::Ethernet, "the likeliest first");
        assert!(reachable(Ipv4Addr::new(192, 168, 1, 20)) && reachable(Ipv4Addr::new(172, 20, 10, 2)));
        assert!(!reachable(Ipv4Addr::LOCALHOST) && !reachable(Ipv4Addr::new(169, 254, 3, 4)) && !reachable(Ipv4Addr::UNSPECIFIED));
    }

    #[test]
    fn urls_and_keys() {
        let ip = Ipv4Addr::new(192, 168, 1, 20);
        assert_eq!(server_url(ip, 1935), "rtmp://192.168.1.20:1935/live");
        assert_eq!(full_url(ip, 1936, "mirror"), "rtmp://192.168.1.20:1936/live/mirror");
        let target = crate::rtmp::parse_rtmp_url(&server_url(ip, 1935), "mirror").unwrap();
        assert_eq!((target.app.as_str(), target.port), ("live", 1935), "RustKam's own client reads it as a phone app would");
        let key = random_key(6);
        assert_eq!(key.len(), 6);
        assert!(valid_key(&key) && !key.contains(['0', 'O', '1', 'l', 'I']));
        assert_ne!(random_key(12), random_key(12));
        assert!(valid_key("mirror") && valid_key("a-b_C9"));
        assert!(!valid_key("") && !valid_key("with space") && !valid_key("kunci/") && !valid_key(&"k".repeat(65)));
    }

    /// Pure colours through limited-range BT.709 come back as themselves (within a step).
    #[test]
    fn nv12_turns_into_rgba() {
        // 2×2: black, white; mid grey, and one chroma for all four (red: Y 63, U 102, V 240).
        let close = |a: [u8; 4], b: [u8; 4]| a.iter().zip(&b).all(|(x, y)| x.abs_diff(*y) <= 2);
        let y = [16u8, 235, 126, 126];
        let grey = [128u8, 128];
        let rgba = nv12_to_rgba(&y, &grey, 2, Crop { x: 0, y: 0, width: 2, height: 2 }, YuvMatrix::Bt709, false).unwrap();
        assert!(close(rgba[0..4].try_into().unwrap(), [0, 0, 0, 255]), "{:?}", &rgba[0..4]);
        assert!(close(rgba[4..8].try_into().unwrap(), [255, 255, 255, 255]), "{:?}", &rgba[4..8]);
        assert!(close(rgba[8..12].try_into().unwrap(), [128, 128, 128, 255]), "{:?}", &rgba[8..12]);
        let red = nv12_to_rgba(&[63, 63, 63, 63], &[102, 240], 2, Crop { x: 0, y: 0, width: 2, height: 2 }, YuvMatrix::Bt709, false).unwrap();
        assert!(close(red[0..4].try_into().unwrap(), [255, 0, 0, 255]), "{:?}", &red[0..4]);
        // Full range: Y is taken as it is.
        let full = nv12_to_rgba(&[0, 255, 0, 255], &grey, 2, Crop { x: 0, y: 0, width: 2, height: 2 }, YuvMatrix::Bt601, true).unwrap();
        assert_eq!(&full[0..8], &[0, 0, 0, 255, 255, 255, 255, 255]);
    }

    /// A 5 × 3 picture in 8-byte rows (the stride), cropped by one column and one row: odd sizes
    /// and padding are cut, not shown as a green edge.
    #[test]
    fn nv12_with_a_stride_and_an_odd_crop() {
        let stride = 8;
        let (w, h) = (5usize, 3usize);
        let mut y = vec![0u8; stride * 4];
        for row in 0..4 {
            for col in 0..stride {
                // Padding (columns 5..8, row 3) is bright: it must not show.
                y[row * stride + col] = if col < w && row < h { 16 + (row * w + col) as u8 * 10 } else { 235 };
            }
        }
        // Green-tinted chroma in the padding (U = V = 0 is green).
        let mut uv = vec![0u8; stride * 2];
        for row in 0..2 {
            for c in 0..3 {
                uv[row * stride + c * 2] = 128;
                uv[row * stride + c * 2 + 1] = 128;
            }
        }
        let rgba = nv12_to_rgba(&y, &uv, stride, Crop { x: 1, y: 1, width: 3, height: 2 }, YuvMatrix::Bt709, false).unwrap();
        assert_eq!(rgba.len(), 3 * 2 * 4);
        for (i, px) in rgba.chunks(4).enumerate() {
            let (row, col) = (1 + i / 3, 1 + i % 3);
            let luma = 16 + (row * w + col) as i32 * 10;
            let expected = (((luma - 16) * 76_309 + 32_768) >> 16).clamp(0, 255) as u8;
            assert_eq!(px, [expected, expected, expected, 255], "pixel ({col}, {row}) is grey, not green");
        }
        assert!(nv12_to_rgba(&y, &uv, stride, Crop { x: 4, y: 0, width: 5, height: 3 }, YuvMatrix::Bt709, false).is_none(), "past the stride");
        assert!(nv12_to_rgba(&y[..10], &uv, stride, Crop { x: 0, y: 0, width: 5, height: 3 }, YuvMatrix::Bt709, false).is_none(), "too short a plane");
        assert!(size_allowed(1080, 1920) && size_allowed(3840, 2160) && size_allowed(2160, 3840));
        assert!(!size_allowed(4096, 2160) && !size_allowed(2200, 2200) && !size_allowed(0, 10));
    }

    #[test]
    fn audio_is_resampled_to_48_khz_stereo() {
        // 48 kHz stereo passes as it is.
        let mut same = Resampler::new(48_000);
        assert_eq!(same.process(&[0.1, 0.2, 0.3, 0.4], 2), vec![0.1, 0.2, 0.3, 0.4]);
        // Mono at 48 kHz goes to both sides.
        assert_eq!(Resampler::new(48_000).process(&[0.5, -0.5], 1), vec![0.5, 0.5, -0.5, -0.5]);
        // A second of a 44.1 kHz mono sine, in blocks of 1024: 48 000 frames come out (within one),
        // both sides alike, close to the same sine at 48 kHz.
        let tone = |t: f64| (t * 1000.0 * std::f64::consts::TAU).sin() as f32 * 0.5;
        let input: Vec<f32> = (0..44_100).map(|i| tone(f64::from(i) / 44_100.0)).collect();
        let mut r = Resampler::new(44_100);
        let out: Vec<f32> = input.chunks(1024).flat_map(|block| r.process(block, 1)).collect();
        let frames = out.len() / 2;
        assert!(frames.abs_diff(48_000) <= 1, "{frames} frames");
        let mut worst = 0f32;
        for (i, f) in out.chunks(2).enumerate() {
            assert_eq!(f[0], f[1]);
            worst = worst.max((f[0] - tone(i as f64 / 48_000.0)).abs());
        }
        assert!(worst < 0.02, "linear interpolation within 2 %: {worst}");
        // 5.1 keeps its first two channels.
        assert_eq!(Resampler::new(48_000).process(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 6), vec![1.0, 2.0]);
        assert!(Resampler::new(44_100).process(&[], 2).is_empty());
    }

    /// Without a decoder behind it, the receiver still reports a phone that connects and leaves.
    #[test]
    fn the_receiver_reports_a_phone_that_comes_and_goes() {
        use crate::rtmp::{StreamClient, StreamConnectionState, StreamMeta, parse_rtmp_url};
        let receiver = PhoneMirrorReceiver::start("127.0.0.1:0".parse().unwrap(), "mirror", None, None).unwrap();
        let url = server_url(Ipv4Addr::LOCALHOST, receiver.addr.port());
        let meta = StreamMeta { width: 1080, height: 1920, fps: 30, video_kbps: 4000, audio_kbps: 128, has_audio: false };
        let (client, _sink) = StreamClient::start(parse_rtmp_url(&url, "mirror").unwrap(), meta, false, None);
        let deadline = Instant::now() + Duration::from_secs(10);
        while receiver.state().mirroring.is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(client.status().state, StreamConnectionState::Live);
        let m = receiver.state().mirroring.expect("connected");
        assert!(m.peer.is_loopback());
        client.stop();
        while receiver.state().mirroring.is_some() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let state = receiver.state();
        assert_eq!((state.mirroring, state.notice), (None, Some(Notice::Disconnected(None))));
        assert!(receiver.frame().is_none());
    }
}
