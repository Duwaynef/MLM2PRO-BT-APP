//! Turns the frames a DirectShow graph delivers into the tracker's RGB24.
//!
//! Platform-neutral on purpose: everything here works on plain byte buffers
//! and plain numbers, so the conversions are unit-tested on every OS.
//! [`super::graph`] (Windows only) feeds it the samples the Sample Grabber
//! hands over, with the geometry read from the connected media type.

/// The video subtypes the graph can be asked to deliver and this module can
/// decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subtype {
    /// `MEDIASUBTYPE_RGB24`: 24-bit BGR, packed, rows padded up to 4 bytes.
    Rgb24,
    /// `MEDIASUBTYPE_Y800` (or `GREY`/`Y8`): 8-bit grayscale.
    Grey,
    /// `MEDIASUBTYPE_YUY2`: 4:2:2 YCbCr, BT.601 limited range.
    Yuy2,
    /// `MEDIASUBTYPE_MJPG`: Motion JPEG.
    Mjpg,
    /// `MEDIASUBTYPE_UYVY`: 4:2:2, chroma first (U Y0 V Y1), BT.601 limited.
    Uyvy,
    /// `MEDIASUBTYPE_NV12`: planar Y, then interleaved U/V at half size.
    Nv12,
    /// `MEDIASUBTYPE_I420` / `IYUV`: planar Y, U, V (chroma at half size).
    I420,
    /// `MEDIASUBTYPE_YV12`: planar Y, V, U (chroma at half size).
    Yv12,
    /// `MEDIASUBTYPE_RGB32`: 32-bit BGRX (the fourth byte is ignored).
    Rgb32,
    /// `MEDIASUBTYPE_Y16`: 16-bit little-endian grayscale (high byte used).
    Y16,
}

impl Subtype {
    /// The subtype of a `MEDIATYPE_Video` media type, from its first DWORD —
    /// the FourCC. Every video subtype shares the `00AA00389B71` suffix, so
    /// the FourCC identifies it on its own.
    #[must_use]
    pub fn of_fourcc(data1: u32) -> Option<Self> {
        match data1 {
            0xe436_eb7d => Some(Self::Rgb24), // MEDIASUBTYPE_RGB24
            0x3030_3859 => Some(Self::Grey),  // MEDIASUBTYPE_Y800
            0x5945_5247 => Some(Self::Grey),  // MEDIASUBTYPE_GREY
            0x2020_3859 => Some(Self::Grey),  // MEDIASUBTYPE_Y8
            0x3259_5559 => Some(Self::Yuy2),  // MEDIASUBTYPE_YUY2
            0x4750_4a4d => Some(Self::Mjpg),  // MEDIASUBTYPE_MJPG
            // FourCC subtypes are {FourCC, 0000-0010-8000-00AA00389B71}; the
            // FourCC bytes read as ASCII little-endian ("UYVY" = 0x59565955).
            0x5956_5955 => Some(Self::Uyvy), // MEDIASUBTYPE_UYVY
            0x3231_564e => Some(Self::Nv12), // MEDIASUBTYPE_NV12
            0x3032_3449 => Some(Self::I420), // MEDIASUBTYPE_I420
            0x5655_5949 => Some(Self::I420), // MEDIASUBTYPE_IYUV
            0x3231_5659 => Some(Self::Yv12), // MEDIASUBTYPE_YV12
            // The RGB subtypes are one family (uuids.h: RGB24 = e436eb7d,
            // RGB32 = e436eb7e), the base GUID with the format in Data1.
            0xe436_eb7e => Some(Self::Rgb32), // MEDIASUBTYPE_RGB32
            0x2036_3159 => Some(Self::Y16),   // MEDIASUBTYPE_Y16 ("Y16 ")
            _ => None,
        }
    }

    /// The name the media type goes by, for error messages.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Rgb24 => "RGB24",
            Self::Grey => "Y800",
            Self::Yuy2 => "YUY2",
            Self::Mjpg => "MJPG",
            Self::Uyvy => "UYVY",
            Self::Nv12 => "NV12",
            Self::I420 => "I420",
            Self::Yv12 => "YV12",
            Self::Rgb32 => "RGB32",
            Self::Y16 => "Y16",
        }
    }
}

