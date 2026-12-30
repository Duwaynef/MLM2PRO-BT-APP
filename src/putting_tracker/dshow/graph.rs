//! The DirectShow graph: enumeration, opening, and frame delivery.
//!
//! Pure Rust on top of the `windows` crate's COM bindings — no OpenCV, no C
//! or C++ build step. The pieces:
//!
//! 1. [`enumerate`] lists the video input devices through
//!    `ICreateDevEnum`/`IEnumMoniker` and reads their `FriendlyName` and
//!    `DevicePath` from the monikers' property bags.
//! 2. [`DshowCamera::open`] binds the device to its `IBaseFilter`, builds a
//!    filter graph plus a capture graph builder, reads the modes off
//!    `IAMStreamConfig`, lets [`super::modes`] choose one and sets it, then
//!    renders capture pin -> Sample Grabber -> null renderer.
//! 3. Frame delivery is the qedit **ISampleGrabber** filter, declared below
//!    with [`windows_core::interface`] because the windows-rs metadata does
//!    not carry it: `qedit.dll` ships on every client Windows, and when
//!    `CLSID_SampleGrabber` or `CLSID_NullRenderer` cannot be created the open
//!    fails with a clear error. A hand-written sink filter (`IBaseFilter` +
//!    `IPin` + `IMemInputPin`) would be far more code for the same frames.
//!    The grabber calls [`FrameSink::BufferCB`] with each sample, on the
//!    graph's thread; [`super::convert`] turns it into the tracker's RGB24 and
//!    the buffer goes down a channel to [`DshowCamera::frame`], the same
//!    `nokhwa::Buffer` type the nokhwa path hands the tracker.
//! 4. The graph runs on the opening thread; dropping the camera stops it and
//!    releases every COM object.

// The qedit interfaces below are declared in COM's PascalCase, as the headers
// and the windows crate's own bindings name them; the macro turns those names
// into vtable fields and trait methods too.
#![allow(non_snake_case)]

use super::convert::{self, RawFrame, Subtype};
use super::modes::{self, CapSkip, Mode, OfferedCap, RangeCaps, Request};
use crate::logger::AppLogger;
use crate::putting_tracker::capture::CameraMode;
use nokhwa::utils::{FrameFormat, Resolution};
use nokhwa::{Buffer, NokhwaError};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{implement, interface, w, IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT};
use windows::Win32::Foundation::{E_NOTIMPL, RPC_E_CHANGED_MODE};
use windows::Win32::Media::DirectShow::{
    IAMStreamConfig, IBaseFilter, ICaptureGraphBuilder2, ICreateDevEnum, IGraphBuilder,
    IMediaControl, IPin, VIDEO_STREAM_CONFIG_CAPS,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_CaptureGraphBuilder2, CLSID_FilterGraph, CLSID_SystemDeviceEnum,
    CLSID_VideoInputDeviceCategory, FORMAT_VideoInfo, FORMAT_VideoInfo2, MEDIATYPE_Video,
    AM_MEDIA_TYPE, PIN_CATEGORY_CAPTURE, PIN_CATEGORY_PREVIEW, VIDEOINFOHEADER, VIDEOINFOHEADER2,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IBindCtx,
    IEnumMoniker, IErrorLog, IMoniker, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::{VariantClear, VariantInit, VT_BSTR};

/// The qedit classes and interfaces the windows-rs metadata does not carry.
/// The values are the documented ones from `qedit.h` (the same ones OpenCV's
/// DirectShow path uses).
const CLSID_SAMPLE_GRABBER: GUID = GUID::from_u128(0xc1f400a0_3f08_11d3_9f0b_006008039e37);
const CLSID_NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);

/// The qedit Sample Grabber's `ISampleGrabber` (qedit.h): IUnknown, then the
/// seven methods below. The `BOOL` parameters are C ints, declared as `i32` —
/// the windows crate's `BOOL` is a newtype, and the two are the same in the
/// ABI either way.
#[interface("6b652fff-11fe-4fce-92ad-0266b5d7c78f")]
pub unsafe trait ISampleGrabber: IUnknown {
    /// `TRUE` stops the graph after the first sample; `FALSE` keeps it running.
    unsafe fn SetOneShot(&self, ones_shot: i32) -> HRESULT;
    /// The media type the grabber prefers. A null format block asks for the
    /// subtype alone and lets the graph negotiate the rest.
    unsafe fn SetMediaType(&self, pmt: *const AM_MEDIA_TYPE) -> HRESULT;
    /// The media type the graph actually connected; free its contents with
    /// [`free_media_type`].
    unsafe fn GetConnectedMediaType(&self, pmt: *mut AM_MEDIA_TYPE) -> HRESULT;
    /// `TRUE` hands the callback whole sample buffers instead of samples.
    unsafe fn SetBufferSamples(&self, buffer_them: i32) -> HRESULT;
    unsafe fn GetCurrentBuffer(&self, pbuffersize: *mut i32, pbbuffer: *mut u8) -> HRESULT;
    unsafe fn GetCurrentSample(&self, ppsample: *mut *mut c_void) -> HRESULT;
    /// Registers the callback; `1` selects `BufferCB`. The grabber keeps the
    /// callback alive while the graph runs.
    unsafe fn SetCallback(
        &self,
        pcallback: *mut ISampleGrabberCB,
        whichmethodtocallback: i32,
    ) -> HRESULT;
}

/// The callback the grabber calls per sample (qedit.h).
#[interface("0579154a-2b53-4994-b0d0-e773148eff85")]
pub unsafe trait ISampleGrabberCB: IUnknown {
    /// Not used: [`ISampleGrabber::SetCallback`] is asked for `BufferCB`.
    unsafe fn SampleCB(&self, sampletime: f64, psample: *mut c_void) -> HRESULT;
    /// One sample's bytes. Runs on the graph's thread: convert, send, return.
    unsafe fn BufferCB(&self, sampletime: f64, pbuffer: *mut u8, bufferlen: i32) -> HRESULT;
}

/// How long to wait for a frame before calling the camera stalled.
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);
/// Frames waiting for the tracker. Full means the tracker is behind, and the
/// sample is dropped: live tracking wants the newest, not the backlog.
const FRAME_QUEUE: usize = 4;

/// COM on the thread that uses it: every COM call of a session happens on the
/// thread that opened it (and on the one that drops it), so the initialization
/// must outlive the session. Multi-threaded when the thread has no apartment
/// yet; if it already belongs to another apartment (`RPC_E_CHANGED_MODE`), all
/// graph calls stay on that thread and COM is not uninitialized here.
struct ComGuard {
    /// Whether this guard initialized the thread, and so must uninitialize it.
    initialized: bool,
}

