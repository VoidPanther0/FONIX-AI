// Agent cursor takeover, port of resources/stonic-computer/stonic_overlay.py.
//
// While the computer agent works, the Windows system cursors (arrow, I-beam,
// hand, app-starting) become a blue-gradient arrow; afterwards the user's own
// scheme is restored with SPI_SETCURSORS. Best effort like the Python script:
// never panics and returns false off Windows.

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    const SIZE: usize = 32;
    const OCR_NORMAL: u32 = 32512;
    const OCR_IBEAM: u32 = 32513;
    const OCR_HAND: u32 = 32649;
    const OCR_APPSTARTING: u32 = 32650;
    const SPI_SETCURSORS: u32 = 0x0057;
    const GRAD_TOP: (f64, f64, f64) = (120.0, 205.0, 255.0);
    const GRAD_BOTTOM: (f64, f64, f64) = (20.0, 110.0, 245.0);
    // Arrow silhouette from the Python renderer, already scaled to 32 units.
    const ARROW: [(f64, f64); 7] = [
        (2.2, 2.2),
        (2.2, 26.056),
        (8.306, 20.234),
        (12.424, 29.748),
        (16.968, 27.902),
        (12.992, 18.53),
        (21.37, 18.53),
    ];

    static SWAPPED: AtomicBool = AtomicBool::new(false);

    #[repr(C)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: *mut c_void,
        hbm_color: *mut c_void,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateIconIndirect(piconinfo: *mut IconInfo) -> *mut c_void;
        fn CopyIcon(hicon: *mut c_void) -> *mut c_void;
        fn SetSystemCursor(hcur: *mut c_void, id: u32) -> i32;
        fn DestroyCursor(hcur: *mut c_void) -> i32;
        fn SystemParametersInfoW(action: u32, param: u32, data: *mut c_void, win_ini: u32) -> i32;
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
        fn DeleteObject(handle: *mut c_void) -> i32;
    }

    fn inside_arrow(x: f64, y: f64) -> bool {
        let mut inside = false;
        let mut j = ARROW.len() - 1;
        for i in 0..ARROW.len() {
            let (xi, yi) = ARROW[i];
            let (xj, yj) = ARROW[j];
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                inside = !inside;
            }
            j = i;
        }
        inside
    }

    fn near_body(body: &[[bool; SIZE]; SIZE], x: usize, y: usize) -> bool {
        for yy in y.saturating_sub(1)..=(y + 1).min(SIZE - 1) {
            for xx in x.saturating_sub(1)..=(x + 1).min(SIZE - 1) {
                if body[yy][xx] {
                    return true;
                }
            }
        }
        false
    }

    // Four-point star: |dx|^0.5 + |dy|^0.5 <= r^0.5.
    fn sparkle(x: f64, y: f64, cx: f64, cy: f64, r: f64) -> bool {
        (x - cx).abs().sqrt() + (y - cy).abs().sqrt() <= r.sqrt()
    }

    fn render(pixels: &mut [u8], mask: &mut [u8]) {
        let mut body = [[false; SIZE]; SIZE];
        for y in 0..SIZE {
            for x in 0..SIZE {
                body[y][x] = inside_arrow(x as f64 + 0.5, y as f64 + 0.5);
            }
        }
        for y in 0..SIZE {
            let t = y as f64 / (SIZE as f64 - 1.0);
            let blue = GRAD_TOP.2 + (GRAD_BOTTOM.2 - GRAD_TOP.2) * t;
            let green = GRAD_TOP.1 + (GRAD_BOTTOM.1 - GRAD_TOP.1) * t;
            let red = GRAD_TOP.0 + (GRAD_BOTTOM.0 - GRAD_TOP.0) * t;
            for x in 0..SIZE {
                let i = (y * SIZE + x) * 4;
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let opaque = if body[y][x] {
                    pixels[i] = blue.round() as u8;
                    pixels[i + 1] = green.round() as u8;
                    pixels[i + 2] = red.round() as u8;
                    true
                } else if near_body(&body, x, y)
                    || sparkle(px, py, 25.6, 9.2, 4.4)
                    || sparkle(px, py, 21.4, 3.9, 2.1)
                {
                    // White rim and sparkles.
                    pixels[i] = 255;
                    pixels[i + 1] = 255;
                    pixels[i + 2] = 255;
                    true
                } else {
                    false
                };
                pixels[i + 3] = if opaque { 255 } else { 0 };
            }
        }
        // AND mask: 1 = transparent, bottom-up rows, MSB first, 4-byte rows.
        for y in 0..SIZE {
            let row = (SIZE - 1 - y) * 4;
            for x in 0..SIZE {
                if pixels[(y * SIZE + x) * 4 + 3] == 0 {
                    mask[row + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
    }

    pub fn set() -> bool {
        if SWAPPED.load(Ordering::SeqCst) {
            return true;
        }
        let mut pixels = [0u8; SIZE * SIZE * 4];
        let mut mask = [0u8; SIZE * 4];
        render(&mut pixels, &mut mask);

        let header = BitmapInfoHeader {
            bi_size: 40,
            bi_width: SIZE as i32,
            bi_height: -(SIZE as i32), // top-down
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0,
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let color = unsafe {
            CreateDIBSection(std::ptr::null_mut(), &header, 0, &mut bits, std::ptr::null_mut(), 0)
        };
        if color.is_null() || bits.is_null() {
            return false;
        }
        unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len()) };

        let and_mask = unsafe {
            CreateBitmap(SIZE as i32, SIZE as i32, 1, 1, mask.as_ptr() as *const c_void)
        };
        if and_mask.is_null() {
            unsafe { DeleteObject(color) };
            return false;
        }

        let mut info = IconInfo {
            f_icon: 0,
            x_hotspot: 1,
            y_hotspot: 1,
            hbm_mask: and_mask,
            hbm_color: color,
        };
        let cursor = unsafe { CreateIconIndirect(&mut info) };
        // CreateIconIndirect copies the bitmaps; they are still ours to free.
        unsafe {
            DeleteObject(color);
            DeleteObject(and_mask);
        }
        if cursor.is_null() {
            return false;
        }

        let mut ok = true;
        for id in [OCR_NORMAL, OCR_IBEAM, OCR_HAND, OCR_APPSTARTING] {
            // SetSystemCursor takes ownership of the handle, so copy per id.
            let copy = unsafe { CopyIcon(cursor) };
            if copy.is_null() || unsafe { SetSystemCursor(copy, id) } == 0 {
                ok = false;
            }
        }
        unsafe { DestroyCursor(cursor) };
        SWAPPED.store(true, Ordering::SeqCst);
        ok
    }

    pub fn restore() -> bool {
        let ok = unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, std::ptr::null_mut(), 0) } != 0;
        SWAPPED.store(false, Ordering::SeqCst);
        ok
    }
}

/// Swap the system cursors for the agent arrow. Repeat calls are no-ops.
pub fn set_agent_cursor() -> bool {
    #[cfg(windows)]
    {
        imp::set()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Restore the user's cursor scheme (SPI_SETCURSORS). Best effort.
pub fn restore_cursor() -> bool {
    #[cfg(windows)]
    {
        imp::restore()
    }
    #[cfg(not(windows))]
    {
        false
    }
}