/// One frame as the graph delivered it.
pub struct RawFrame<'a> {
    pub subtype: Subtype,
    /// The sample's bytes.
    pub data: &'a [u8],
    pub width: u32,
    /// The format's `biHeight`. Only uncompressed RGB (RGB24, BI_RGB) is
    /// bottom-up when positive; YUY2 and FourCC mono (`Y800`/`GREY`/`Y8`) are
    /// always top-down regardless of sign.
    pub height: i32,
    /// Bytes per row including any padding. `0` derives it from `width`.
    pub stride: u32,
}

/// Converts `frame` into `out` as top-down RGB24 and resizes `out` to fit.
///
/// # Errors
///
/// Returns a description of what is wrong when the frame has no size, its
/// buffer is shorter than the format needs, a YUY2 frame is an odd number of
/// pixels wide, an MJPG picture is damaged or of another size than the format
/// announced, or the numbers do not fit. Never panics.
pub fn convert_to_rgb24(frame: &RawFrame, out: &mut Vec<u8>) -> Result<(), String> {
    let height = frame.height.unsigned_abs();
    if frame.width == 0 || height == 0 {
        return Err("the frame has no size".to_string());
    }
    match frame.subtype {
        Subtype::Rgb24 => convert_packed(frame, out, 3),
        Subtype::Grey => convert_packed(frame, out, 1),
        Subtype::Yuy2 => convert_yuy2(frame, out),
        Subtype::Mjpg => decode_mjpg(frame.data, frame.width, height, out),
        Subtype::Uyvy => convert_uyvy(frame, out),
        Subtype::Nv12 | Subtype::I420 | Subtype::Yv12 => convert_planar(frame, out),
        Subtype::Rgb32 => convert_packed(frame, out, 4),
        Subtype::Y16 => convert_packed(frame, out, 2),
    }
}

/// The byte count of a picture of `width` x `height` pixels at `bytes_per_pixel`
/// bytes each, checked.
fn picture_bytes(width: u32, height: u32, bytes_per_pixel: usize) -> Result<usize, String> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
        .ok_or_else(|| "the frame size is out of range".to_string())
}

/// The byte count of `height` rows of `stride` bytes, checked.
fn row_bytes_total(height: u32, stride: usize) -> Result<usize, String> {
    (height as usize)
        .checked_mul(stride)
        .ok_or_else(|| "the frame size is out of range".to_string())
}

/// Bytes per row: the format's own stride when it has one, else the packed
/// width padded up to a 4-byte boundary — what the DirectShow raw formats use.
fn stride_for(frame: &RawFrame, bytes_per_pixel: usize) -> Result<usize, String> {
    let packed = picture_bytes(frame.width, 1, bytes_per_pixel)?;
    let stride = if frame.stride > 0 {
        frame.stride as usize
    } else {
        packed.div_ceil(4) * 4
    };
    if stride < packed {
        return Err(format!(
            "the {} stride {} is less than the packed width {}",
            frame.subtype.label(),
            stride,
            packed
        ));
    }
    Ok(stride)
}

/// The offset of image row `y` in the sample, honouring the orientation: only
/// uncompressed RGB (RGB24, BI_RGB) is bottom-up when `biHeight` is positive;
/// YUY2 and FourCC mono (`Y800`/`GREY`/`Y8`) are always top-down.
fn row_offset(frame: &RawFrame, stride: usize, y: usize, height: usize) -> usize {
    if matches!(frame.subtype, Subtype::Rgb24 | Subtype::Rgb32) && frame.height > 0 {
        (height - 1 - y) * stride
    } else {
        y * stride
    }
}