impl ComGuard {
    fn new() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            // S_OK or S_FALSE: initialized here, or already and counted.
            Ok(Self { initialized: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // The thread already lives in another apartment. COM works there;
            // it is just not ours to uninitialize.
            Ok(Self { initialized: false })
        } else {
            Err(format!(
                "COM cannot be initialized on this thread: 0x{:08X}",
                hr.0 as u32
            ))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

/// One DirectShow video input device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshowDevice {
    /// The friendly name the UI shows.
    pub name: String,
    /// The `DevicePath` symbolic link, empty when the filter does not report
    /// one.
    pub path: String,
}

/// Lists the DirectShow video input devices, in enumeration order.
pub fn enumerate() -> Result<Vec<DshowDevice>, String> {
    // COM on this thread for the enumeration; the guard uninitializes at the end.
    let com = ComGuard::new()?;
    let enum_dev: ICreateDevEnum =
        unsafe { CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("the system device enumerator is unavailable: {e}"))?;
    let mut monikers: Option<IEnumMoniker> = None;
    unsafe { enum_dev.CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut monikers, 0) }
        .map_err(|e| format!("the video input device category cannot be enumerated: {e}"))?;
    // An empty category comes back as no enumerator at all: no cameras.
    let Some(monikers) = monikers else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    loop {
        let mut moniker: Option<IMoniker> = None;
        let hr = unsafe { monikers.Next(std::slice::from_mut(&mut moniker), None) };
        if !hr.is_ok() {
            break; // S_FALSE: the end of the list.
        }
        let Some(moniker) = moniker else { break };
        // A device whose properties cannot be read is skipped, not fatal.
        if let Ok((name, path)) = properties_of(&moniker) {
            out.push(DshowDevice { name, path });
        }
    }
    drop(com);
    Ok(out)
}

/// The `FriendlyName` and `DevicePath` of a device moniker.
fn properties_of(moniker: &IMoniker) -> Result<(String, String), String> {
    let props: IPropertyBag = unsafe {
        moniker.BindToStorage::<Option<&IBindCtx>, Option<&IMoniker>, IPropertyBag>(None, None)
    }
    .map_err(|e| format!("a video input device's properties cannot be read: {e}"))?;
    let name = read_string(&props, "FriendlyName")?;
    // Some filters do not report a DevicePath; an empty one is fine.
    let path = read_string(&props, "DevicePath").unwrap_or_default();
    Ok((name, path))
}

fn read_string(bag: &IPropertyBag, name: &str) -> Result<String, String> {
    let key = windows::core::BSTR::from(name);
    let mut value = unsafe { VariantInit() };
    let read = unsafe { bag.Read(&key, &mut value, None::<&IErrorLog>) };
    // SAFETY: Read filled the variant (or left it empty); the type tag says
    // what the union holds, and VariantClear below frees whatever it holds.
    let text = if read.is_ok() {
        unsafe {
            if value.Anonymous.Anonymous.vt == VT_BSTR {
                String::from_utf16_lossy(&value.Anonymous.Anonymous.Anonymous.bstrVal)
            } else {
                String::new()
            }
        }
    } else {
        String::new()
    };
    unsafe { VariantClear(&mut value) }
        .map_err(|e| format!("the {name} property cannot be cleared: {e}"))?;
    if text.is_empty() {
        return Err(format!("a video input device has no {name}"));
    }
    Ok(text)
}

/// Binds the device's moniker to its filter, finding it again by its
/// `DevicePath` — or by name when the filter does not report one.
fn bind_source(device: &DshowDevice) -> Result<IBaseFilter, String> {
    let enum_dev: ICreateDevEnum =
        unsafe { CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("the system device enumerator is unavailable: {e}"))?;
    let mut monikers: Option<IEnumMoniker> = None;
    unsafe { enum_dev.CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut monikers, 0) }
        .map_err(|e| format!("the video input devices cannot be enumerated: {e}"))?;
    let Some(monikers) = monikers else {
        return Err(format!("{} is no longer connected", device.name));
    };
    loop {
        let mut moniker: Option<IMoniker> = None;
        let hr = unsafe { monikers.Next(std::slice::from_mut(&mut moniker), None) };
        if !hr.is_ok() {
            break;
        }
        let Some(moniker) = moniker else { break };
        let Ok((name, path)) = properties_of(&moniker) else {
            continue;
        };
        if !same_device(&name, &path, device) {
            continue;
        }
        return unsafe {
            moniker.BindToObject::<Option<&IBindCtx>, Option<&IMoniker>, IBaseFilter>(None, None)
        }
        .map_err(|e| format!("{} cannot be opened: {e}", device.name));
    }
    Err(format!("{} is no longer connected", device.name))
}

/// Whether a listed device is the one wanted: the path when both sides know
/// the wanted one has it, else the name.
fn same_device(name: &str, path: &str, wanted: &DshowDevice) -> bool {
    if !wanted.path.is_empty() {
        path == wanted.path
    } else {
        name == wanted.name
    }
}

/// The geometry and subtype of the frames the grabber delivers.
#[derive(Debug, Clone, Copy)]
struct Layout {
    subtype: Subtype,
    width: u32,
    /// The format's `biHeight`. Only RGB24 is bottom-up when positive; the
    /// other subtypes are top-down whatever the sign.
    height: i32,
    /// Bytes per row including padding; `0` derives it from the width.
    stride: u32,
}

/// The grabber's callback: converts each sample and sends it on. It runs on
/// the graph's thread, so it never blocks and never panics — a full channel or
/// a damaged frame drops the sample.
#[implement(ISampleGrabberCB)]
struct FrameSink {
    /// Cleared when the session is torn down; later samples are dropped.
    alive: Arc<AtomicBool>,
    layout: Layout,
    tx: SyncSender<Buffer>,
}

impl ISampleGrabberCB_Impl for FrameSink_Impl {
    unsafe fn SampleCB(&self, _sampletime: f64, _psample: *mut c_void) -> HRESULT {
        E_NOTIMPL // SetCallback asked for BufferCB.
    }

    unsafe fn BufferCB(&self, _sampletime: f64, pbuffer: *mut u8, bufferlen: i32) -> HRESULT {
        if !self.alive.load(Ordering::Acquire) || bufferlen <= 0 || pbuffer.is_null() {
            return HRESULT(0);
        }
        // SAFETY: the grabber owns the buffer and keeps it for the call.
        let data = unsafe { std::slice::from_raw_parts(pbuffer, bufferlen as usize) };
        let frame = RawFrame {
            subtype: self.layout.subtype,
            data,
            width: self.layout.width,
            height: self.layout.height,
            stride: self.layout.stride,
        };
        let mut rgb = Vec::new();
        if convert::convert_to_rgb24(&frame, &mut rgb).is_err() {
            return HRESULT(0); // A damaged frame is dropped, like a full queue.
        }
        let size = Resolution::new(self.layout.width, self.layout.height.unsigned_abs());
        let buffer = Buffer::new(size, &rgb, FrameFormat::RAWRGB);
        let _ = self.tx.try_send(buffer);
        HRESULT(0)
    }
}

