//! Statically linked scalar bcdec/BC7Prep adapter. No DLL lookup or process.
use crate::{Error, Result, RgbaImage, MAX_PIXELS};
use std::{ffi::c_void, ptr};

extern "C" {
    fn dnf_bc7_decode_dds_limited(
        input: *const u8,
        len: usize,
        limit: usize,
        output: *mut *mut u8,
        width: *mut i32,
        height: *mut i32,
    ) -> i32;
    fn dnfvision_texture_free(output: *mut c_void);
    fn dnf_dxt_decode_dds_limited(
        input: *const u8,
        len: usize,
        limit: usize,
        output: *mut *mut u8,
        width: *mut i32,
        height: *mut i32,
    ) -> i32;
}

pub(crate) fn decode_dxt_dds(input: &[u8], format: i32) -> Result<RgbaImage> {
    if input.len() < 128 || !input.starts_with(b"DDS ") {
        return Err(Error::Invalid("DDS magic or truncated header".into()));
    }
    let expected = match format {
        0x12 => b"DXT1",
        0x13 => b"DXT3",
        0x14 => b"DXT5",
        _ => {
            return Err(Error::Unsupported(format!(
                "IMG DXT atlas format: 0x{format:x}"
            )))
        }
    };
    if &input[84..88] != expected {
        return Err(Error::Invalid(
            "IMG atlas format and DDS FourCC differ".into(),
        ));
    }
    let mut output = ptr::null_mut();
    let (mut width, mut height) = (0, 0);
    // Native bcdec validates the complete DDS block payload, clips edge blocks,
    // and returns malloc-owned RGBA bytes under the same limit as BC7.
    let code = unsafe {
        dnf_dxt_decode_dds_limited(
            input.as_ptr(),
            input.len(),
            MAX_PIXELS * 4,
            &mut output,
            &mut width,
            &mut height,
        )
    };
    if code != 0 {
        return Err(match code {
            4 => Error::Unsupported("DDS/DXT format".into()),
            8 => Error::Limit("DDS/DXT pixel count".into()),
            _ => Error::Invalid(format!("DDS/DXT decode error {code}")),
        });
    }
    if output.is_null() || width <= 0 || height <= 0 {
        if !output.is_null() {
            unsafe {
                dnfvision_texture_free(output.cast());
            }
        }
        return Err(Error::Invalid(
            "DDS/DXT decoder returned invalid pixels".into(),
        ));
    }
    let pixels = unsafe {
        std::slice::from_raw_parts(output, width as usize * height as usize * 4).to_vec()
    };
    unsafe {
        dnfvision_texture_free(output.cast());
    }
    RgbaImage::from_raw(width as u32, height as u32, pixels)
        .ok_or_else(|| Error::Invalid("DDS/DXT RGBA dimensions".into()))
}

pub(crate) fn decode_bc7_dds(input: &[u8]) -> Result<RgbaImage> {
    if !input.starts_with(b"DDS ") {
        return Err(Error::Invalid("DDS magic".into()));
    }
    let mut output = ptr::null_mut();
    let (mut width, mut height) = (0, 0);
    // The C++ function validates input ranges, dimensions and working-set limit.
    // On success it transfers exactly width*height*4 malloc-owned bytes to us.
    let code = unsafe {
        dnf_bc7_decode_dds_limited(
            input.as_ptr(),
            input.len(),
            MAX_PIXELS * 4,
            &mut output,
            &mut width,
            &mut height,
        )
    };
    if code != 0 {
        return Err(if code == 4 {
            Error::Unsupported("DDS/BC7 format".into())
        } else {
            Error::Invalid(format!("DDS/BC7 decode error {code}"))
        });
    }
    if output.is_null() || width <= 0 || height <= 0 {
        if !output.is_null() {
            unsafe {
                dnfvision_texture_free(output.cast());
            }
        }
        return Err(Error::Invalid("DDS decoder returned invalid pixels".into()));
    }
    let pixels = unsafe {
        std::slice::from_raw_parts(output, width as usize * height as usize * 4).to_vec()
    };
    unsafe {
        dnfvision_texture_free(output.cast());
    }
    RgbaImage::from_raw(width as u32, height as u32, pixels)
        .ok_or_else(|| Error::Invalid("DDS RGBA dimensions".into()))
}