/// Converts a packed per-pixel format to RGB24: `bytes_per_pixel` source bytes
/// per pixel, rows taken in picture order (the orientation is honoured), the
/// source row sliced to its packed width so the padding is skipped.
fn convert_packed(
    frame: &RawFrame,
    out: &mut Vec<u8>,
    bytes_per_pixel: usize,
) -> Result<(), String> {
    let height = frame.height.unsigned_abs();
    let stride = stride_for(frame, bytes_per_pixel)?;
    let needed = row_bytes_total(height, stride)?;
    if frame.data.len() < needed {
        return Err(format!(
            "the {} frame has {} bytes, less than the {} its size needs",
            frame.subtype.label(),
            frame.data.len(),
            needed
        ));
    }
    let row_bytes = frame.width as usize * bytes_per_pixel;
    let out_row_bytes = frame.width as usize * 3;
    out.resize(picture_bytes(frame.width, height, 3)?, 0);
    for y in 0..height as usize {
        let at = row_offset(frame, stride, y, height as usize);
        let row = &frame.data[at..at + row_bytes];
        let dst = &mut out[y * out_row_bytes..][..out_row_bytes];
        match bytes_per_pixel {
            // RGB24 stores blue first: swap the outer two bytes of each pixel.
            3 => {
                for (src, dst) in row
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<3>().0)
                {
                    dst.copy_from_slice(&[src[2], src[1], src[0]]);
                }
            }
            // BGRX: swap blue and red, drop the fourth byte.
            4 => {
                for (src, dst) in row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<3>().0)
                {
                    dst.copy_from_slice(&[src[2], src[1], src[0]]);
                }
            }
            // Y16: little-endian, so the high byte is the second one.
            2 => {
                for (src, dst) in row
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<3>().0)
                {
                    dst.copy_from_slice(&[src[1], src[1], src[1]]);
                }
            }
            // Greyscale: every channel takes the one byte.
            _ => {
                for (src, dst) in row.iter().zip(dst.as_chunks_mut::<3>().0) {
                    dst.copy_from_slice(&[*src, *src, *src]);
                }
            }
        }
    }
    Ok(())
}

/// Converts a YUY2 (4:2:2) frame to RGB24.
fn convert_yuy2(frame: &RawFrame, out: &mut Vec<u8>) -> Result<(), String> {
    if !frame.width.is_multiple_of(2) {
        return Err(format!(
            "the YUY2 frame is {} wide, which is not a whole number of pixel pairs",
            frame.width
        ));
    }
    let width = frame.width as usize;
    let height = frame.height.unsigned_abs() as usize;
    let stride = stride_for(frame, 2)?;
    let needed = row_bytes_total(frame.height.unsigned_abs(), stride)?;
    if frame.data.len() < needed {
        return Err(format!(
            "the YUY2 frame has {} bytes, less than the {} its size needs",
            frame.data.len(),
            needed
        ));
    }
    out.resize(
        picture_bytes(frame.width, frame.height.unsigned_abs(), 3)?,
        0,
    );
    for y in 0..height {
        let at = row_offset(frame, stride, y, height);
        let row = &frame.data[at..at + width * 2];
        let dst = &mut out[y * width * 3..][..width * 3];
        // Four bytes carry two pixels sharing one chroma pair.
        for (chunk, dst) in row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<6>().0)
        {
            let [r1, g1, b1] = yuy2_pixel(chunk[0], chunk[1], chunk[3]);
            let [r2, g2, b2] = yuy2_pixel(chunk[2], chunk[1], chunk[3]);
            dst[..3].copy_from_slice(&[r1, g1, b1]);
            dst[3..].copy_from_slice(&[r2, g2, b2]);
        }
    }
    Ok(())
}

/// Converts a UYVY (4:2:2, chroma first) frame to RGB24.
fn convert_uyvy(frame: &RawFrame, out: &mut Vec<u8>) -> Result<(), String> {
    if !frame.width.is_multiple_of(2) {
        return Err(format!(
            "the UYVY frame is {} wide, which is not a whole number of pixel pairs",
            frame.width
        ));
    }
    let width = frame.width as usize;
    let height = frame.height.unsigned_abs() as usize;
    let stride = stride_for(frame, 2)?;
    let needed = row_bytes_total(frame.height.unsigned_abs(), stride)?;
    if frame.data.len() < needed {
        return Err(format!(
            "the UYVY frame has {} bytes, less than the {} its size needs",
            frame.data.len(),
            needed
        ));
    }
    out.resize(
        picture_bytes(frame.width, frame.height.unsigned_abs(), 3)?,
        0,
    );
    for y in 0..height {
        let at = row_offset(frame, stride, y, height);
        let row = &frame.data[at..at + width * 2];
        let dst = &mut out[y * width * 3..][..width * 3];
        for (chunk, dst) in row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<6>().0)
        {
            dst[..3].copy_from_slice(&yuy2_pixel(chunk[1], chunk[0], chunk[2]));
            dst[3..].copy_from_slice(&yuy2_pixel(chunk[3], chunk[0], chunk[2]));
        }
    }
    Ok(())
}