/// An open DirectShow camera. The graph is started and stopped on the thread
/// that initialized COM; the grabber delivers converted frames through
/// [`Self::rx`]. Dropping it stops the graph and releases every COM object.
///
/// The allow covers the fields that are only ever held: the COM objects live
/// until this struct drops, in declaration order, so that the graph's pieces
/// outlive the graph itself and the COM initialization comes last.
#[allow(dead_code)]
pub struct DshowCamera {
    rx: Receiver<Buffer>,
    control: IMediaControl,
    graph: IGraphBuilder,
    builder: ICaptureGraphBuilder2,
    source: IBaseFilter,
    grabber_filter: IBaseFilter,
    grabber: ISampleGrabber,
    null_renderer: IBaseFilter,
    /// Kept alive for the whole session: the grabber's hold on it ends when
    /// the grabber is released, before this field drops.
    sink: ISampleGrabberCB,
    alive: Arc<AtomicBool>,
    /// Everything the camera offers, largest and fastest first.
    modes: Vec<CameraMode>,
    /// The mode it runs in.
    mode: Option<CameraMode>,
    /// Declared last so it drops last: COM uninitializes after the interfaces.
    com: ComGuard,
}

impl Drop for DshowCamera {
    fn drop(&mut self) {
        // No more conversion or sending from the callback.
        self.alive.store(false, Ordering::Release);
        // Stop the graph before the interfaces and COM initialization release
        // with the fields, in declaration order.
        unsafe {
            let _ = self.control.Stop();
        }
    }
}

