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
//! 4. The graph runs on its own thread; dropping the camera stops it, joins
//!    the thread and releases every COM object.

// The qedit interfaces below are declared in COM's PascalCase, as the headers
// and the windows crate's own bindings name them; the macro turns those names
// into vtable fields and trait methods too.
#![allow(non_snake_case)]

use super::convert::{self, RawFrame, Subtype};
use super::modes::{self, Mode, Request};
use crate::putting_tracker::capture::CameraMode;
use nokhwa::utils::{FrameFormat, Resolution};
use nokhwa::{Buffer, NokhwaError};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{w, implement, interface, IUnknown, IUnknown_Vtbl, GUID, HRESULT, Interface};
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, E_NOTIMPL};
use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::Media::DirectShow::{
    IBaseFilter, ICaptureGraphBuilder2, ICreateDevEnum, IGraphBuilder, IAMStreamConfig,
    IMediaControl, IPin, VIDEO_STREAM_CONFIG_CAPS,
};
use windows::Win32::Media::MediaFoundation::{
    AM_MEDIA_TYPE, CLSID_CaptureGraphBuilder2, CLSID_FilterGraph, CLSID_SystemDeviceEnum,
    CLSID_VideoInputDeviceCategory, FORMAT_VideoInfo, FORMAT_VideoInfo2, MEDIATYPE_Video,
    MEDIASUBTYPE_MJPG, MEDIASUBTYPE_RGB24, MEDIASUBTYPE_YUY2, PIN_CATEGORY_CAPTURE,
    PIN_CATEGORY_PREVIEW, VIDEOINFOHEADER, VIDEOINFOHEADER2,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IBindCtx,
    IEnumMoniker, IErrorLog, IMoniker, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
use windows::Win32::System::Variant::{VariantClear, VariantInit, VT_BSTR};

/// The qedit classes and interfaces the windows-rs metadata does not carry.
/// The values are the documented ones from `qedit.h` (the same ones OpenCV's
/// DirectShow path uses).
const CLSID_SAMPLE_GRABBER: GUID = GUID::from_u128(0xc1f400a0_3f08_11d3_9f0b_006008039e37);
const CLSID_NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);
/// `MEDIASUBTYPE_Y800`, which the windows-rs metadata does not carry: the
/// 'Y800' FourCC with the video subtypes' `00AA00389B71` suffix.
const MEDIASUBTYPE_Y800: GUID = GUID::from_u128(0x3030_3859_0000_0010_8000_00aa_0038_9b71);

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
    /// The media type the graph actually connected; free it with
    /// [`delete_media_type`].
    unsafe fn GetConnectedMediaType(&self, ppmt: *mut *mut AM_MEDIA_TYPE) -> HRESULT;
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

/// A COM reference moved to the graph's thread. windows-rs interfaces are
/// raw pointers and so not `Send`; this one is confined to the single thread
/// it was moved to, which is the standard DirectShow pattern: the capture
/// thread runs the graph, and the session stops it through its own reference.
struct SendCom<T>(T);

// SAFETY: the reference never leaves the thread that owns it, and the filter
// graph is built to be stopped from another thread than the one running it.
unsafe impl Send for SendCom<IMediaControl> {}