/// Converts an NV12, I420 or YV12 frame (a full-size Y plane, then chroma at
/// half width and height, rounded up for odd sizes) to RGB24. The frame's
/// stride, when given, is the Y plane's; NV12 chroma rows use the same stride
/// (rounded up to even), I420/YV12 chroma rows half of it, rounded up. Always
/// top-down, whatever the sign of `biHeight`.
fn convert_planar(frame: &RawFrame, out: &mut Vec<u8>) -> Result<(), String> {
    let width = frame.width as usize;
    let height = frame.height.unsigned_abs() as usize;
    let stride = if frame.stride > 0 {
        frame.stride as usize
    } else {
        width
    };
    if stride < width {
        return Err(format!(
            "the {} stride {} is less than the width {}",
            frame.subtype.label(),
            stride,
            width
        ));
    }
    let nv12 = frame.subtype == Subtype::Nv12;
    let cstride = if nv12 {
        stride.div_ceil(2) * 2
    } else {
        stride.div_ceil(2)
    };
    let y_size = row_bytes_total(height as u32, stride)?;
    let c_size = row_bytes_total(height.div_ceil(2) as u32, cstride)?;
    let chroma_planes = if nv12 { 1 } else { 2 };
    let needed = c_size
        .checked_mul(chroma_planes)
        .and_then(|c| c.checked_add(y_size))
        .ok_or_else(|| "the frame size is out of range".to_string())?;
    if frame.data.len() < needed {
        return Err(format!(
            "the {} frame has {} bytes, less than the {} its size needs",
            frame.subtype.label(),
            frame.data.len(),
            needed
        ));
    }
    out.resize(picture_bytes(frame.width, height as u32, 3)?, 0);
    let y_plane = &frame.data[..y_size];
    let c_plane = &frame.data[y_size..];
    // Planar chroma: the first plane is U for I420, V for YV12.
    let (first, second) = c_plane.split_at(if nv12 { 0 } else { c_size });
    let (u_plane, v_plane) = if frame.subtype == Subtype::Yv12 {
        (second, first)
    } else {
        (first, second)
    };
    for y in 0..height {
        let luma_row = &y_plane[y * stride..][..width];
        let cy = y / 2;
        let dst = &mut out[y * width * 3..][..width * 3];
        for (x, (luma, dst)) in luma_row.iter().zip(dst.as_chunks_mut::<3>().0).enumerate() {
            let cx = x / 2;
            let (u, v) = if nv12 {
                let at = cy * cstride + cx * 2;
                (c_plane[at], c_plane[at + 1])
            } else {
                (u_plane[cy * cstride + cx], v_plane[cy * cstride + cx])
            };
            dst.copy_from_slice(&yuy2_pixel(*luma, u, v));
        }
    }
    Ok(())
}