impl DshowCamera {
    /// Opens `device` (found again by its `DevicePath`, or by name when the
    /// filter does not report one) in the mode [`modes::pick`] chooses for
    /// `request`. Logs what the camera offers and what it runs in at info when
    /// a logger comes with it.
    pub fn open(
        device: &DshowDevice,
        request: Request,
        logger: Option<&AppLogger>,
    ) -> Result<Self, String> {
        let com = ComGuard::new()?;
        let source = bind_source(device)?;
        let graph: IGraphBuilder =
            unsafe { CoCreateInstance(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("the filter graph cannot be created: {e}"))?;
        let builder: ICaptureGraphBuilder2 =
            unsafe { CoCreateInstance(&CLSID_CaptureGraphBuilder2, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("the capture graph builder cannot be created: {e}"))?;
        unsafe { builder.SetFiltergraph(&graph) }
            .map_err(|e| format!("the graph cannot take the builder: {e}"))?;
        unsafe { graph.AddFilter(&source, w!("capture source")) }
            .map_err(|e| format!("the camera cannot join the graph: {e}"))?;

        let config = find_stream_config(&source)?;
        let stream = stream_modes(&config, &device.name, logger)?;
        let StreamModes {
            modes: offered,
            media_types: mut caps,
            summaries,
            expanded,
        } = stream;
        let order = modes::ranked(&offered, request);
        if order.is_empty() {
            return Err(modes::describe_no_mode(&device.name, &summaries));
        }
        // VideoInfo before VideoInfo2 for the very same mode.
        let plain: Vec<bool> = caps
            .iter()
            .map(|c| c.0.formattype == FORMAT_VideoInfo)
            .collect();
        let order = modes::prefer_plain_header(&order, &offered, &plain);
        // Set a mode, then connect the graph with it. A mode the pins cannot
        // connect (RenderStream fails) is logged and the next-best one is
        // tried, a few times at most.
        let mut start = 0;
        let mut last_error = String::new();
        let mut connected = None;
        for _ in 0..MAX_CONNECT_TRIES {
            if start >= order.len() {
                break;
            }
            let (index, mode) = match settle_mode(
                &config,
                &offered,
                &mut caps,
                &expanded,
                &order[start..],
                &device.name,
                logger,
            ) {
                Ok(settled) => settled,
                Err(e) => {
                    last_error = e;
                    break;
                }
            };
            match connect_stream(
                &graph,
                &builder,
                &source,
                &caps[index],
                &device.name,
                logger,
            ) {
                Ok(parts) => {
                    connected = Some((mode, parts));
                    break;
                }
                Err(e) => {
                    let wanted = offered[index];
                    if let Some(logger) = logger {
                        logger.info(format!(
                            "Putting: DirectShow camera {}: mode {} {}x{} @ {} fps cannot be \
                             connected ({e}); trying the next best",
                            device.name,
                            wanted.subtype.label(),
                            wanted.width,
                            wanted.height,
                            modes::interval_to_fps(wanted.frame_interval),
                        ));
                    }
                    last_error = e;
                    start += order[start..].iter().position(|&i| i == index).unwrap_or(0) + 1;
                }
            }
        }
        let Some((mode, (grabber_filter, grabber, null_renderer))) = connected else {
            return Err(last_error);
        };

        // What the graph connected decides the conversion: the grabber knows
        // the real geometry (orientation, stride); the mode only the request.
        let layout = connected_layout(&grabber).unwrap_or_else(|| layout_of(mode));

        let (tx, rx) = mpsc::sync_channel(FRAME_QUEUE);
        let alive = Arc::new(AtomicBool::new(true));
        let sink: ISampleGrabberCB = FrameSink {
            alive: alive.clone(),
            layout,
            tx,
        }
        .into();
        unsafe { grabber.SetCallback(Interface::as_raw(&sink) as *mut ISampleGrabberCB, 1) }
            .ok()
            .map_err(|e| format!("the grabber refuses the callback: {e}"))?;

        let control = graph
            .cast::<IMediaControl>()
            .map_err(|e| format!("the graph offers no media control: {e}"))?;
        // Start synchronously on the thread that initialized COM and built the
        // graph; no raw COM pointers cross thread boundaries.
        if let Err(e) = unsafe { control.Run() } {
            unsafe {
                let _ = control.Stop();
            }
            return Err(format!("the capture graph cannot be started: {e}"));
        }

        let camera_modes = camera_modes(&offered);
        let chosen = CameraMode {
            width: mode.width,
            height: mode.height,
            fps: modes::interval_to_fps(mode.frame_interval),
        };
        if let Some(logger) = logger {
            logger.info(format!(
                "Putting: DirectShow camera {}: {} modes offered, running {} {}x{} @ {} fps",
                device.name,
                offered.len(),
                mode.subtype.label(),
                chosen.width,
                chosen.height,
                chosen.fps,
            ));
            let from_ranges = expanded.iter().filter(|e| **e).count();
            if from_ranges > 0 {
                logger.info(format!(
                    "Putting: DirectShow camera {}: {} of the {} modes were expanded from \
                     size-less ranges; running {} {}x{} @ {} fps",
                    device.name,
                    from_ranges,
                    offered.len(),
                    mode.subtype.label(),
                    chosen.width,
                    chosen.height,
                    chosen.fps,
                ));
            }
        }
        Ok(Self {
            rx,
            control,
            graph,
            builder,
            source,
            grabber_filter,
            grabber,
            null_renderer,
            sink,
            alive,
            modes: camera_modes,
            mode: Some(chosen),
            com,
        })
    }

    /// Waits for the next frame. A gap of [`FRAME_TIMEOUT`] means the camera
    /// stopped delivering; the caller reopens it.
    pub fn frame(&mut self) -> Result<Buffer, NokhwaError> {
        match self.rx.recv_timeout(FRAME_TIMEOUT) {
            Ok(buffer) => Ok(buffer),
            Err(RecvTimeoutError::Timeout) => Err(NokhwaError::ReadFrameError(format!(
                "the camera delivered no frame for {} seconds",
                FRAME_TIMEOUT.as_secs()
            ))),
            Err(RecvTimeoutError::Disconnected) => Err(NokhwaError::ReadFrameError(
                "the capture graph stopped".to_string(),
            )),
        }
    }

    /// Everything the camera offers, largest and fastest first.
    #[must_use]
    pub fn modes(&self) -> &[CameraMode] {
        &self.modes
    }

    /// The mode it runs in.
    #[must_use]
    pub fn mode(&self) -> Option<CameraMode> {
        self.mode
    }
}

/// Everything the camera offers as the tracker shows them: largest and fastest
/// first, each size and rate once, whatever the subtype (as
/// [`super::super::capture::offered_modes`] does for nokhwa).
fn camera_modes(modes: &[Mode]) -> Vec<CameraMode> {
    let mut out: Vec<CameraMode> = modes
        .iter()
        .filter(|m| m.width > 0 && m.height > 0 && m.frame_interval > 0)
        .map(|m| CameraMode {
            width: m.width,
            height: m.height,
            fps: modes::interval_to_fps(m.frame_interval),
        })
        .filter(|m| m.fps > 0)
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse((m.width * m.height, m.width, m.fps)));
    out.dedup();
    out
}

/// The geometry the mode asked for, for when the connected type cannot be read.
fn layout_of(mode: Mode) -> Layout {
    Layout {
        subtype: mode.subtype,
        width: mode.width,
        // Positive, so a fallback RGB24 layout reads bottom-up; the other
        // subtypes ignore the sign.
        height: i32::try_from(mode.height).unwrap_or(i32::MAX),
        stride: 0, // derived from the width
    }
}

/// How many ranked modes [`DshowCamera::open`] tries to connect.
const MAX_CONNECT_TRIES: usize = 3;

/// Adds a fresh Sample Grabber and null renderer to `graph` and renders the
/// capture pin through them, for the mode whose driver media type is `media`.
/// On any failure the filters it added are removed again, so the next mode
/// starts from a clean graph.
fn connect_stream(
    graph: &IGraphBuilder,
    builder: &ICaptureGraphBuilder2,
    source: &IBaseFilter,
    media: &OwnedMediaType,
    name: &str,
    logger: Option<&AppLogger>,
) -> Result<(IBaseFilter, ISampleGrabber, IBaseFilter), String> {
    let grabber_filter: IBaseFilter =
        unsafe { CoCreateInstance(&CLSID_SAMPLE_GRABBER, None, CLSCTX_INPROC_SERVER) }.map_err(
            |e| format!("the Sample Grabber cannot be created (is qedit.dll available?): {e}"),
        )?;
    unsafe { graph.AddFilter(&grabber_filter, w!("Sample Grabber")) }
        .map_err(|e| format!("the Sample Grabber cannot join the graph: {e}"))?;
    let mut added = vec![grabber_filter.clone()];
    let result = (|| {
        let grabber = grabber_filter
            .cast::<ISampleGrabber>()
            .map_err(|e| format!("the Sample Grabber offers no ISampleGrabber: {e}"))?;
        unsafe { grabber.SetOneShot(0) }
            .ok()
            .map_err(|e| format!("the grabber refuses one-shot: {e}"))?;
        set_grabber_type(&grabber, media, name, logger)?;
        unsafe { grabber.SetBufferSamples(1) }
            .ok()
            .map_err(|e| format!("the grabber refuses buffered samples: {e}"))?;
        let null_renderer: IBaseFilter =
            unsafe { CoCreateInstance(&CLSID_NULL_RENDERER, None, CLSCTX_INPROC_SERVER) }.map_err(
                |e| format!("the null renderer cannot be created (is qedit.dll available?): {e}"),
            )?;
        unsafe { graph.AddFilter(&null_renderer, w!("null renderer")) }
            .map_err(|e| format!("the null renderer cannot join the graph: {e}"))?;
        added.push(null_renderer.clone());

        // Capture pin -> grabber -> null renderer. Some cameras keep the
        // streaming pin in the preview category.
        let render = |category: &GUID| unsafe {
            builder.RenderStream(
                Some(category),
                &MEDIATYPE_Video,
                source,
                &grabber_filter,
                &null_renderer,
            )
        };
        if let Err(capture_error) = render(&PIN_CATEGORY_CAPTURE) {
            if let Err(preview_error) = render(&PIN_CATEGORY_PREVIEW) {
                return Err(format!(
                    "the graph cannot be connected: capture pin: {capture_error}; \
                     preview pin: {preview_error}"
                ));
            }
        }
        Ok((grabber_filter.clone(), grabber, null_renderer))
    })();
    if result.is_err() {
        for filter in added {
            let _ = unsafe { graph.RemoveFilter(&filter) };
        }
    }
    result
}

/// Tells the grabber which media type to accept: the settled mode's subtype
/// with its own format type and format block, so the grabber's pin matches
/// what the capture pin offers (`VideoInfo` or `VideoInfo2`). If the grabber
/// refuses that, the subtype alone with no format type is set, as before.
fn set_grabber_type(
    grabber: &ISampleGrabber,
    media: &OwnedMediaType,
    name: &str,
    logger: Option<&AppLogger>,
) -> Result<(), String> {
    // A shallow view: `pbFormat` still belongs to `media`, which outlives the
    // call; SetMediaType copies what it needs and never frees it. `pUnk` stays
    // empty so nothing is released twice.
    let full = AM_MEDIA_TYPE {
        majortype: MEDIATYPE_Video,
        subtype: media.0.subtype,
        formattype: media.0.formattype,
        cbFormat: media.0.cbFormat,
        pbFormat: media.0.pbFormat,
        ..Default::default()
    };
    let with_block = unsafe { grabber.SetMediaType(&full as *const AM_MEDIA_TYPE) }.ok();
    let Err(e) = with_block else {
        return Ok(());
    };
    if let Some(logger) = logger {
        logger.info(format!(
            "Putting: DirectShow camera {name}: the grabber refuses the full media type ({e}); \
             using the subtype alone"
        ));
    }
    let preferred = AM_MEDIA_TYPE {
        majortype: MEDIATYPE_Video,
        subtype: media.0.subtype,
        formattype: GUID::zeroed(),
        ..Default::default()
    };
    unsafe { grabber.SetMediaType(&preferred as *const AM_MEDIA_TYPE) }
        .ok()
        .map_err(|e| format!("the grabber refuses the format: {e}"))
}

/// The geometry of the frames the grabber actually delivers, from the connected
/// media type; `None` when it cannot be read.
fn connected_layout(grabber: &ISampleGrabber) -> Option<Layout> {
    let mut connected = AM_MEDIA_TYPE::default();
    if unsafe { grabber.GetConnectedMediaType(&mut connected) }.is_err() {
        return None;
    }
    // SAFETY: GetConnectedMediaType filled the caller-allocated struct.
    unsafe {
        let layout = parse_layout(&connected);
        // Free only pbFormat and pUnk — never the stack struct itself.
        free_media_type(&mut connected);
        layout
    }
}

/// The layout of a connected video media type, when it is one this module
/// knows.
///
/// # Safety
///
/// `media` must be a valid `AM_MEDIA_TYPE` from `GetConnectedMediaType`.
unsafe fn parse_layout(media: &AM_MEDIA_TYPE) -> Option<Layout> {
    if media.majortype != MEDIATYPE_Video {
        return None;
    }
    let (width, height, _) = video_info(media)?;
    let subtype = Subtype::of_fourcc(media.subtype.data1)?;
    if width <= 0 || height == 0 {
        return None;
    }
    Some(Layout {
        subtype,
        width: width as u32,
        height,
        // Derived from the width: the raw formats pad rows to 4 bytes.
        stride: 0,
    })
}

/// The capture pin's `IAMStreamConfig`. It lives on the filter or on one of
/// its pins, depending on the driver, so both are tried.
fn find_stream_config(source: &IBaseFilter) -> Result<IAMStreamConfig, String> {
    if let Ok(config) = source.cast::<IAMStreamConfig>() {
        return Ok(config);
    }
    let pins = unsafe { source.EnumPins() }
        .map_err(|e| format!("the camera's pins cannot be enumerated: {e}"))?;
    loop {
        let mut pin: Option<IPin> = None;
        let hr = unsafe { pins.Next(std::slice::from_mut(&mut pin), None) };
        if !hr.is_ok() {
            break;
        }
        let Some(pin) = pin else { break };
        if let Ok(config) = pin.cast::<IAMStreamConfig>() {
            return Ok(config);
        }
    }
    Err("the camera offers no stream configuration".to_string())
}

/// An owned deep copy of a driver-supplied `AM_MEDIA_TYPE` whose `pbFormat`
/// and `pUnk` are released on drop.
struct OwnedMediaType(AM_MEDIA_TYPE);

impl OwnedMediaType {
    /// Deep-copies `src`, allocating a fresh format block with `CoTaskMemAlloc`
    /// and cloning `pUnk`.
    ///
    /// # Safety
    ///
    /// `src` must be a valid `AM_MEDIA_TYPE` whose `pbFormat` (when non-null)
    /// points to at least `cbFormat` readable bytes.
    unsafe fn clone_from(src: &AM_MEDIA_TYPE) -> Result<Self, String> {
        let mut copy = AM_MEDIA_TYPE {
            majortype: src.majortype,
            subtype: src.subtype,
            bFixedSizeSamples: src.bFixedSizeSamples,
            bTemporalCompression: src.bTemporalCompression,
            lSampleSize: src.lSampleSize,
            formattype: src.formattype,
            pUnk: std::mem::ManuallyDrop::new(Option::clone(&src.pUnk)),
            cbFormat: 0,
            pbFormat: ptr::null_mut(),
        };
        if !src.pbFormat.is_null() && src.cbFormat > 0 {
            let size = src.cbFormat as usize;
            let dst = unsafe { CoTaskMemAlloc(size) }.cast::<u8>();
            if dst.is_null() {
                unsafe { free_media_type(&mut copy) };
                return Err("out of memory copying the camera's media type".to_string());
            }
            unsafe { ptr::copy_nonoverlapping(src.pbFormat, dst, size) };
            copy.pbFormat = dst;
            copy.cbFormat = src.cbFormat;
        }
        Ok(Self(copy))
    }

