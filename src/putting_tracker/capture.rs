//! What the camera can do, opening it in the chosen mode, and unpacking its
//! frames.

use super::{NativePuttingConfig, UNLIMITED_FPS};
use crate::logger::AppLogger;
use nokhwa::pixel_format::{FormatDecoder, RgbFormat};
use nokhwa::utils::{
    CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution,
};
use nokhwa::{Buffer, Camera, NokhwaError};

/// A resolution and frame rate the camera offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CameraMode {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl CameraMode {
    pub fn size(self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn of(format: &CameraFormat) -> Self {
        Self {
            width: format.width(),
            height: format.height(),
            fps: format.frame_rate(),
        }
    }
}

/// Everything in `formats` that can be decoded, largest and fastest first.
fn offered_modes(formats: &[CameraFormat]) -> Vec<CameraMode> {
    let mut modes: Vec<CameraMode> = formats
        .iter()
        .filter(|f| RgbFormat::FORMATS.contains(&f.format()))
        .map(CameraMode::of)
        .filter(|m| m.width > 0 && m.height > 0 && m.fps > 0)
        .collect();
    modes.sort_by_key(|m| std::cmp::Reverse((m.width * m.height, m.width, m.fps)));
    modes.dedup();
    modes
}

/// The offered modes as one short line: each size once with its rates,
/// largest first, e.g. `1920x1080 @ 60/30, 1280x720 @ 60/30`.
fn modes_summary(modes: &[CameraMode]) -> String {
    let mut sizes: Vec<((u32, u32), Vec<u32>)> = Vec::new();
    for m in modes {
        match sizes.iter_mut().find(|(size, _)| *size == m.size()) {
            Some((_, rates)) => {
                if !rates.contains(&m.fps) {
                    rates.push(m.fps);
                }
            }
            None => sizes.push((m.size(), vec![m.fps])),
        }
    }
    if sizes.is_empty() {
        return "none".to_string();
    }
    sizes
        .into_iter()
        .map(|((w, h), mut rates)| {
            rates.sort_unstable_by(|a, b| b.cmp(a));
            let rates: Vec<String> = rates.iter().map(u32::to_string).collect();
            format!("{w}x{h} @ {}", rates.join("/"))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The mode to run the camera in. `size` and `fps` are the user's choice, 0 for
/// automatic or [`UNLIMITED_FPS`] for the highest rate; what the camera does
/// not offer counts as automatic too.
///
/// Automatic is the largest resolution up to 1080p that reaches 60 fps, or 30 if
/// none does: fast putts need the frame rate, and few webcams are fast beyond.
pub fn choose_mode(modes: &[CameraMode], size: (u32, u32), fps: u32) -> Option<CameraMode> {
    let fits_size = |m: &&CameraMode| m.size() == size;
    let any_size = !modes.iter().any(|m| fits_size(&m));
    let sized = || modes.iter().filter(|m| any_size || fits_size(m));
    if fps == UNLIMITED_FPS {
        // The highest rate this size has; at an equal rate the larger picture.
        return sized().max_by_key(|m| (m.fps, m.width * m.height)).copied();
    }
    let any_fps = !sized().any(|m| m.fps == fps);
    let tier = |fps: u32| (fps >= 60, fps >= 30);
    sized()
        .filter(|m| any_fps || m.fps == fps)
        .max_by_key(|m| {
            let moderate = m.width <= 1920 && m.height <= 1080;
            (moderate, tier(m.fps), m.width * m.height, m.fps)
        })
        .copied()
}

/// The formats of the kind the user chose, and whether the camera has any. A
/// camera with none of that kind keeps all its formats, so nothing is stranded.
fn formats_of_kind(
    formats: &[CameraFormat],
    choice: super::CameraFormat,
) -> (Vec<CameraFormat>, bool) {
    let wanted = |f: &&CameraFormat| match choice {
        super::CameraFormat::Auto => true,
        super::CameraFormat::Mjpeg => f.format() == FrameFormat::MJPEG,
        super::CameraFormat::Uncompressed => f.format() != FrameFormat::MJPEG,
    };
    let kept: Vec<CameraFormat> = formats.iter().filter(wanted).copied().collect();
    if kept
        .iter()
        .any(|f| RgbFormat::FORMATS.contains(&f.format()))
    {
        (kept, true)
    } else {
        (formats.to_vec(), false)
    }
}

/// The camera's format for `mode`. MJPEG if possible: USB is too slow for most
/// large raw formats, and the replay buffer would need far more memory.
fn format_for(formats: &[CameraFormat], mode: CameraMode) -> Option<CameraFormat> {
    formats
        .iter()
        .filter(|f| RgbFormat::FORMATS.contains(&f.format()) && CameraMode::of(f) == mode)
        .max_by_key(|f| f.format() == FrameFormat::MJPEG)
        .copied()
}

/// macOS asks for permission to use cameras before anything else works.
pub fn init_backend() {
    #[cfg(target_os = "macos")]
    {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| nokhwa::nokhwa_initialize(|_| {}));
    }
}

/// Logs `lines` at info the first time this exact set of lines appears under
/// its topic (the first line's text up to the first `:` after "Putting"): the
/// opening thread retries every 300 ms and the UI rescans the camera list on
/// demand, and a dump repeated every retry would bury the log. Each topic
/// remembers its own last set, so two dumps taking turns (the camera list and
/// the capability list) do not defeat each other. A set that changes (a
/// different camera, different capabilities) is logged again.
pub(super) fn log_distinct(logger: Option<&AppLogger>, lines: Vec<String>) {
    let Some(logger) = logger else {
        return;
    };
    let Some(first) = lines.first() else {
        return;
    };
    let topic = distinct_topic(first);
    static LAST: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
    let key = lines.join("\n");
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        match last.iter_mut().find(|(t, _)| *t == topic) {
            Some((_, seen)) if *seen == key => return,
            Some((_, seen)) => *seen = key,
            None => last.push((topic, key)),
        }
    }
    for line in lines {
        logger.info(line);
    }
}

/// The dedup topic of a log set: the first two `: `-separated parts of its
/// first line, the second cut at any `(`. `Putting: cameras (2): ...` is
/// `Putting: cameras`; `Putting camera X: capability 3: ...` is
/// `Putting camera X: capability 3`.
fn distinct_topic(first: &str) -> String {
    let mut parts = first.split(": ");
    let head = parts.next().unwrap_or_default();
    let second = parts.next().unwrap_or_default();
    let kind = second.split('(').next().unwrap_or_default().trim();
    format!("{head}: {kind}")
}

/// The merged list's name for where a camera comes from.
#[cfg(target_os = "windows")]
fn backend_name(source: &super::dshow::merge::Source) -> &'static str {
    match source {
        super::dshow::merge::Source::MediaFoundation => "Media Foundation",
        super::dshow::merge::Source::DirectShow { .. } => "DirectShow-only",
    }
}

