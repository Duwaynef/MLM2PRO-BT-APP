//! The DirectShow fallback: cameras that Media Foundation cannot see.
//!
//! A 64-bit process only sees 64-bit registered filters, and vendor
//! DirectShow-only cameras (an SVBony SV305 Pro astro camera, for one) are
//! registered under `CLSID_VideoInputDeviceCategory` without the KS/PnP
//! properties Media Foundation's `MFEnumDeviceSources` requires — so nokhwa
//! (Media Foundation only) never lists them while DirectShow does. This module
//! enumerates those devices, captures them, and hands the frames to the
//! tracker exactly like the nokhwa path does.
//!
//! Frame delivery is the **ISampleGrabber** filter (the qedit one), declared
//! here with [`windows_core::interface`] because it is not in the windows-rs
//! metadata: `qedit.dll` ships on every client Windows, and when its
//! `CLSID_SampleGrabber` or `CLSID_NullRenderer` cannot be created the open
//! fails with a clear error instead. The alternative — a hand-written sink
//! filter (`IBaseFilter` + `IPin` + `IMemInputPin`) — would be far more code
//! for the same frames: the graph then connects the camera's capture pin
//! through the grabber to a null renderer (`ICaptureGraphBuilder2::
//! RenderStream`), the grabber calls [`FrameSink`]'s `BufferCB` with each
//! sample, and [`convert`] turns it into the tracker's RGB24. The graph runs
//! on the opening thread; dropping the camera stops it and releases everything.
//!
//! The three platform-neutral pieces are unit-tested on every OS:
//! [`convert`] (frame decoding), [`modes`] (the mode choice) and [`merge`]
//! (the camera list). [`graph`] is the Windows-only COM code.

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub mod convert;
#[cfg(target_os = "windows")]
pub mod graph;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub mod merge;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub mod modes;