    /// Writes `interval` as `AvgTimePerFrame` whatever the block held before
    /// (a driver that reports 0 there but states a rate range in its caps).
    /// `false` when the format block is not a `VIDEOINFOHEADER` or `2`.
    fn set_interval(&mut self, interval: i64) -> bool {
        let cb = self.0.cbFormat as usize;
        if self.0.pbFormat.is_null() {
            return false;
        }
        if self.0.formattype == FORMAT_VideoInfo && cb >= std::mem::size_of::<VIDEOINFOHEADER>() {
            // SAFETY: formattype and cbFormat confirm a full VIDEOINFOHEADER.
            unsafe { &mut *(self.0.pbFormat.cast::<VIDEOINFOHEADER>()) }.AvgTimePerFrame = interval;
            true
        } else if self.0.formattype == FORMAT_VideoInfo2
            && cb >= std::mem::size_of::<VIDEOINFOHEADER2>()
        {
            // SAFETY: formattype and cbFormat confirm a full VIDEOINFOHEADER2.
            unsafe { &mut *(self.0.pbFormat.cast::<VIDEOINFOHEADER2>()) }.AvgTimePerFrame =
                interval;
            true
        } else {
            false
        }
    }

    /// Writes a concrete size, frame period and image size into this media
    /// type's `VIDEOINFOHEADER` or `VIDEOINFOHEADER2`: how a size-less range
    /// becomes one mode. `false` when the format block is not one of those.
    fn set_geometry(&mut self, subtype: Subtype, width: u32, height: u32, interval: i64) -> bool {
        let cb = self.0.cbFormat as usize;
        let size_image = modes::image_size(subtype, width, height);
        let (w, h) = (width as i32, height as i32);
        // The driver's own sign of the height stays (a bottom-up DIB is
        // positive); a header that carried none is positive.
        let signed = |current: i32| if current < 0 { -h } else { h };
        if self.0.pbFormat.is_null() {
            return false;
        }
        if self.0.formattype == FORMAT_VideoInfo && cb >= std::mem::size_of::<VIDEOINFOHEADER>() {
            // SAFETY: formattype and cbFormat confirm a full VIDEOINFOHEADER.
            let header = unsafe { &mut *(self.0.pbFormat.cast::<VIDEOINFOHEADER>()) };
            header.bmiHeader.biWidth = w;
            header.bmiHeader.biHeight = signed(header.bmiHeader.biHeight);
            header.bmiHeader.biSizeImage = size_image;
            header.AvgTimePerFrame = interval;
        } else if self.0.formattype == FORMAT_VideoInfo2
            && cb >= std::mem::size_of::<VIDEOINFOHEADER2>()
        {
            // SAFETY: formattype and cbFormat confirm a full VIDEOINFOHEADER2.
            let header = unsafe { &mut *(self.0.pbFormat.cast::<VIDEOINFOHEADER2>()) };
            header.bmiHeader.biWidth = w;
            header.bmiHeader.biHeight = signed(header.bmiHeader.biHeight);
            header.bmiHeader.biSizeImage = size_image;
            header.AvgTimePerFrame = interval;
        } else {
            return false;
        }
        self.0.lSampleSize = size_image;
        true
    }