/// The app log's name for camera `index`: the merged list's name and backend
/// when Windows knows it, the index alone otherwise.
pub(super) fn camera_where(index: u32) -> String {
    #[cfg(target_os = "windows")]
    {
        if let Some(entry) = merged_camera_list().get(index as usize) {
            return format!("{} ({})", entry.name, backend_name(&entry.source));
        }
    }
    format!("camera {index}")
}

/// The two camera lists on Windows, as each backend reports them: the nokhwa
/// (Media Foundation) cameras and the DirectShow ones. [`merged_camera_list`]
/// merges them; the indices the settings store refer to the merged list, and
/// [`OpenCamera::open`] opens each entry through the backend it came from.
#[cfg(target_os = "windows")]
fn known_cameras() -> (
    Vec<super::dshow::merge::KnownCamera>,
    Vec<super::dshow::merge::KnownCamera>,
) {
    use super::dshow::merge::KnownCamera;
    init_backend();
    // On Windows nokhwa lists Media Foundation sources; its `misc` is the
    // source's symbolic link, the same form as DirectShow's `DevicePath`.
    let mf: Vec<KnownCamera> = nokhwa::query(nokhwa::utils::ApiBackend::Auto)
        .map(|list| {
            list.iter()
                .map(|info| {
                    let path = info.misc();
                    KnownCamera {
                        name: info.human_name(),
                        path: (!path.is_empty()).then_some(path),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let dshow: Vec<KnownCamera> = super::dshow::graph::enumerate()
        .unwrap_or_default()
        .into_iter()
        .map(|device| KnownCamera {
            name: device.name,
            path: (!device.path.is_empty()).then_some(device.path),
        })
        .collect();
    (mf, dshow)
}

/// The merged camera list; see [`known_cameras`] for its two inputs.
#[cfg(target_os = "windows")]
pub(super) fn merged_camera_list() -> Vec<super::dshow::merge::MergedCamera> {
    let (mf, dshow) = known_cameras();
    super::dshow::merge::merge(&mf, &dshow)
}

/// One line per backend with each camera's name and path, for the log: the
/// paths decide whether the two lists name one device.
#[cfg(target_os = "windows")]
fn paths_line(
    mf: &[super::dshow::merge::KnownCamera],
    dshow: &[super::dshow::merge::KnownCamera],
) -> String {
    let describe = |list: &[super::dshow::merge::KnownCamera]| {
        list.iter()
            .map(|c| format!("{} [{}]", c.name, c.path.as_deref().unwrap_or("no path")))
            .collect::<Vec<_>>()
            .join("; ")
    };
    format!(
        "Putting: camera paths: Media Foundation: {}; DirectShow: {}",
        describe(mf),
        describe(dshow)
    )
}

/// Matches a listed DirectShow device against the selected merged entry: when
/// the entry has a non-empty path, match by path only; fall back to name only
/// when the entry path is empty.
#[cfg(any(target_os = "windows", test))]
fn dshow_entry_matches(
    device_name: &str,
    device_path: &str,
    entry_name: &str,
    entry_path: &str,
) -> bool {
    if !entry_path.is_empty() {
        device_path == entry_path
    } else {
        device_name == entry_name
    }
}

/// Whether `fps` is a request Media Foundation often cannot meet but
/// DirectShow can: UVC cameras commonly offer 120 fps only on the DirectShow
/// pin. Automatic (0) and rates up to 60 stay on Media Foundation.
#[cfg(any(target_os = "windows", test))]
fn wants_directshow_rate(fps: u32) -> bool {
    fps == UNLIMITED_FPS || fps > 60
}

/// Which API opens a merged-list entry.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, PartialEq, Eq)]
enum Route {
    MediaFoundation,
    /// `optional`: Media Foundation takes over if DirectShow fails.
    DirectShow {
        path: String,
        optional: bool,
    },
    Refused(String),
}

/// The API for `entry` under the user's `backend` choice. Automatic keeps the
/// rule of [`open_direct_show`]; a forced API that the camera does not have is
/// refused with a message instead of silently using the other one.
#[cfg(any(target_os = "windows", test))]
fn route(
    entry: &super::dshow::merge::MergedCamera,
    backend: super::CameraBackend,
    fps: u32,
) -> Route {
    use super::dshow::merge::Source;
    use super::CameraBackend;
    match (backend, &entry.source, &entry.dshow_path) {
        (CameraBackend::MediaFoundation, Source::DirectShow { .. }, _) => Route::Refused(format!(
            "{} is only offered by DirectShow; set Backend to Automatic or DirectShow",
            entry.name
        )),
        (CameraBackend::MediaFoundation, _, _) => Route::MediaFoundation,
        (_, Source::DirectShow { path }, _) => Route::DirectShow {
            path: path.clone(),
            optional: false,
        },
        (CameraBackend::DirectShow, _, Some(path)) => Route::DirectShow {
            path: path.clone(),
            optional: false,
        },
        (CameraBackend::DirectShow, _, None) => Route::Refused(format!(
            "{} has no DirectShow counterpart; set Backend to Automatic or Media Foundation",
            entry.name
        )),
        (CameraBackend::Auto, _, Some(path)) if wants_directshow_rate(fps) => Route::DirectShow {
            path: path.clone(),
            optional: true,
        },
        (CameraBackend::Auto, _, _) => Route::MediaFoundation,
    }
}

/// Opens `cfg.camera_index` through DirectShow when the merged list says it is
/// a camera only DirectShow sees, or when it is a Media Foundation camera with
/// a DirectShow twin and the request needs a rate Media Foundation tends not
/// to offer ([`wants_directshow_rate`]); a failure of that second route is
/// logged and falls back to Media Foundation. `Ok(None)` when Media Foundation
/// should open it (which [`OpenCamera::open`] then does itself).
#[cfg(target_os = "windows")]
fn open_direct_show(
    cfg: &NativePuttingConfig,
    logger: Option<&AppLogger>,
) -> Result<Option<OpenCamera>, NokhwaError> {
    use super::dshow::merge::{merge, Source};
    let (mf, dshow_list) = known_cameras();
    let list = merge(&mf, &dshow_list);
    // The list once per distinct shape: the retry loop and the UI rescan call
    // this often, and the tester's log should show what the dropdown held.
    let entries: Vec<String> = list
        .iter()
        .enumerate()
        .map(|(i, camera)| format!("{i}: {} ({})", camera.name, backend_name(&camera.source)))
        .collect();
    log_distinct(
        logger,
        vec![format!(
            "Putting: cameras ({}): {}",
            list.len(),
            entries.join(", ")
        )],
    );
    log_distinct(logger, vec![paths_line(&mf, &dshow_list)]);
    let Some(entry) = list.get(cfg.camera_index as usize) else {
        return Ok(None);
    };
    let (path, optional) = match route(entry, cfg.camera_backend, cfg.camera_fps) {
        Route::MediaFoundation => return Ok(None),
        Route::DirectShow { path, optional } => (path, optional),
        Route::Refused(reason) => return Err(NokhwaError::GeneralError(reason)),
    };
    let opened = open_dshow_entry(cfg, &entry.name, path, logger);
    match opened {
        Err(e) if optional => {
            if let Some(logger) = logger {
                logger.info(format!(
                    "Putting: camera {}: DirectShow route failed ({e}); using Media Foundation",
                    entry.name
                ));
            }
            Ok(None)
        }
        other => other.map(Some),
    }
}

/// Opens the DirectShow device `name`/`path` in the mode `cfg` asks for.
#[cfg(target_os = "windows")]
fn open_dshow_entry(
    cfg: &NativePuttingConfig,
    name: &str,
    path: &str,
    logger: Option<&AppLogger>,
) -> Result<OpenCamera, NokhwaError> {
    let device = super::dshow::graph::enumerate()
        .map_err(NokhwaError::GeneralError)?
        .into_iter()
        .find(|device| dshow_entry_matches(&device.name, &device.path, name, path))
        .ok_or_else(|| NokhwaError::GeneralError(format!("{name} is no longer connected")))?;
    let request = super::dshow::modes::Request {
        width: cfg.camera_width,
        height: cfg.camera_height,
        fps: cfg.camera_fps,
        format: cfg.camera_format,
    };
    let session = super::dshow::graph::DshowCamera::open(&device, request, logger)
        .map_err(NokhwaError::GeneralError)?;
    let modes = session.modes().to_vec();
    let mode = session.mode();
    Ok(OpenCamera {
        source: CameraSource::DirectShow(session),
        modes,
        mode,
        // The DirectShow camera controls (Linux V4L2 and the Kiyo) do not
        // apply; the graph path leaves its picture settings alone.
        slow_in_low_light: None,
    })
}

/// An open camera. Dropping it stops the camera.
pub struct OpenCamera {
    source: CameraSource,
    /// Everything it offers.
    pub modes: Vec<CameraMode>,
    /// What it was asked for.
    pub mode: Option<CameraMode>,
    slow_in_low_light: Option<LowLight>,
}

/// The two ways a camera can be open.
enum CameraSource {
    /// nokhwa: Media Foundation on Windows, V4L2 on Linux, AVFoundation on macOS.
    Nokhwa(Camera),
    /// A camera only DirectShow sees, on Windows: the graph in
    /// [`super::dshow::graph`] delivers its frames.
    #[cfg(target_os = "windows")]
    DirectShow(super::dshow::graph::DshowCamera),
}

impl Drop for OpenCamera {
    fn drop(&mut self) {
        match &mut self.source {
            CameraSource::Nokhwa(camera) => {
                let _ = camera.stop_stream();
                if let Some(LowLight) = self.slow_in_low_light.take() {
                    let _ = LowLight::set(camera, true);
                }
            }
            // The DirectShow session stops its graph and releases its COM
            // objects itself.
            #[cfg(target_os = "windows")]
            CameraSource::DirectShow(_) => {}
        }
    }
}

impl OpenCamera {
    /// Opens the camera `cfg` chooses. `logger`, when there is one, gets the
    /// modes the camera offers and the mode it runs in at info.
    pub fn open(
        cfg: &NativePuttingConfig,
        logger: Option<&AppLogger>,
    ) -> Result<Self, NokhwaError> {
        init_backend();
        // A camera only DirectShow sees is not in nokhwa's list at all; the
        // merged list decides which backend this index belongs to.
        #[cfg(target_os = "windows")]
        if let Some(open) = open_direct_show(cfg, logger)? {
            return Ok(open);
        }
        let index = || CameraIndex::Index(cfg.camera_index);
        let request = RequestedFormat::new::<RgbFormat>;
        let common = CameraFormat::new_from(640, 480, FrameFormat::MJPEG, 30);
        let mut camera = Camera::new(index(), request(RequestedFormatType::Closest(common)))
            .or_else(|_| {
                let any = RequestedFormatType::AbsoluteHighestFrameRate;
                Camera::new(index(), request(any))
            })?;

        let all_formats = camera.compatible_camera_formats().unwrap_or_default();
        let (formats, kind_met) = formats_of_kind(&all_formats, cfg.camera_format);
        if !kind_met {
            if let Some(logger) = logger {
                logger.info(format!(
                    "Putting: camera {} (Media Foundation): no {} format offered; using what it has",
                    cfg.camera_index,
                    cfg.camera_format.label()
                ));
            }
        }
        let modes = offered_modes(&formats);
        let size = (cfg.camera_width, cfg.camera_height);
        let mode = choose_mode(&modes, size, cfg.camera_fps);
        if let Some(logger) = logger {
            let running = mode.map_or_else(
                || "none".to_string(),
                |m| format!("{}x{} @ {} fps", m.width, m.height, m.fps),
            );
            logger.info(format!(
                "Putting: camera {} (Media Foundation): {} modes offered, running {running}",
                cfg.camera_index,
                modes.len(),
            ));
            log_distinct(
                Some(logger),
                vec![format!(
                    "Putting: camera {} (Media Foundation) offers: {}",
                    cfg.camera_index,
                    modes_summary(&modes)
                )],
            );
        }
        if let Some(format) = mode.and_then(|mode| format_for(&formats, mode)) {
            // If it refuses, the format it was opened with still works.
            let _ = camera.set_camera_requset(request(RequestedFormatType::Exact(format)));
        }
        let slow_in_low_light = (cfg.keep_frame_rate && LowLight::is_on(&camera))
            .then(|| LowLight::set(&mut camera, false).ok())
            .flatten();
        let mut open = Self {
            source: CameraSource::Nokhwa(camera),
            modes,
            mode,
            slow_in_low_light,
        };
        open.open_stream()?;
        Ok(open)
    }

    /// Waits for the next frame.
    pub fn frame(&mut self) -> Result<Buffer, NokhwaError> {
        match &mut self.source {
            CameraSource::Nokhwa(camera) => {
                // Video4Linux hands out its whole buffer, of which a compressed
                // picture is only a fraction. The rest must not end up in the
                // replay buffer.
                #[cfg(target_os = "linux")]
                {
                    let format = camera.camera_format();
                    if format.format() == FrameFormat::MJPEG {
                        let raw = camera.frame_raw()?;
                        let jpeg = &raw[..jpeg_len(&raw).unwrap_or(raw.len())];
                        return Ok(Buffer::new(format.resolution(), jpeg, FrameFormat::MJPEG));
                    }
                }
                camera.frame()
            }
            #[cfg(target_os = "windows")]
            CameraSource::DirectShow(session) => session.frame(),
        }
    }

    fn open_stream(&mut self) -> Result<(), NokhwaError> {
        match &mut self.source {
            CameraSource::Nokhwa(camera) => camera.open_stream(),
            // The DirectShow graph is already running.
            #[cfg(target_os = "windows")]
            CameraSource::DirectShow(_) => Ok(()),
        }
    }
}

/// The camera's option to expose longer than a frame in low light, which makes
/// it miss the chosen frame rate. Only reachable on Linux.
struct LowLight;

#[cfg(target_os = "linux")]
impl LowLight {
    /// `V4L2_CID_EXPOSURE_AUTO_PRIORITY`
    const CONTROL: nokhwa::utils::KnownCameraControl =
        nokhwa::utils::KnownCameraControl::Other(0x009a_0903);

    fn is_on(camera: &Camera) -> bool {
        use nokhwa::utils::ControlValueSetter;
        let control = camera.camera_control(Self::CONTROL);
        control.is_ok_and(|c| {
            matches!(
                c.value(),
                ControlValueSetter::Boolean(true) | ControlValueSetter::Integer(1)
            )
        })
    }

    fn set(camera: &mut Camera, on: bool) -> Result<Self, NokhwaError> {
        let value = nokhwa::utils::ControlValueSetter::Boolean(on);
        camera.set_camera_control(Self::CONTROL, value)?;
        Ok(Self)
    }
}

#[cfg(not(target_os = "linux"))]
impl LowLight {
    fn is_on(_: &Camera) -> bool {
        false
    }

    fn set(_: &mut Camera, _: bool) -> Result<Self, NokhwaError> {
        Ok(Self)
    }
}

/// Length of the JPEG at the start of `data`, `None` if there is no complete
/// one. Its picture data cannot contain the end marker.
#[cfg(any(target_os = "linux", test))]
pub(super) fn jpeg_len(data: &[u8]) -> Option<usize> {
    let find = |from: usize, marker: [u8; 2]| {
        let rest = data.get(from..)?;
        let at = rest.windows(2).position(|pair| pair == marker)?;
        Some(from + at + 2)
    };
    let picture = find(2, [0xFF, 0xDA]).filter(|_| data.starts_with(&[0xFF, 0xD8]))?;
    find(picture, [0xFF, 0xD9])
}

/// Decode a JPEG at `eighths`/8 of its size. Returns the size.
fn decode_jpeg(data: &[u8], eighths: u8, out: &mut Vec<u8>) -> Result<(usize, usize), String> {
    // The decoder panics if the data is too damaged to go on.
    crate::crash::guard(|| try_decode_jpeg(data, eighths, out))
        .unwrap_or_else(|_| Err("the camera sent a damaged picture".to_string()))
}

fn try_decode_jpeg(data: &[u8], eighths: u8, out: &mut Vec<u8>) -> Result<(usize, usize), String> {
    let has_picture = data.windows(2).take(4096).any(|pair| pair == [0xFF, 0xDA]);
    if !data.starts_with(&[0xFF, 0xD8]) || !has_picture {
        return Err("the camera sent a damaged picture".to_string());
    }
    let text = |e: std::io::Error| e.to_string();
    let mut decoder = mozjpeg::Decompress::new_mem(data).map_err(text)?;
    decoder.scale(eighths);
    let mut picture = decoder.rgb().map_err(text)?;
    let size = (picture.width(), picture.height());
    out.resize(picture.min_flat_buffer_size(), 0);
    picture.read_scanlines_into::<u8>(out).map_err(text)?;
    picture.finish().map_err(text)?;
    Ok(size)
}

/// Unpack `image` to RGB24, not smaller than `min_height` if it was larger.
/// Less is much faster for the large JPEG modes. Returns the size.
pub fn decode_at_least(
    image: &Buffer,
    min_height: u32,
    out: &mut Vec<u8>,
) -> Result<(usize, usize), String> {
    let Resolution { width_x, height_y } = image.resolution();
    if width_x == 0 || height_y == 0 {
        return Err("the camera sent an empty picture".to_string());
    }
    if image.source_frame_format() == FrameFormat::MJPEG {
        let eighths = (min_height as u64 * 8).div_ceil(height_y as u64);
        return decode_jpeg(image.buffer(), eighths.clamp(1, 8) as u8, out);
    }
    let size = (width_x as usize, height_y as usize);
    out.resize(size.0 * size.1 * 3, 0);
    image
        .decode_image_to_buffer::<RgbFormat>(out)
        .map_err(|e| e.to_string())?;
    Ok(size)
}

/// Shrink an RGBA8 frame to `height` through RGB24 — the path the camera's
/// frames take — returning the new RGBA frame and its size. For code that
/// holds an RGBA picture (a tracker snapshot) and needs the exact pixels the
/// detector sees in the tracking size.
pub fn shrink_rgba_to(
    rgba: &[u8],
    (w, h): (usize, usize),
    height: usize,
) -> (Vec<u8>, usize, usize) {
    let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
    for px in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    let mut small = Vec::new();
    let (sw, sh) = shrink_rgb(&rgb, (w, h), height, &mut small);
    let mut out = Vec::with_capacity(sw * sh * 4);
    for px in small.as_chunks::<3>().0 {
        out.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    (out, sw, sh)
}

/// Unpack `image` to RGB24 in full size.
pub fn decode_full(image: &Buffer, out: &mut Vec<u8>) -> Result<(), String> {
    let Resolution { width_x, height_y } = image.resolution();
    let size = decode_at_least(image, height_y, out)?;
    if size == (width_x as usize, height_y as usize) {
        Ok(())
    } else {
        Err(format!("picture is {size:?}, not {width_x}x{height_y}"))
    }
}

/// Scale an RGB24 frame down to `height`, averaging four source pixels per
/// result. Returns the new size.
pub fn shrink_rgb(
    rgb: &[u8],
    (w, h): (usize, usize),
    height: usize,
    out: &mut Vec<u8>,
) -> (usize, usize) {
    let width = (w * height / h).max(1);
    out.resize(width * height * 3, 0);
    // Offsets of the two source columns of each result column.
    let columns: Vec<(usize, usize)> = (0..width)
        .map(|x| {
            let at = |quarter: usize| ((4 * x + quarter) * w / (4 * width)).min(w - 1) * 3;
            (at(1), at(3))
        })
        .collect();
    for (y, row) in out.chunks_exact_mut(width * 3).enumerate() {
        let at = |quarter: usize| ((4 * y + quarter) * h / (4 * height)).min(h - 1) * w * 3;
        let (top, bottom) = (&rgb[at(1)..][..w * 3], &rgb[at(3)..][..w * 3]);
        for (dst, &(left, right)) in row.as_chunks_mut::<3>().0.iter_mut().zip(&columns) {
            for (c, dst) in dst.iter_mut().enumerate() {
                let sum = top[left + c] as u16
                    + top[right + c] as u16
                    + bottom[left + c] as u16
                    + bottom[right + c] as u16;
                *dst = (sum / 4) as u8;
            }
        }
    }
    (width, height)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn unlimited_picks_the_highest_rate_and_a_reported_rate_opens_exactly_it() {
        let modes = [
            mode(1920, 1080, 60),
            mode(1920, 1080, 30),
            mode(1920, 1080, 120),
            mode(640, 480, 240),
        ];
        let unlimited = |size| choose_mode(&modes, size, UNLIMITED_FPS);
        assert_eq!(unlimited((1920, 1080)), Some(mode(1920, 1080, 120)));
        assert_eq!(unlimited((640, 480)), Some(mode(640, 480, 240)));
        // An automatic size: the fastest of everything.
        assert_eq!(unlimited((0, 0)), Some(mode(640, 480, 240)));
        for fps in [30, 60, 120] {
            assert_eq!(
                choose_mode(&modes, (1920, 1080), fps),
                Some(mode(1920, 1080, fps))
            );
        }
        assert_eq!(choose_mode(&[], (0, 0), UNLIMITED_FPS), None);
    }

    #[test]
    fn the_format_kind_filters_media_foundation_formats() {
        use crate::putting_tracker::CameraFormat as Kind;
        let formats = [
            format(1280, 720, FrameFormat::MJPEG, 120),
            format(1280, 720, FrameFormat::YUYV, 30),
        ];
        let (all, met) = formats_of_kind(&formats, Kind::Auto);
        assert!(met && all.len() == 2);
        let (mjpeg, met) = formats_of_kind(&formats, Kind::Mjpeg);
        assert!(met && mjpeg.len() == 1 && mjpeg[0].format() == FrameFormat::MJPEG);
        let (raw, met) = formats_of_kind(&formats, Kind::Uncompressed);
        assert!(met && raw.len() == 1 && raw[0].format() == FrameFormat::YUYV);
        // Nothing of the kind: everything stays, and the miss is reported.
        let only_mjpeg = [format(640, 480, FrameFormat::MJPEG, 30)];
        let (kept, met) = formats_of_kind(&only_mjpeg, Kind::Uncompressed);
        assert!(!met && kept.len() == 1);
    }

    #[test]
    fn the_backend_choice_routes_the_camera() {
        use super::super::dshow::merge::{MergedCamera, Source};
        use crate::putting_tracker::CameraBackend as B;
        let entry = |source, dshow_path: Option<&str>| MergedCamera {
            name: "Cam".into(),
            source,
            dshow_path: dshow_path.map(str::to_string),
        };
        let twin = entry(Source::MediaFoundation, Some("p"));
        let mf_only = entry(Source::MediaFoundation, None);
        let ds_only = entry(Source::DirectShow { path: "d".into() }, None);
        let ds = |path: &str, optional| Route::DirectShow {
            path: path.into(),
            optional,
        };
        assert_eq!(route(&twin, B::Auto, 60), Route::MediaFoundation);
        assert_eq!(route(&twin, B::Auto, 120), ds("p", true));
        assert_eq!(route(&twin, B::Auto, UNLIMITED_FPS), ds("p", true));
        assert_eq!(
            route(&twin, B::MediaFoundation, 120),
            Route::MediaFoundation
        );
        assert_eq!(route(&twin, B::DirectShow, 30), ds("p", false));
        assert_eq!(route(&mf_only, B::Auto, 120), Route::MediaFoundation);
        assert!(matches!(
            route(&mf_only, B::DirectShow, 0),
            Route::Refused(_)
        ));
        assert_eq!(route(&ds_only, B::Auto, 0), ds("d", false));
        assert_eq!(route(&ds_only, B::DirectShow, 0), ds("d", false));
        assert!(matches!(
            route(&ds_only, B::MediaFoundation, 0),
            Route::Refused(_)
        ));
    }

    #[test]
    fn the_offered_modes_summary_groups_rates_by_size() {
        let modes = [
            mode(1920, 1080, 60),
            mode(1920, 1080, 30),
            mode(1280, 720, 60),
            mode(1280, 720, 120),
            mode(1920, 1080, 60),
        ];
        assert_eq!(
            modes_summary(&modes),
            "1920x1080 @ 60/30, 1280x720 @ 120/60"
        );
        assert_eq!(modes_summary(&[]), "none");
    }

    #[test]
    fn log_topics_keep_alternating_dumps_apart() {
        let cameras = distinct_topic("Putting: cameras (2): 0: A (Media Foundation)");
        let paths = distinct_topic("Putting: camera paths: Media Foundation: A [x]");
        let mf = distinct_topic("Putting: camera 1 (Media Foundation) offers: 1280x720 @ 60");
        let cap0 = distinct_topic("Putting camera HD: capability 0: MJPG");
        let cap1 = distinct_topic("Putting camera HD: capability 1: MJPG");
        assert_eq!(cameras, distinct_topic("Putting: cameras (3): other"));
        let all = [&cameras, &paths, &mf, &cap0, &cap1];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn only_fast_requests_try_directshow_for_a_merged_camera() {
        assert!(wants_directshow_rate(UNLIMITED_FPS));
        assert!(wants_directshow_rate(120));
        assert!(!wants_directshow_rate(60));
        assert!(!wants_directshow_rate(0));
    }

    fn mode(width: u32, height: u32, fps: u32) -> CameraMode {
        CameraMode { width, height, fps }
    }

    fn format(w: u32, h: u32, kind: FrameFormat, fps: u32) -> CameraFormat {
        CameraFormat::new_from(w, h, kind, fps)
    }

    /// What a Razer Kiyo Pro Ultra reports, without the slow modes.
    fn kiyo() -> Vec<CameraFormat> {
        let mut formats = Vec::new();
        for (w, h) in [(640, 480), (640, 360), (1280, 720), (1920, 1080)] {
            for fps in [60, 30, 5] {
                formats.push(format(w, h, FrameFormat::YUYV, fps));
                formats.push(format(w, h, FrameFormat::MJPEG, fps));
                formats.push(format(w, h, FrameFormat::NV12, fps));
            }
        }
        for fps in [30, 24] {
            formats.push(format(2560, 1440, FrameFormat::MJPEG, fps));
            formats.push(format(3840, 2160, FrameFormat::MJPEG, fps));
        }
        formats.push(format(3840, 2160, FrameFormat::NV12, 24));
        formats.push(format(4000, 3000, FrameFormat::GRAY, 30));
        formats
    }

    #[test]
    fn offered_modes_are_what_the_camera_reports() {
        let modes = offered_modes(&kiyo());
        assert_eq!(
            modes[..5],
            [
                mode(3840, 2160, 30),
                mode(3840, 2160, 24),
                mode(2560, 1440, 30),
                mode(2560, 1440, 24),
                mode(1920, 1080, 60),
            ]
        );
        assert_eq!(modes.len(), 4 + 4 * 3, "each once, whatever the format");
    }

    #[test]
    fn automatic_prefers_speed_and_then_size() {
        let modes = offered_modes(&kiyo());
        let choose = |size, fps| choose_mode(&modes, size, fps);
        assert_eq!(choose((0, 0), 0), Some(mode(1920, 1080, 60)));
        assert_eq!(choose((3840, 2160), 0), Some(mode(3840, 2160, 30)));
        assert_eq!(choose((3840, 2160), 24), Some(mode(3840, 2160, 24)));
        assert_eq!(choose((0, 0), 30), Some(mode(1920, 1080, 30)));
        // Chosen for another camera.
        assert_eq!(choose((1234, 567), 0), Some(mode(1920, 1080, 60)));
        assert_eq!(choose((3840, 2160), 120), Some(mode(3840, 2160, 30)));
        assert_eq!(choose_mode(&[], (0, 0), 0), None);

        let fast = [
            mode(3840, 2160, 60),
            mode(1920, 1080, 60),
            mode(1920, 1080, 120),
            mode(1280, 720, 240),
        ];
        assert_eq!(choose_mode(&fast, (0, 0), 0), Some(mode(1920, 1080, 120)));
        assert_eq!(choose_mode(&fast, (3840, 2160), 60), Some(fast[0]));
        assert_eq!(choose_mode(&fast, (0, 0), 240), Some(fast[3]));
        let slow = [mode(1920, 1080, 5), mode(640, 480, 30)];
        assert_eq!(choose_mode(&slow, (0, 0), 0), Some(slow[1]));
        let only_large = [mode(3840, 2160, 30)];
        assert_eq!(choose_mode(&only_large, (0, 0), 0), Some(only_large[0]));
    }

    #[test]
    fn mjpeg_is_used_where_the_mode_has_it() {
        let formats = kiyo();
        let kind = |mode| format_for(&formats, mode).map(|f| f.format());
        assert_eq!(kind(mode(1920, 1080, 60)), Some(FrameFormat::MJPEG));
        assert_eq!(kind(mode(1920, 1080, 120)), None);
        let raw = [format(800, 600, FrameFormat::YUYV, 90)];
        let found = format_for(&raw, mode(800, 600, 90)).unwrap();
        assert_eq!(found.format(), FrameFormat::YUYV);
    }

    /// A JPEG of one color.
    pub fn jpeg(width: usize, height: usize, color: [u8; 3]) -> Vec<u8> {
        let mut encoder = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
        encoder.set_size(width, height);
        encoder.set_quality(90.0);
        let mut encoder = encoder.start_compress(Vec::new()).unwrap();
        encoder
            .write_scanlines(&color.repeat(width * height))
            .unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn jpeg_frames_are_trimmed_and_decoded_in_the_needed_size() {
        let data = jpeg(1920, 1080, [200, 60, 30]);
        // The camera's buffer still has an older, longer picture behind it.
        let mut buffer = data.clone();
        buffer.extend([7; 500]);
        buffer.extend([0xFF, 0xD9, 0, 0]);
        assert_eq!(jpeg_len(&buffer), Some(data.len()));
        assert_eq!(jpeg_len(&data[..data.len() - 2]), None);
        assert_eq!(jpeg_len(b"nonsense"), None);

        let image =
            |data: &[u8]| Buffer::new(Resolution::new(1920, 1080), data, FrameFormat::MJPEG);
        let mut out = Vec::new();
        assert_eq!(
            decode_at_least(&image(&data), 720, &mut out),
            Ok((1440, 810))
        );
        assert_eq!(out.len(), 1440 * 810 * 3);
        for (got, want) in out[..3].iter().zip([200u8, 60, 30]) {
            assert!(got.abs_diff(want) < 6, "{:?}", &out[..3]);
        }
        decode_full(&image(&data), &mut out).unwrap();
        assert_eq!(out.len(), 1920 * 1080 * 3);
        for bad in [&b""[..], &[0xFF, 0xD8], &[0; 900]] {
            assert!(decode_full(&image(bad), &mut out).is_err());
        }
        // Damaged in the middle of its header, which the decoder panics about.
        let mut damaged = data.clone();
        let table = damaged.windows(2).position(|m| m == [0xFF, 0xC4]).unwrap();
        damaged[table + 4..table + 21].fill(0xFF);
        assert!(decode_full(&image(&damaged), &mut out).is_err());
        decode_full(&image(&data), &mut out).expect("goes on with the next picture");
        // Says it is another size than the camera announced.
        assert!(decode_full(&image(&jpeg(64, 64, [0; 3])), &mut out).is_err());
    }

    #[test]
    fn shrunk_frames_keep_positions_and_colors() {
        // Left half red, right half blue, with a white bottom third.
        let (w, h) = (1920, 1080);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                rgb.extend(match (y >= 720, x < 960) {
                    (true, _) => [255, 255, 255],
                    (false, true) => [200, 0, 0],
                    (false, false) => [0, 0, 200],
                });
            }
        }
        let mut out = Vec::new();
        assert_eq!(shrink_rgb(&rgb, (w, h), 480, &mut out), (853, 480));
        assert_eq!(out.len(), 853 * 480 * 3);
        let pixel = |x: usize, y: usize| &out[(y * 853 + x) * 3..][..3];
        assert_eq!(pixel(0, 0), [200, 0, 0]);
        assert_eq!(pixel(424, 318), [200, 0, 0]);
        assert_eq!(pixel(428, 318), [0, 0, 200]);
        assert_eq!(pixel(852, 321), [255, 255, 255]);
        assert_eq!(pixel(852, 479), [255, 255, 255]);
    }

    #[test]
    fn dshow_entry_matches_prefers_path_exclusively() {
        // Non-empty entry path: only an exact path match counts, never name.
        assert!(dshow_entry_matches(
            "Cam A",
            "\\\\?\\usb#1",
            "Cam B",
            "\\\\?\\usb#1"
        ));
        assert!(!dshow_entry_matches(
            "Cam A",
            "\\\\?\\usb#2",
            "Cam A",
            "\\\\?\\usb#1"
        ));
        assert!(!dshow_entry_matches("Cam A", "", "Cam A", "\\\\?\\usb#1"));
        // Empty entry path: fall back to friendly name.
        assert!(dshow_entry_matches("Cam A", "\\\\?\\usb#2", "Cam A", ""));
        assert!(dshow_entry_matches("Cam A", "", "Cam A", ""));
        assert!(!dshow_entry_matches("Cam B", "", "Cam A", ""));
    }
}