/// One YUY2 pixel: BT.601 limited range, the same integer maths nokhwa applies
/// to its own YUYV frames (`yuyv444_to_rgb` in nokhwa-core), so a camera seen
/// through either path is coloured alike.
#[allow(clippy::many_single_char_names)]
fn yuy2_pixel(y: u8, u: u8, v: u8) -> [u8; 3] {
    let c298 = (i32::from(y) - 16) * 298;
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    let r = ((c298 + 409 * e + 128) >> 8).clamp(0, 255) as u8;
    let g = ((c298 - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
    let b = ((c298 + 516 * d + 128) >> 8).clamp(0, 255) as u8;
    [r, g, b]
}

/// Decodes a Motion JPEG frame into `out` as top-down RGB24. The decoder
/// panics on data too damaged to go on, so it runs behind the crash guard, as
/// the camera JPEG path in [`super::super::capture`] does.
fn decode_mjpg(data: &[u8], width: u32, height: u32, out: &mut Vec<u8>) -> Result<(), String> {
    crate::crash::guard(|| try_decode_mjpg(data, width, height, out))
        .unwrap_or_else(|_| Err("the camera sent a damaged picture".to_string()))
}

fn try_decode_mjpg(data: &[u8], width: u32, height: u32, out: &mut Vec<u8>) -> Result<(), String> {
    let text = |e: std::io::Error| e.to_string();
    let decoder = mozjpeg::Decompress::new_mem(data).map_err(text)?;
    let mut picture = decoder.rgb().map_err(text)?;
    let (w, h) = (picture.width(), picture.height());
    if (w as u32, h as u32) != (width, height) {
        return Err(format!("the MJPG picture is {w}x{h}, not {width}x{height}"));
    }
    out.resize(picture.min_flat_buffer_size(), 0);
    picture.read_scanlines_into::<u8>(out).map_err(text)?;
    picture.finish().map_err(text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG of one colour, as the camera sends it.
    fn jpeg(width: usize, height: usize, color: [u8; 3]) -> Vec<u8> {
        let mut encoder = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
        encoder.set_size(width, height);
        encoder.set_quality(90.0);
        let mut encoder = encoder.start_compress(Vec::new()).unwrap();
        encoder
            .write_scanlines(&color.repeat(width * height))
            .unwrap();
        encoder.finish().unwrap()
    }

    fn frame<'a>(
        subtype: Subtype,
        data: &'a [u8],
        width: u32,
        height: i32,
        stride: u32,
    ) -> RawFrame<'a> {
        RawFrame {
            subtype,
            data,
            width,
            height,
            stride,
        }
    }

    #[test]
    fn fourccs_identify_the_subtypes() {
        assert_eq!(Subtype::of_fourcc(0xe436_eb7d), Some(Subtype::Rgb24));
        assert_eq!(Subtype::of_fourcc(0x3030_3859), Some(Subtype::Grey));
        assert_eq!(Subtype::of_fourcc(0x5945_5247), Some(Subtype::Grey));
        assert_eq!(Subtype::of_fourcc(0x3259_5559), Some(Subtype::Yuy2));
        assert_eq!(Subtype::of_fourcc(0x4750_4a4d), Some(Subtype::Mjpg));
        assert_eq!(Subtype::of_fourcc(0x0000_0000), None, "unknown is an error");
    }

    /// RGB24 bottom-up: `biHeight` positive, first row in the buffer is the
    /// bottom one, rows padded to 4 bytes, bytes blue-first.
    #[test]
    fn rgb24_bottom_up_with_padding_is_flipped_and_unswapped() {
        // 3x2 picture: top row red/green/blue, bottom row white/black/gray.
        // Packed 3 bytes each, so a row is 9 bytes padded to a 12-byte stride.
        let mut data = Vec::new();
        // Bottom row first: B,G,R per pixel -> (0,0,0) (255,255,255) (128,128,128)
        data.extend([0x00, 0x00, 0x00]); // black:   B=0 G=0 R=0
        data.extend([0xFF, 0xFF, 0xFF]); // white
        data.extend([0x80, 0x80, 0x80]); // gray
        data.extend([0x00, 0x00, 0x00]); // row padding
                                         // Top row: red (R=255), green (G=255), blue (B=255)
        data.extend([0x00, 0x00, 0xFF]); // red
        data.extend([0x00, 0xFF, 0x00]); // green
        data.extend([0xFF, 0x00, 0x00]); // blue
        data.extend([0x00, 0x00, 0x00]); // row padding
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Rgb24, &data, 3, 2, 12), &mut out).unwrap();
        assert_eq!(out.len(), 3 * 2 * 3);
        // Top row of the picture, in RGB order.
        assert_eq!(&out[0..3], &[255, 0, 0]);
        assert_eq!(&out[3..6], &[0, 255, 0]);
        assert_eq!(&out[6..9], &[0, 0, 255]);
        // Bottom row.
        assert_eq!(&out[9..12], &[0, 0, 0]);
        assert_eq!(&out[12..15], &[255, 255, 255]);
        assert_eq!(&out[15..18], &[128, 128, 128]);
    }

    /// RGB24 top-down: `biHeight` negative, rows in picture order.
    #[test]
    fn rgb24_top_down_is_not_flipped() {
        let mut data = Vec::new();
        // Row 0 (top): red, red, red. Row 1: blue, blue, blue. Stride 12.
        for _ in 0..3 {
            data.extend([0x00, 0x00, 0xFF]);
        }
        data.extend([0x00, 0x00, 0x00]);
        for _ in 0..3 {
            data.extend([0xFF, 0x00, 0x00]);
        }
        data.extend([0x00, 0x00, 0x00]);
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Rgb24, &data, 3, -2, 12), &mut out).unwrap();
        assert_eq!(&out[0..3], &[255, 0, 0]);
        assert_eq!(&out[6..9], &[255, 0, 0]);
        assert_eq!(&out[9..12], &[0, 0, 255]);
        assert_eq!(&out[15..18], &[0, 0, 255]);
    }

    /// The stride is derived from the width when the format does not say: a
    /// 5-pixel-wide RGB24 row is 15 bytes, padded to 16.
    #[test]
    fn rgb24_stride_is_derived_when_absent() {
        let mut out = Vec::new();
        // Width 5 needs a 16-byte row; 3 bytes are there -> too short.
        let short = [0x11, 0x22, 0x33];
        assert!(convert_to_rgb24(&frame(Subtype::Rgb24, &short, 5, 1, 0), &mut out).is_err());
        let mut data = short.to_vec();
        data.resize(16, 0);
        convert_to_rgb24(&frame(Subtype::Rgb24, &data, 5, 1, 0), &mut out).unwrap();
        assert_eq!(out.len(), 5 * 3);
        assert_eq!(&out[0..3], &[0x33, 0x22, 0x11]);
    }

    #[test]
    fn grey_expands_to_rgb() {
        // 2x1: 0x40 and 0xC0, stride 4 (padded), top-down.
        let data = [0x40, 0xC0, 0x00, 0x00];
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Grey, &data, 2, 1, 4), &mut out).unwrap();
        assert_eq!(&out[0..3], &[0x40, 0x40, 0x40]);
        assert_eq!(&out[3..6], &[0xC0, 0xC0, 0xC0]);
    }

    #[test]
    fn grey_positive_bi_height_stays_top_down() {
        // 2x2 with positive biHeight: FourCC mono is always top-down.
        let data = [0x10, 0x20, 0x00, 0x00, 0xC0, 0xD0, 0x00, 0x00];
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Grey, &data, 2, 2, 4), &mut out).unwrap();
        assert_eq!(&out[0..3], &[0x10, 0x10, 0x10]);
        assert_eq!(&out[3..6], &[0x20, 0x20, 0x20]);
        assert_eq!(&out[6..9], &[0xC0, 0xC0, 0xC0]);
        assert_eq!(&out[9..12], &[0xD0, 0xD0, 0xD0]);
    }

    #[test]
    fn yuy2_positive_bi_height_stays_top_down() {
        // 2x2 with positive biHeight: row 0 black (Y=16), row 1 white (Y=235).
        let data = [16, 128, 16, 128, 235, 128, 235, 128];
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Yuy2, &data, 2, 2, 4), &mut out).unwrap();
        assert_eq!(&out[0..6], &[0, 0, 0, 0, 0, 0]);
        assert_eq!(&out[6..12], &[255, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn yuy2_known_pixels() {
        // One 2-pixel pair: Y0=16 U=128 V=128 (black), Y1=235 U=128 V=128
        // (white). Limited range: 16 is black, 235 is white.
        let data = [16, 128, 235, 128];
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Yuy2, &data, 2, 1, 4), &mut out).unwrap();
        assert_eq!(&out[0..3], &[0, 0, 0], "Y=16 is black");
        assert_eq!(&out[3..6], &[255, 255, 255], "Y=235 is white");

        // A chroma-carrying pixel, pinned to the formula's output (including
        // its clamping): Y=100 U=90 V=240.
        let data = [100, 90, 100, 240];
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Yuy2, &data, 2, 1, 4), &mut out).unwrap();
        assert_eq!(&out[0..3], &[255, 22, 21]);
        assert_eq!(&out[3..6], &[255, 22, 21], "same chroma, same colour");
    }

    #[test]
    fn yuy2_rejects_odd_widths_and_short_buffers() {
        let data = [0u8; 8];
        let mut out = Vec::new();
        assert!(convert_to_rgb24(&frame(Subtype::Yuy2, &data, 3, 1, 8), &mut out).is_err());
        assert!(convert_to_rgb24(&frame(Subtype::Yuy2, &data[..2], 2, 1, 4), &mut out).is_err());
    }

    #[test]
    fn mjpg_round_trips_through_the_encoder() {
        let data = jpeg(8, 6, [200, 60, 30]);
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Mjpg, &data, 8, 6, 0), &mut out).unwrap();
        assert_eq!(out.len(), 8 * 6 * 3);
        for (got, want) in out[..3].iter().zip([200u8, 60, 30]) {
            assert!(got.abs_diff(want) < 6, "{:?}", &out[..3]);
        }
        // A picture of another size than the format announced is an error.
        assert!(convert_to_rgb24(&frame(Subtype::Mjpg, &data, 4, 4, 0), &mut out).is_err());
        // Damaged data does not panic.
        assert!(convert_to_rgb24(&frame(Subtype::Mjpg, b"nonsense", 8, 6, 0), &mut out).is_err());
        assert!(convert_to_rgb24(&frame(Subtype::Mjpg, &data[..10], 8, 6, 0), &mut out).is_err());
    }

    #[test]
    fn new_fourccs_identify_their_subtypes() {
        assert_eq!(Subtype::of_fourcc(0x5956_5955), Some(Subtype::Uyvy));
        assert_eq!(Subtype::of_fourcc(0x3231_564e), Some(Subtype::Nv12));
        assert_eq!(Subtype::of_fourcc(0x3032_3449), Some(Subtype::I420));
        assert_eq!(Subtype::of_fourcc(0x5655_5949), Some(Subtype::I420));
        assert_eq!(Subtype::of_fourcc(0x3231_5659), Some(Subtype::Yv12));
        assert_eq!(Subtype::of_fourcc(0xe436_eb7e), Some(Subtype::Rgb32));
        assert_eq!(Subtype::of_fourcc(0x2036_3159), Some(Subtype::Y16));
        // The ASCII spelling is what the constants mean.
        assert_eq!(u32::from_le_bytes(*b"UYVY"), 0x5956_5955);
        assert_eq!(u32::from_le_bytes(*b"NV12"), 0x3231_564e);
        assert_eq!(u32::from_le_bytes(*b"I420"), 0x3032_3449);
        assert_eq!(u32::from_le_bytes(*b"IYUV"), 0x5655_5949);
        assert_eq!(u32::from_le_bytes(*b"YV12"), 0x3231_5659);
        assert_eq!(u32::from_le_bytes(*b"Y16 "), 0x2036_3159);
    }

    #[test]
    fn uyvy_known_pixels() {
        // U Y0 V Y1: black and white sharing neutral chroma; the second row
        // is pinned to the YUY2 formula's output for Y=100 U=90 V=240.
        let data = [128, 16, 128, 235, 90, 100, 240, 100];
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Uyvy, &data, 2, 2, 4), &mut out).unwrap();
        assert_eq!(&out[0..6], &[0, 0, 0, 255, 255, 255]);
        assert_eq!(&out[6..9], &[255, 22, 21]);
        assert_eq!(&out[9..12], &[255, 22, 21]);
        assert!(convert_to_rgb24(&frame(Subtype::Uyvy, &data, 3, 1, 8), &mut out).is_err());
    }

    /// 2x2 picture, one chroma sample: Y = 16, 235, 235, 16, U=90, V=240.
    fn planar_check(subtype: Subtype, data: &[u8]) {
        let mut out = Vec::new();
        convert_to_rgb24(&frame(subtype, data, 2, 2, 0), &mut out).unwrap();
        assert_eq!(out.len(), 12);
        assert_eq!(&out[0..3], yuy2_pixel(16, 90, 240));
        assert_eq!(&out[3..6], yuy2_pixel(235, 90, 240));
        assert_eq!(&out[6..9], yuy2_pixel(235, 90, 240));
        assert_eq!(&out[9..12], yuy2_pixel(16, 90, 240));
        // The sign of biHeight does not flip YUV.
        convert_to_rgb24(&frame(subtype, data, 2, -2, 0), &mut out).unwrap();
        assert_eq!(&out[0..3], yuy2_pixel(16, 90, 240));
        assert!(convert_to_rgb24(&frame(subtype, &data[..5], 2, 2, 0), &mut out).is_err());
    }

    #[test]
    fn nv12_i420_and_yv12_decode() {
        planar_check(Subtype::Nv12, &[16, 235, 235, 16, 90, 240]);
        planar_check(Subtype::I420, &[16, 235, 235, 16, 90, 240]);
        planar_check(Subtype::Yv12, &[16, 235, 235, 16, 240, 90]);
    }

    #[test]
    fn planar_formats_handle_odd_sizes() {
        // 3x3: chroma is 2x2; each pixel takes the chroma of its 2x2 block.
        let mut i420 = vec![16u8; 9];
        i420.extend([128, 128, 128, 90]); // U
        i420.extend([128, 128, 128, 240]); // V
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::I420, &i420, 3, 3, 0), &mut out).unwrap();
        assert_eq!(out.len(), 27);
        assert_eq!(&out[0..3], &[0, 0, 0]);
        assert_eq!(&out[24..27], yuy2_pixel(16, 90, 240)); // bottom-right
                                                           // NV12: chroma rows are 4 bytes (2 pairs).
        let mut nv12 = vec![16u8; 9];
        nv12.extend([128, 128, 128, 128, 128, 128, 90, 240]);
        convert_to_rgb24(&frame(Subtype::Nv12, &nv12, 3, 3, 0), &mut out).unwrap();
        assert_eq!(&out[24..27], yuy2_pixel(16, 90, 240));
        assert_eq!(&out[0..3], &[0, 0, 0]);
    }

    #[test]
    fn rgb32_bottom_up_and_top_down() {
        // 2x2 BGRX. The bottom row comes first when biHeight is positive.
        let data = [
            0x00, 0x00, 0xFF, 0x77, // bottom-left: red
            0xFF, 0x00, 0x00, 0x77, // bottom-right: blue
            0x00, 0xFF, 0x00, 0x00, // top-left: green
            0xFF, 0xFF, 0xFF, 0x00, // top-right: white
        ];
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Rgb32, &data, 2, 2, 8), &mut out).unwrap();
        assert_eq!(&out[0..6], &[0, 255, 0, 255, 255, 255]);
        assert_eq!(&out[6..12], &[255, 0, 0, 0, 0, 255]);
        convert_to_rgb24(&frame(Subtype::Rgb32, &data, 2, -2, 0), &mut out).unwrap();
        assert_eq!(&out[0..6], &[255, 0, 0, 0, 0, 255]);
        assert_eq!(&out[6..12], &[0, 255, 0, 255, 255, 255]);
        // An odd width is legal for RGB32.
        let odd = [
            0x00, 0x00, 0xFF, 0, 0x00, 0xFF, 0x00, 0, 0xFF, 0x00, 0x00, 0,
        ];
        convert_to_rgb24(&frame(Subtype::Rgb32, &odd, 3, -1, 0), &mut out).unwrap();
        assert_eq!(out, [255, 0, 0, 0, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn y16_uses_the_high_byte() {
        // 3 wide: 6 bytes, padded to an 8-byte row.
        let data = [0xFF, 0x40, 0x00, 0xC0, 0x12, 0x34, 0, 0];
        let mut out = Vec::new();
        convert_to_rgb24(&frame(Subtype::Y16, &data, 3, 1, 0), &mut out).unwrap();
        assert_eq!(out, [0x40, 0x40, 0x40, 0xC0, 0xC0, 0xC0, 0x34, 0x34, 0x34]);
    }

    #[test]
    fn wrong_sizes_and_buffers_are_errors_not_panics() {
        let data = vec![0u8; 64];
        let mut out = Vec::new();
        // No size.
        assert!(convert_to_rgb24(&frame(Subtype::Rgb24, &data, 0, 0, 0), &mut out).is_err());
        // Buffer shorter than the format needs.
        assert!(convert_to_rgb24(&frame(Subtype::Rgb24, &data, 100, 100, 0), &mut out).is_err());
        // A stride smaller than the packed width.
        assert!(convert_to_rgb24(&frame(Subtype::Rgb24, &data, 4, 1, 2), &mut out).is_err());
        // Out of range numbers.
        assert!(convert_to_rgb24(
            &frame(Subtype::Rgb24, &data, u32::MAX, i32::MAX, 0),
            &mut out
        )
        .is_err());
    }
}