    /// Updates `AvgTimePerFrame` in this media type's `VIDEOINFOHEADER` or
    /// `VIDEOINFOHEADER2` format block when present and large enough.
    fn set_avg_time_per_frame(&mut self, interval: i64) {
        // SAFETY: self.0 is the media type this struct owns.
        let current = unsafe { video_info(&self.0) }.map_or(0, |(_, _, i)| i);
        if self.0.pbFormat.is_null() || !modes::interval_is_known(current) {
            // No format block, or the driver reported no rate: leave the
            // block as the driver gave it rather than write an assumed one.
            return;
        }
        let cb = self.0.cbFormat as usize;
        if self.0.formattype == FORMAT_VideoInfo && cb >= std::mem::size_of::<VIDEOINFOHEADER>() {
            // SAFETY: formattype and cbFormat confirm a full VIDEOINFOHEADER.
            let header = unsafe { &mut *(self.0.pbFormat.cast::<VIDEOINFOHEADER>()) };
            header.AvgTimePerFrame = interval;
        } else if self.0.formattype == FORMAT_VideoInfo2
            && cb >= std::mem::size_of::<VIDEOINFOHEADER2>()
        {
            // SAFETY: formattype and cbFormat confirm a full VIDEOINFOHEADER2.
            let header = unsafe { &mut *(self.0.pbFormat.cast::<VIDEOINFOHEADER2>()) };
            header.AvgTimePerFrame = interval;
        }
    }
}

impl Drop for OwnedMediaType {
    fn drop(&mut self) {
        // SAFETY: OwnedMediaType owns pbFormat and pUnk inside self.0.
        unsafe { free_media_type(&mut self.0) };
    }
}

/// What the capture pin's capability list yields: the modes the graph can
/// run, the driver's own media types for them, and one summary per
/// capability for the log and the "no usable mode" error.
struct StreamModes {
    modes: Vec<Mode>,
    media_types: Vec<OwnedMediaType>,
    /// One entry per capability the driver described, accepted or not.
    summaries: Vec<OfferedCap>,
    /// Per mode: it was expanded from a range whose media type carries no
    /// size, so the size is only real once the camera read it back.
    expanded: Vec<bool>,
}

/// The modes the camera's capture pin offers, paired with deep copies of the
/// driver's own `AM_MEDIA_TYPE` entries so [`set_mode`] passes the driver's
/// exact subtype GUID, `cbFormat` and `BITMAPINFOHEADER`. Also returns one
/// [`OfferedCap`] summary per capability the driver described — accepted or
/// not — which drives the log lines and the "no usable mode" error.
fn stream_modes(
    config: &IAMStreamConfig,
    name: &str,
    logger: Option<&AppLogger>,
) -> Result<StreamModes, String> {
    let mut count = 0;
    let mut size = 0;
    unsafe { config.GetNumberOfCapabilities(&mut count, &mut size) }
        .map_err(|e| format!("the camera's stream capabilities cannot be read: {e}"))?;
    if count <= 0 {
        return Err("the camera reports no stream capabilities".to_string());
    }
    let caps_size = std::mem::size_of::<VIDEO_STREAM_CONFIG_CAPS>();
    if (size as usize) < caps_size {
        return Err(format!(
            "the camera's capability block is {size} bytes, smaller than the {caps_size} expected"
        ));
    }
    let mut caps = vec![0u8; size as usize];
    let mut modes = Vec::new();
    let mut media_types = Vec::new();
    let mut summaries = Vec::new();
    let mut lines = Vec::new();
    // Modes made from ranges whose media type has no size, added after the
    // concrete ones (smallest size first, see `modes::order_expanded`).
    let mut from_ranges: Vec<(Mode, OwnedMediaType)> = Vec::new();
    for index in 0..count {
        let mut media: *mut AM_MEDIA_TYPE = ptr::null_mut();
        // One bad capability does not sink the list.
        let described = unsafe { config.GetStreamCaps(index, &mut media, caps.as_mut_ptr()) };
        if described.is_err() || media.is_null() {
            lines.push(format!(
                "Putting camera {name}: capability {index}: skipped (the driver cannot describe it: {})",
                described.err().map_or_else(
                    || "no media type returned".to_string(),
                    |e| e.to_string()
                )
            ));
            continue;
        }
        // SAFETY: GetStreamCaps allocated the media type; it stays valid
        // until delete_media_type below.
        let media_ref: &AM_MEDIA_TYPE = unsafe { &*media };
        // SAFETY: media_ref points at the type GetStreamCaps just allocated.
        let (cap, mode) = unsafe { describe(media_ref) };
        let owned = if mode.is_some() {
            unsafe { OwnedMediaType::clone_from(media_ref) }.ok()
        } else {
            None
        };
        lines.push(cap_line(name, index, &cap, media_ref, &caps));
        if cap.skip == Some(CapSkip::ZeroSize) {
            // SAFETY: caps holds the block GetStreamCaps just filled, at
            // least a VIDEO_STREAM_CONFIG_CAPS long (checked above).
            let range = unsafe { range_caps(&caps) };
            if let Some(subtype) = Subtype::of_fourcc(media_ref.subtype.data1) {
                for mode in modes::expand_range(subtype, &range) {
                    // SAFETY: media_ref is the driver's valid media type.
                    let Ok(mut owned) = (unsafe { OwnedMediaType::clone_from(media_ref) }) else {
                        continue;
                    };
                    if owned.set_geometry(subtype, mode.width, mode.height, mode.frame_interval) {
                        from_ranges.push((mode, owned));
                    }
                }
            }
        }
        unsafe { delete_media_type(media) };
        if let (Some(mode), Some(owned)) = (mode, owned) {
            // A header that carries a size but no frame period, with caps that
            // state the period range: one mode per rate of that range instead
            // of the one assumed 30 fps (the SVBony camera: 80000..10^7).
            let known = cap.interval.is_some_and(modes::interval_is_known);
            // SAFETY: caps holds the block GetStreamCaps just filled.
            let range = unsafe { range_caps(&caps) };
            let rated = modes::modes_for_cap(mode, known, &range);
            if rated.len() == 1 && rated[0] == mode {
                modes.push(mode);
                media_types.push(owned);
            } else {
                for rate in rated {
                    // SAFETY: `owned` is our own valid deep copy of the type.
                    let Ok(mut copy) = (unsafe { OwnedMediaType::clone_from(&owned.0) }) else {
                        continue;
                    };
                    if copy.set_interval(rate.frame_interval) {
                        modes.push(rate);
                        media_types.push(copy);
                    }
                }
            }
        }
        summaries.push(cap);
    }
    crate::putting_tracker::capture::log_distinct(logger, lines);
    let mut expanded = vec![false; modes.len()];
    modes::order_expanded(&mut from_ranges);
    for (mode, owned) in from_ranges {
        modes.push(mode);
        media_types.push(owned);
        expanded.push(true);
    }
    Ok(StreamModes {
        modes,
        media_types,
        summaries,
        expanded,
    })
}

/// The size and frame-period limits of a `GetStreamCaps` capability block.
///
/// # Safety
///
/// `caps` must hold a filled `VIDEO_STREAM_CONFIG_CAPS` (at least that long).
unsafe fn range_caps(caps: &[u8]) -> RangeCaps {
    // SAFETY: the caller guarantees the block; the read tolerates misalignment.
    let c = unsafe { ptr::read_unaligned(caps.as_ptr().cast::<VIDEO_STREAM_CONFIG_CAPS>()) };
    RangeCaps {
        min_width: c.MinOutputSize.cx,
        min_height: c.MinOutputSize.cy,
        max_width: c.MaxOutputSize.cx,
        max_height: c.MaxOutputSize.cy,
        granularity_x: c.OutputGranularityX,
        granularity_y: c.OutputGranularityY,
        min_interval: c.MinFrameInterval,
        max_interval: c.MaxFrameInterval,
    }
}

/// One capability as a log line: the FourCC (hex, and the four characters
/// when they are printable), the major and format types, the size and the
/// frame period the header carries, the capability block's interval range,
/// and whether the entry became a mode or why it did not.
fn cap_line(
    name: &str,
    index: i32,
    cap: &OfferedCap,
    media: &AM_MEDIA_TYPE,
    caps: &[u8],
) -> String {
    // SAFETY: stream_modes checked the block is at least this struct and
    // GetStreamCaps just filled it.
    let range = unsafe {
        let caps_struct = ptr::read_unaligned(caps.as_ptr().cast::<VIDEO_STREAM_CONFIG_CAPS>());
        format!(
            "caps min {}, max {}",
            caps_struct.MinFrameInterval, caps_struct.MaxFrameInterval
        )
    };
    let text = modes::fourcc_text(cap.fourcc);
    let fourcc = if text.starts_with("0x") {
        text
    } else {
        format!("{text} (0x{:08X})", cap.fourcc)
    };
    let major = if media.majortype == MEDIATYPE_Video {
        "Video".to_string()
    } else {
        guid_text(&media.majortype)
    };
    let format = if media.formattype == FORMAT_VideoInfo {
        "VideoInfo".to_string()
    } else if media.formattype == FORMAT_VideoInfo2 {
        "VideoInfo2".to_string()
    } else {
        format!("other {}", guid_text(&media.formattype))
    };
    let size = if cap.width > 0 && cap.height > 0 {
        format!("{}x{}", cap.width, cap.height)
    } else {
        "size unknown".to_string()
    };
    let interval = modes::interval_log_text(cap.interval);
    let verdict = cap.skip.map_or_else(
        || "accepted".to_string(),
        |skip| format!("skipped: {}", skip.label()),
    );
    format!(
        "Putting camera {name}: capability {index}: {fourcc}, major {major}, format {format}, {size}, {interval} ({range}) — {verdict}"
    )
}

/// A GUID as hex, for the log lines that name a type the module does not
/// know: the fields the `windows` crate exposes.
fn guid_text(guid: &GUID) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7],
    )
}

