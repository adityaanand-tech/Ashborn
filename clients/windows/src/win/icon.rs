//! Crisp anti-aliased Canopy `#FF6233` DropMark icon generator for Win32
//! window, taskbar, Alt+Tab, and system tray `HICON` handles.

use std::ffi::c_void;

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct IconInfo {
    f_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    hbm_mask: *mut c_void,
    hbm_color: *mut c_void,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateDIBSection(
        hdc: *mut c_void,
        pbmi: *const BitmapInfoHeader,
        usage: u32,
        ppv_bits: *mut *mut c_void,
        h_section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn CreateBitmap(width: i32, height: i32, planes: u32, bit_count: u32, bits: *const c_void) -> *mut c_void;
    fn DeleteObject(ho: *mut c_void) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateIconIndirect(piconinfo: *const IconInfo) -> isize;
}

fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

fn blend_pixel(dst: &mut [u8], r: u8, g: u8, b: u8, a: f32) {
    let sa = clamp01(a);
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0001 {
        dst.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    let mix = |fg: u8, bg: u8| -> u8 {
        let num = (fg as f32 / 255.0) * sa + (bg as f32 / 255.0) * da * (1.0 - sa);
        ((num / out_a) * 255.0).round().clamp(0.0, 255.0) as u8
    };
    dst[0] = mix(b, dst[0]);
    dst[1] = mix(g, dst[1]);
    dst[2] = mix(r, dst[2]);
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Rasterize the Canopy DropMark glyph as top-down BGRA pixels (`size x size`).
pub fn render_drop_mark_bgra(size: u32) -> Vec<u8> {
    let s = size.max(8) as usize;
    let mut px = vec![0u8; s * s * 4];
    let sf = s as f32;
    let cx = sf * 0.5;
    let cy = sf * 0.5;
    let half = sf * 0.44;
    let rad = sf * 0.24;

    for y in 0..s {
        for x in 0..s {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let idx = (y * s + x) * 4;

            // Signed distance to rounded square background.
            let qx = (fx - cx).abs() - (half - rad);
            let qy = (fy - cy).abs() - (half - rad);
            let dist_sq = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad;
            let bg_a = clamp01(0.5 - dist_sq);
            if bg_a > 0.0 {
                // Subtle warm coral vertical gradient (#FF7645 -> #EE4C1D).
                let t = clamp01(fy / sf);
                let r = (255.0 - 17.0 * t).round() as u8;
                let g = (118.0 - 42.0 * t).round() as u8;
                let b = (69.0 - 40.0 * t).round() as u8;
                blend_pixel(&mut px[idx..idx + 4], r, g, b, bg_a);
            }

            // Inner white parachute/canopy arc (upper semicircle) + drop dot below.
            let ux = (fx - cx) / (sf * 0.25);
            let uy = (fy - sf * 0.46) / (sf * 0.21);
            let ell = ux.hypot(uy);
            if uy <= 0.12 {
                let arc_a = clamp01((1.0 - ell) * sf * 0.22);
                if arc_a > 0.0 {
                    blend_pixel(&mut px[idx..idx + 4], 255, 255, 255, arc_a);
                }
            }

            // Canopy bottom line / droplet body.
            let dot_d = (fx - cx).hypot(fy - sf * 0.67) - sf * 0.085;
            let dot_a = clamp01(0.5 - dot_d);
            if dot_a > 0.0 {
                blend_pixel(&mut px[idx..idx + 4], 255, 255, 255, dot_a);
            }
        }
    }
    px
}

/// Create a Win32 `HICON` containing the rendered DropMark glyph at `size x size`.
/// Caller owns the handle and should destroy it with `DestroyIcon` if recreated.
pub fn drop_mark_hicon(size: u32) -> isize {
    let bgra = render_drop_mark_bgra(size);
    let s = size as i32;
    let bmi = BitmapInfoHeader {
        size: std::mem::size_of::<BitmapInfoHeader>() as u32,
        width: s,
        height: -s, // top-down DIB
        planes: 1,
        bit_count: 32,
        compression: 0, // BI_RGB
        size_image: (bgra.len()) as u32,
        x_pels_per_meter: 0,
        y_pels_per_meter: 0,
        clr_used: 0,
        clr_important: 0,
    };

    let mut bits: *mut c_void = std::ptr::null_mut();
    unsafe {
        let hbm_color = CreateDIBSection(std::ptr::null_mut(), &bmi, 0, &mut bits, std::ptr::null_mut(), 0);
        if hbm_color.is_null() || bits.is_null() {
            return 0;
        }
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast(), bgra.len());
        let mask_stride = (s as usize).div_ceil(32) * 4;
        let mask_buf = vec![0u8; mask_stride * s as usize];
        let hbm_mask = CreateBitmap(s, s, 1, 1, mask_buf.as_ptr().cast());
        if hbm_mask.is_null() {
            let _ = DeleteObject(hbm_color);
            return 0;
        }
        let info = IconInfo {
            f_icon: 1,
            x_hotspot: 0,
            y_hotspot: 0,
            hbm_mask,
            hbm_color,
        };
        let hicon = CreateIconIndirect(&info);
        let _ = DeleteObject(hbm_mask);
        let _ = DeleteObject(hbm_color);
        hicon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_mark_renders_transparent_corners_and_opaque_coral_center() {
        let px = render_drop_mark_bgra(32);
        assert_eq!(px.len(), 32 * 32 * 4);
        // Corner pixel should remain transparent.
        assert_eq!(px[3], 0);
        // Center-upper pixel should be opaque white canopy arc or coral fill.
        let center_idx = (16 * 32 + 16) * 4;
        assert_eq!(px[center_idx + 3], 255);
        // Outer rounded-rect shoulder should be warm coral (R > B).
        let coral_idx = (6 * 32 + 16) * 4;
        assert!(px[coral_idx + 2] > px[coral_idx]);
    }
}