/// COM on the thread that uses it: every COM call of a session happens on the
/// thread that opened it (and on the one that drops it), so the initialization
/// must outlive the session. Multi-threaded, like the graph's own thread: no
/// callback touches COM, and the filters are all free-threaded.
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
    let enum_dev: ICreateDevEnum = unsafe {
        CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER)
    }
    .map_err(|e| format!("the system device enumerator is unavailable: {e}"))?;
    let mut monikers: Option<IEnumMoniker> = None;
    unsafe {
        enum_dev.CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut monikers, 0)
    }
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
    let enum_dev: ICreateDevEnum = unsafe {
        CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER)
    }
    .map_err(|e| format!("the system device enumerator is unavailable: {e}"))?;
    let mut monikers: Option<IEnumMoniker> = None;
    unsafe {
        enum_dev.CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut monikers, 0)
    }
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
/// it, else the name (as [`super::merge`] decides).
fn same_device(name: &str, path: &str, wanted: &DshowDevice) -> bool {
    if !path.is_empty() && !wanted.path.is_empty() {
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
    /// The format's `biHeight`: positive is bottom-up (first row last).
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

/// An open DirectShow camera. The graph runs on [`Self::thread`]; the grabber
/// delivers converted frames through [`Self::rx`]. Dropping it stops the graph,
/// joins the thread and releases every COM object.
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
    thread: Option<std::thread::JoinHandle<()>>,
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
        // Stop unblocks Run on the graph thread. Joining before the COM objects
        // go means no callback can be in flight when they are released.
        unsafe {
            let _ = self.control.Stop();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // The interfaces, the grabber's hold on the callback and the COM
        // initialization release with the fields, in declaration order.
    }
}

impl DshowCamera {
    /// Opens `device` (found again by its `DevicePath`, or by name when the
    /// filter does not report one) in the mode [`modes::pick`] chooses for
    /// `request`.
    pub fn open(device: &DshowDevice, request: Request) -> Result<Self, String> {
        let com = ComGuard::new()?;
        let source = bind_source(device)?;
        let graph: IGraphBuilder = unsafe {
            CoCreateInstance(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| format!("the filter graph cannot be created: {e}"))?;
        let builder: ICaptureGraphBuilder2 = unsafe {
            CoCreateInstance(&CLSID_CaptureGraphBuilder2, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| format!("the capture graph builder cannot be created: {e}"))?;
        unsafe { builder.SetFiltergraph(&graph) }
            .map_err(|e| format!("the graph cannot take the builder: {e}"))?;
        unsafe { graph.AddFilter(&source, w!("capture source")) }
            .map_err(|e| format!("the camera cannot join the graph: {e}"))?;

        let config = find_stream_config(&source)?;
        let offered = stream_modes(&config)?;
        let Some(index) = modes::pick(&offered, request) else {
            return Err(format!("{} offers no usable mode", device.name));
        };
        let mode = set_mode(&config, offered[index])?;

        // The Sample Grabber and the null renderer the stream ends in.
        let grabber_filter: IBaseFilter = unsafe {
            CoCreateInstance(&CLSID_SAMPLE_GRABBER, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| {
            format!("the Sample Grabber cannot be created (is qedit.dll available?): {e}")
        })?;
        let grabber = grabber_filter
            .cast::<ISampleGrabber>()
            .map_err(|e| format!("the Sample Grabber offers no ISampleGrabber: {e}"))?;
        unsafe { grabber.SetOneShot(0) }
            .ok()
            .map_err(|e| format!("the grabber refuses one-shot: {e}"))?;
        // The grabber's preferred type: the subtype alone, no format block —
        // as OpenCV's DirectShow path does; the graph negotiates the rest.
        let preferred = AM_MEDIA_TYPE {
            majortype: MEDIATYPE_Video,
            subtype: subtype_guid(mode.subtype),
            formattype: FORMAT_VideoInfo,
            ..Default::default()
        };
        unsafe { grabber.SetMediaType(&preferred as *const AM_MEDIA_TYPE) }
            .ok()
            .map_err(|e| format!("the grabber refuses the format: {e}"))?;
        unsafe { grabber.SetBufferSamples(1) }
            .ok()
            .map_err(|e| format!("the grabber refuses buffered samples: {e}"))?;
        let null_renderer: IBaseFilter = unsafe {
            CoCreateInstance(&CLSID_NULL_RENDERER, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| {
            format!("the null renderer cannot be created (is qedit.dll available?): {e}")
        })?;
        unsafe { graph.AddFilter(&null_renderer, w!("null renderer")) }
            .map_err(|e| format!("the null renderer cannot join the graph: {e}"))?;

        // Capture pin -> grabber -> null renderer. Some cameras keep the
        // streaming pin in the preview category.
        let rendered = unsafe {
            builder.RenderStream(
                Some(&PIN_CATEGORY_CAPTURE),
                &MEDIATYPE_Video,
                &source,
                &grabber_filter,
                &null_renderer,
            )
        };
        if rendered.is_err() {
            unsafe {
                builder.RenderStream(
                    Some(&PIN_CATEGORY_PREVIEW),
                    &MEDIATYPE_Video,
                    &source,
                    &grabber_filter,
                    &null_renderer,
                )
            }
            .map_err(|e| format!("the graph cannot be connected: {e}"))?;
        }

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
        // The graph's thread stops it through its own reference.
        let thread_control = SendCom(control.clone());
        let thread = std::thread::Builder::new()
            .name("dshow-capture".into())
            .spawn(move || {
                // COM on the graph's thread, for the filters running on it.
                let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                // Blocks until Stop. A failed Run ends the session: frame()
                // then reports the channel closed and the camera reopens.
                unsafe {
                    let _ = thread_control.0.Run();
                }
                // The reference is released before COM goes away on this thread.
                drop(thread_control);
                if hr.is_ok() {
                    unsafe { CoUninitialize() };
                }
            })
            .map_err(|e| format!("the capture thread cannot be started: {e}"))?;

        let camera_modes = camera_modes(&offered);
        let chosen = CameraMode {
            width: mode.width,
            height: mode.height,
            fps: modes::interval_to_fps(mode.frame_interval),
        };
        Ok(Self {
            rx,
            control: control.clone(),
            graph,
            builder,
            source,
            grabber_filter,
            grabber,
            null_renderer,
            sink,
            alive,
            thread: Some(thread),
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
            Err(RecvTimeoutError::Disconnected) => {
                Err(NokhwaError::ReadFrameError("the capture graph stopped".to_string()))
            }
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
        .map(|m| {
            CameraMode {
                width: m.width,
                height: m.height,
                fps: modes::interval_to_fps(m.frame_interval),
            }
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
        // Positive: bottom-up, as the format was set.
        height: i32::try_from(mode.height).unwrap_or(i32::MAX),
        stride: 0, // derived from the width
    }
}

/// The geometry of the frames the grabber actually delivers, from the connected
/// media type; `None` when it cannot be read.
fn connected_layout(grabber: &ISampleGrabber) -> Option<Layout> {
    let mut connected: *mut AM_MEDIA_TYPE = ptr::null_mut();
    if unsafe { grabber.GetConnectedMediaType(&mut connected) }.is_err() || connected.is_null() {
        return None;
    }
    // SAFETY: the grabber allocated the type and its format block.
    unsafe {
        let layout = parse_layout(&*connected);
        // Always freed, whatever the type turned out to be.
        delete_media_type(connected);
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

/// The modes the camera's capture pin offers.
fn stream_modes(config: &IAMStreamConfig) -> Result<Vec<Mode>, String> {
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
    let mut out = Vec::new();
    for index in 0..count {
        let mut media: *mut AM_MEDIA_TYPE = ptr::null_mut();
        // One bad capability does not sink the list.
        if unsafe { config.GetStreamCaps(index, &mut media, caps.as_mut_ptr()) }.is_err()
            || media.is_null()
        {
            continue;
        }
        // SAFETY: GetStreamCaps allocated the media type.
        let mode = unsafe { mode_of(media) };
        unsafe { delete_media_type(media) };
        if let Some(mode) = mode {
            out.push(mode);
        }
    }
    Ok(out)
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
    if media.formattype == FORMAT_VideoInfo {
        // SAFETY: the format type says pbFormat holds a VIDEOINFOHEADER.
        let header = unsafe { &*(media.pbFormat.cast::<VIDEOINFOHEADER>()) };
        Some((
            header.bmiHeader.biWidth,
            header.bmiHeader.biHeight,
            header.AvgTimePerFrame,
        ))
    } else if media.formattype == FORMAT_VideoInfo2 {
        // SAFETY: the format type says pbFormat holds a VIDEOINFOHEADER2.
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

/// Sets the camera to `mode` and returns the mode it settled on: the driver
/// may clamp the rate, and [`GetFormat`] tells what it chose.
///
/// [`GetFormat`]: IAMStreamConfig::GetFormat
fn set_mode(config: &IAMStreamConfig, mode: Mode) -> Result<Mode, String> {
    let header = VIDEOINFOHEADER {
        AvgTimePerFrame: mode.frame_interval,
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: mode.width as i32,
            biHeight: i32::try_from(mode.height)
                .map_err(|_| "the mode is too large".to_string())?,
            biPlanes: 1,
            biBitCount: bits_per_pixel(mode.subtype),
            // MJPG carries its FourCC; the raw formats are BI_RGB.
            biCompression: if mode.subtype == Subtype::Mjpg {
                0x4750_4a4d
            } else {
                0
            },
            ..Default::default()
        },
        ..Default::default()
    };

    let size = std::mem::size_of::<VIDEOINFOHEADER>();
    let format = unsafe { CoTaskMemAlloc(size) }.cast::<VIDEOINFOHEADER>();
    if format.is_null() {
        return Err("out of memory setting the camera's format".to_string());
    }
    // SAFETY: CoTaskMemAlloc returned `size` writable bytes.
    unsafe { format.write(header) };
    let media = AM_MEDIA_TYPE {
        majortype: MEDIATYPE_Video,
        subtype: subtype_guid(mode.subtype),
        formattype: FORMAT_VideoInfo,
        pbFormat: format.cast::<u8>(),
        ..Default::default()
    };
    let set = unsafe { config.SetFormat(&media) };
    unsafe { CoTaskMemFree(Some(format as *const c_void)) };
    set.map_err(|e| {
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

fn bits_per_pixel(subtype: Subtype) -> u16 {
    match subtype {
        Subtype::Rgb24 | Subtype::Mjpg => 24,
        Subtype::Grey => 8,
        Subtype::Yuy2 => 16,
    }
}

fn subtype_guid(subtype: Subtype) -> GUID {
    match subtype {
        Subtype::Rgb24 => MEDIASUBTYPE_RGB24,
        Subtype::Grey => MEDIASUBTYPE_Y800,
        Subtype::Yuy2 => MEDIASUBTYPE_YUY2,
        Subtype::Mjpg => MEDIASUBTYPE_MJPG,
    }
}

/// Frees an `AM_MEDIA_TYPE` the way the SDK's `DeleteMediaType` does: the
/// format block and the extension unknown, then the type itself.
///
/// # Safety
///
/// `media` must come from `GetStreamCaps`, `GetFormat` or
/// `GetConnectedMediaType`, and must not be used afterwards.
unsafe fn delete_media_type(media: *mut AM_MEDIA_TYPE) {
    if media.is_null() {
        return;
    }
    // SAFETY: the pointer came from the COM call that allocated it.
    unsafe {
        if !(*media).pbFormat.is_null() {
            CoTaskMemFree(Some((*media).pbFormat as *const c_void));
            (*media).pbFormat = ptr::null_mut();
        }
        // Releasing the extension unknown, if there is one.
        let extension =
            std::mem::replace(&mut (*media).pUnk, std::mem::ManuallyDrop::new(None));
        drop(std::mem::ManuallyDrop::into_inner(extension));
        CoTaskMemFree(Some(media as *const c_void));
    }
}