/// One capability as plain numbers and, when it is a video format this module
/// knows, as a [`Mode`]: the summary drives the log lines and the "no usable
/// mode" error, the mode is what the graph can run. The verdict is the first
/// thing that makes the entry unusable, in the order the checks run.
///
/// # Safety
///
/// `media` must be a valid `AM_MEDIA_TYPE` from `GetStreamCaps` or `GetFormat`.
unsafe fn describe(media: &AM_MEDIA_TYPE) -> (OfferedCap, Option<Mode>) {
    let mut cap = OfferedCap {
        fourcc: media.subtype.data1,
        width: 0,
        height: 0,
        interval: None,
        skip: None,
    };
    if media.majortype != MEDIATYPE_Video {
        cap.skip = Some(CapSkip::NotVideo);
        return (cap, None);
    }
    let Some((width, height, interval)) = video_info(media) else {
        cap.skip = Some(if media.pbFormat.is_null() {
            CapSkip::NoFormat
        } else {
            CapSkip::BadHeader
        });
        return (cap, None);
    };
    cap.width = width;
    cap.height = height;
    cap.interval = Some(interval);
    let Some(subtype) = Subtype::of_fourcc(media.subtype.data1) else {
        cap.skip = Some(CapSkip::UnknownFourCc);
        return (cap, None);
    };
    if width <= 0 || height == 0 {
        cap.skip = Some(CapSkip::ZeroSize);
        return (cap, None);
    }
    // An unknown or absurd period is not a reason to skip: 30 fps is assumed
    // (the log line still shows the driver's own number).
    let interval = modes::effective_interval(interval);
    (
        cap,
        Some(Mode {
            width: width as u32,
            height: height.unsigned_abs(),
            subtype,
            frame_interval: interval,
        }),
    )
}

/// One capability as a [`Mode`], when its media type is a video format this
/// module knows.
///
/// # Safety
///
/// `media` must be an `AM_MEDIA_TYPE` from `GetStreamCaps` or `GetFormat`.
unsafe fn mode_of(media: *mut AM_MEDIA_TYPE) -> Option<Mode> {
    // SAFETY: the caller guarantees the pointer.
    let media = unsafe { &*media };
    if media.majortype != MEDIATYPE_Video {
        return None;
    }
    let subtype = Subtype::of_fourcc(media.subtype.data1)?;
    let (width, height, interval) = video_info(media)?;
    let interval = modes::effective_interval(interval);
    if width <= 0 || height == 0 {
        return None;
    }
    Some(Mode {
        width: width as u32,
        height: height.unsigned_abs(),
        subtype,
        frame_interval: interval,
    })
}

/// The width, height and frame period of a video media type's format block,
/// for the two `VIDEOINFOHEADER` variants.
///
/// # Safety
///
/// `media` must be a valid `AM_MEDIA_TYPE`.
unsafe fn video_info(media: &AM_MEDIA_TYPE) -> Option<(i32, i32, i64)> {
    if media.pbFormat.is_null() {
        return None;
    }
    let cb = media.cbFormat as usize;
    if media.formattype == FORMAT_VideoInfo {
        if cb < std::mem::size_of::<VIDEOINFOHEADER>() {
            return None;
        }
        // SAFETY: formattype and cbFormat confirm pbFormat holds a VIDEOINFOHEADER.
        let header = unsafe { &*(media.pbFormat.cast::<VIDEOINFOHEADER>()) };
        Some((
            header.bmiHeader.biWidth,
            header.bmiHeader.biHeight,
            header.AvgTimePerFrame,
        ))
    } else if media.formattype == FORMAT_VideoInfo2 {
        if cb < std::mem::size_of::<VIDEOINFOHEADER2>() {
            return None;
        }
        // SAFETY: formattype and cbFormat confirm pbFormat holds a VIDEOINFOHEADER2.
        let header = unsafe { &*(media.pbFormat.cast::<VIDEOINFOHEADER2>()) };
        Some((
            header.bmiHeader.biWidth,
            header.bmiHeader.biHeight,
            header.AvgTimePerFrame,
        ))
    } else {
        None
    }
}

/// How many ranked modes [`settle_mode`] tries before it gives up.
const MAX_MODE_TRIES: usize = 6;

/// Sets the best mode of `order` the camera accepts: the first whose
/// `SetFormat` succeeds and, for a mode expanded from a size-less range, whose
/// read-back shows the size that was asked for. A refusal is logged in one
/// line and the next-best mode is tried, at most [`MAX_MODE_TRIES`] times.
/// Returns the index of the mode and the mode the camera settled on (it may
/// clamp the rate, which is accepted as before).
fn settle_mode(
    config: &IAMStreamConfig,
    offered: &[Mode],
    media_types: &mut [OwnedMediaType],
    expanded: &[bool],
    order: &[usize],
    name: &str,
    logger: Option<&AppLogger>,
) -> Result<(usize, Mode), String> {
    let mut last = String::new();
    for &index in order.iter().take(MAX_MODE_TRIES) {
        let wanted = offered[index];
        let refusal = match set_mode(config, wanted, &mut media_types[index]) {
            Ok(settled)
                if expanded[index]
                    && (settled.width, settled.height) != (wanted.width, wanted.height) =>
            {
                format!("it runs {}x{} instead", settled.width, settled.height)
            }
            Ok(settled) => return Ok((index, settled)),
            Err(e) => e,
        };
        let line = format!(
            "Putting: DirectShow camera {name}: mode {} {}x{} @ {} fps refused ({refusal}); \
             trying the next best",
            wanted.subtype.label(),
            wanted.width,
            wanted.height,
            modes::interval_to_fps(wanted.frame_interval),
        );
        if let Some(logger) = logger {
            logger.info(line);
        }
        last = refusal;
    }
    Err(last)
}

/// Sets the camera to `mode` using the driver's own `AM_MEDIA_TYPE` copy and
/// returns the mode it settled on: the driver may clamp the rate, and
/// [`GetFormat`] tells what it chose.
///
/// [`GetFormat`]: IAMStreamConfig::GetFormat
fn set_mode(
    config: &IAMStreamConfig,
    mode: Mode,
    media: &mut OwnedMediaType,
) -> Result<Mode, String> {
    media.set_avg_time_per_frame(mode.frame_interval);
    unsafe { config.SetFormat(&media.0) }.map_err(|e| {
        format!(
            "the camera refuses the {} format: {e}",
            mode.subtype.label()
        )
    })?;

    // The rate the camera settled on.
    let actual = unsafe { config.GetFormat() }
        .map_err(|e| format!("the camera's format cannot be read back: {e}"))?;
    // SAFETY: GetFormat allocated the media type.
    let settled = unsafe { mode_of(actual) }.unwrap_or(mode);
    unsafe { delete_media_type(actual) };
    Ok(settled)
}

/// Releases the contents of an `AM_MEDIA_TYPE` the way the SDK's
/// `FreeMediaType` does: frees `pbFormat` and releases `pUnk`, without freeing
/// the `AM_MEDIA_TYPE` struct itself.
///
/// # Safety
///
/// `media` must hold a `CoTaskMemAlloc`-allocated `pbFormat` (or null) and a
/// valid `pUnk` (or `None`).
unsafe fn free_media_type(media: &mut AM_MEDIA_TYPE) {
    unsafe {
        if !media.pbFormat.is_null() {
            CoTaskMemFree(Some(media.pbFormat as *const c_void));
            media.pbFormat = ptr::null_mut();
            media.cbFormat = 0;
        }
        // Releasing the extension unknown, if there is one.
        let extension = std::mem::replace(&mut media.pUnk, std::mem::ManuallyDrop::new(None));
        drop(std::mem::ManuallyDrop::into_inner(extension));
    }
}

/// Frees an `AM_MEDIA_TYPE` the way the SDK's `DeleteMediaType` does: the
/// format block and the extension unknown, then the type itself.
///
/// # Safety
///
/// `media` must come from `GetStreamCaps` or `GetFormat`, and must not be used
/// afterwards.
unsafe fn delete_media_type(media: *mut AM_MEDIA_TYPE) {
    if media.is_null() {
        return;
    }
    // SAFETY: the pointer came from the COM call that allocated it.
    unsafe {
        free_media_type(&mut *media);
        CoTaskMemFree(Some(media as *const c_void));
    }
}
