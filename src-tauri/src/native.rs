//! The macOS pieces Electron gave Margin for free, plus the old Node-API
//! bridge (`app/native/glass.mm`): desktop blur behind the panel, giving focus
//! back to the previous app, app icons for link chips, login items, and the
//! window behaviour of a floating utility panel. Everything is looked up at
//! run time where it is private API, so an unavailable symbol is a cosmetic
//! fallback rather than a crash.

#[cfg(target_os = "macos")]
mod mac {
    use objc2::encode::{Encode, Encoding};
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{class, msg_send, sel};
    use std::ffi::{c_void, CString};
    use std::sync::atomic::{AtomicI32, Ordering};

    #[link(name = "ServiceManagement", kind = "framework")]
    extern "C" {}

    #[repr(transparent)]
    #[derive(Clone, Copy)]
    struct CgImage(*mut c_void);
    unsafe impl Encode for CgImage {
        const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        w: f64,
        h: f64,
    }
    unsafe impl Encode for Size {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }

    fn ns_string(s: &str) -> *mut AnyObject {
        let c = CString::new(s).unwrap_or_default();
        unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
    }

    fn data_bytes(data: *mut AnyObject) -> Option<Vec<u8>> {
        if data.is_null() {
            return None;
        }
        unsafe {
            let len: usize = msg_send![data, length];
            let ptr: *const u8 = msg_send![data, bytes];
            (!ptr.is_null()).then(|| std::slice::from_raw_parts(ptr, len).to_vec())
        }
    }

    /// An installed app's icon as PNG bytes, drawn at 128 points.
    pub fn app_icon_png(path: &str) -> Option<Vec<u8>> {
        autoreleasepool(|_| unsafe {
            let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            let image: *mut AnyObject = msg_send![ws, iconForFile: ns_string(path)];
            if image.is_null() {
                return None;
            }
            let _: () = msg_send![image, setSize: Size { w: 128.0, h: 128.0 }];
            let null: *mut AnyObject = std::ptr::null_mut();
            let cg: CgImage = msg_send![image, CGImageForProposedRect: std::ptr::null_mut::<c_void>(), context: null, hints: null];
            if cg.0.is_null() {
                return None;
            }
            let rep: *mut AnyObject = msg_send![class!(NSBitmapImageRep), alloc];
            let rep: *mut AnyObject = msg_send![rep, initWithCGImage: cg];
            if rep.is_null() {
                return None;
            }
            let props: *mut AnyObject = msg_send![class!(NSDictionary), dictionary];
            // NSBitmapImageFileTypePNG
            let png: *mut AnyObject = msg_send![rep, representationUsingType: 4usize, properties: props];
            let bytes = data_bytes(png);
            let _: () = msg_send![rep, release];
            bytes
        })
    }

    type SetBlur = unsafe extern "C" fn(usize, i32, i32) -> i32;
    type Connection = unsafe extern "C" fn() -> usize;

    fn symbol(name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { libc::dlsym(libc::RTLD_DEFAULT, c.as_ptr()) }
    }

    pub fn blur_available() -> bool {
        !symbol("CGSSetWindowBackgroundBlurRadius").is_null() && !(symbol("CGSDefaultConnectionForThread").is_null() && symbol("CGSMainConnectionID").is_null())
    }

    /// WindowServer blur behind this window, as CXTasks does. 0 on success.
    /// Must run on the main thread; window numbers exist once a window is shown.
    pub fn set_blur(ns_window: *mut c_void, radius: i32) -> i32 {
        let set = symbol("CGSSetWindowBackgroundBlurRadius");
        let mut conn = symbol("CGSDefaultConnectionForThread");
        if conn.is_null() {
            conn = symbol("CGSMainConnectionID");
        }
        if set.is_null() || conn.is_null() || ns_window.is_null() {
            return -1;
        }
        unsafe {
            let window = ns_window as *mut AnyObject;
            let number: isize = msg_send![window, windowNumber];
            if number <= 0 {
                return -1;
            }
            let set: SetBlur = std::mem::transmute(set);
            let conn: Connection = std::mem::transmute(conn);
            let id = conn();
            if id == 0 {
                return -1;
            }
            let result = set(id, number as i32, radius.clamp(0, 64));
            if result == 0 && radius > 0 {
                let _: () = msg_send![window, invalidateShadow];
            }
            result
        }
    }

    /// The window behaviour of Margin's floating utility windows: on every
    /// Space and over full-screen apps, out of Mission Control and ⌘`.
    pub fn float_everywhere(ns_window: *mut c_void) {
        if ns_window.is_null() {
            return;
        }
        // canJoinAllSpaces | transient | ignoresCycle | fullScreenAuxiliary
        let behaviour: usize = (1 << 0) | (1 << 3) | (1 << 6) | (1 << 8);
        unsafe {
            let window = ns_window as *mut AnyObject;
            let _: () = msg_send![window, setCollectionBehavior: behaviour];
            let _: () = msg_send![window, setHidesOnDeactivate: Bool::NO];
        }
    }

    /// Rounded corners for the frameless panel, as Electron's `roundedCorners`
    /// gave it: a titled window with its title bar, title and buttons hidden.
    /// Only a titled window gets the system's rounded shape, which clips the
    /// vibrancy material and the desktop blur and shapes the shadow. A
    /// borderless window keeps square corners behind the page's own radius.
    pub fn round_corners(ns_window: *mut c_void) {
        if ns_window.is_null() {
            return;
        }
        unsafe {
            let window = ns_window as *mut AnyObject;
            let mask: usize = msg_send![window, styleMask];
            // titled | fullSizeContentView
            let _: () = msg_send![window, setStyleMask: mask | (1 << 0) | (1 << 15)];
            let _: () = msg_send![window, setTitlebarAppearsTransparent: Bool::YES];
            let _: () = msg_send![window, setTitleVisibility: 1isize];
            let _: () = msg_send![window, setMovable: Bool::NO];
            // close, miniaturize, zoom
            for kind in 0usize..3 {
                let button: *mut AnyObject = msg_send![window, standardWindowButton: kind];
                if !button.is_null() {
                    let _: () = msg_send![button, setHidden: Bool::YES];
                }
            }
            let _: () = msg_send![window, invalidateShadow];
        }
    }

    /// A closed panel stays ordered in, fully transparent and click-through,
    /// instead of hiding. WebKit stops drawing a hidden window, so the next
    /// open would show a stale or blank frame (a flicker) and wait for a
    /// repaint; Chromium drew hidden windows anyway, so Electron never did.
    pub fn park(ns_window: *mut c_void, parked: bool) {
        if ns_window.is_null() {
            return;
        }
        unsafe {
            let window = ns_window as *mut AnyObject;
            let _: () = msg_send![window, setIgnoresMouseEvents: Bool::new(parked)];
            let _: () = msg_send![window, setAlphaValue: if parked { parked_alpha() } else { 1.0f64 }];
            if parked {
                let _: () = msg_send![window, setHasShadow: Bool::NO];
            }
        }
    }

    /// File paths on the drag pasteboard: what was last dropped, since the
    /// webview hands the page a dropped file's contents but never its path.
    pub fn dragged_files() -> Vec<std::path::PathBuf> {
        autoreleasepool(|_| unsafe {
            let name: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c"Apple CFPasteboard drag".as_ptr()];
            let board: *mut AnyObject = msg_send![class!(NSPasteboard), pasteboardWithName: name];
            if board.is_null() {
                return vec![];
            }
            let url_class = class!(NSURL) as *const AnyClass as *mut AnyObject;
            let classes: *mut AnyObject = msg_send![class!(NSArray), arrayWithObject: url_class];
            let key: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c"NSPasteboardURLReadingFileURLsOnlyKey".as_ptr()];
            let yes: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: Bool::YES];
            let options: *mut AnyObject = msg_send![class!(NSDictionary), dictionaryWithObject: yes, forKey: key];
            let urls: *mut AnyObject = msg_send![board, readObjectsForClasses: classes, options: options];
            if urls.is_null() {
                return vec![];
            }
            let count: usize = msg_send![urls, count];
            (0..count.min(500))
                .filter_map(|i| {
                    let url: *mut AnyObject = msg_send![urls, objectAtIndex: i];
                    let path: *mut AnyObject = msg_send![url, path];
                    if path.is_null() {
                        return None;
                    }
                    let c: *const std::os::raw::c_char = msg_send![path, UTF8String];
                    (!c.is_null()).then(|| std::path::PathBuf::from(std::ffi::CStr::from_ptr(c).to_string_lossy().into_owned()))
                })
                .collect()
        })
    }

    /// Let the panel's page draw at the display's rate. WebKit holds pages to
    /// about 60 fps by default ("Prefer Page Rendering Updates near 60fps");
    /// Chromium, and so Electron, drew the slide at 120 on a ProMotion display.
    /// Low Power Mode still halves it: that is the system's call.
    pub fn draw_at_display_rate(wk_webview: *mut c_void) -> bool {
        if wk_webview.is_null() {
            return false;
        }
        autoreleasepool(|_| unsafe {
            let class = class!(WKPreferences);
            let has: Bool = msg_send![class, respondsToSelector: sel!(_features)];
            if !has.as_bool() {
                return false;
            }
            let config: *mut AnyObject = msg_send![wk_webview as *mut AnyObject, configuration];
            let prefs: *mut AnyObject = msg_send![config, preferences];
            let can_set: Bool = msg_send![prefs, respondsToSelector: sel!(_setEnabled:forFeature:)];
            if prefs.is_null() || !can_set.as_bool() {
                return false;
            }
            let features: *mut AnyObject = msg_send![class, _features];
            let count: usize = if features.is_null() { 0 } else { msg_send![features, count] };
            for i in 0..count {
                let feature: *mut AnyObject = msg_send![features, objectAtIndex: i];
                let key: *mut AnyObject = msg_send![feature, key];
                if key.is_null() {
                    continue;
                }
                let c: *const std::os::raw::c_char = msg_send![key, UTF8String];
                if !c.is_null() && std::ffi::CStr::from_ptr(c).to_bytes() == b"PreferPageRenderingUpdatesNear60FPSEnabled" {
                    let _: () = msg_send![prefs, _setEnabled: Bool::NO, forFeature: feature];
                    return true;
                }
            }
            false
        })
    }

    fn parked_alpha() -> f64 {
        // MARGIN_PARK_ALPHA is for the smoke harness's experiments only.
        std::env::var("MARGIN_SMOKE_TEST").ok().and_then(|_| std::env::var("MARGIN_PARK_ALPHA").ok()).and_then(|v| v.parse().ok()).unwrap_or(0.0)
    }

    /// Whether WebKit would treat the window as on screen.
    pub fn occlusion_visible(ns_window: *mut c_void) -> bool {
        if ns_window.is_null() {
            return false;
        }
        // NSWindowOcclusionStateVisible
        unsafe {
            let state: usize = msg_send![ns_window as *mut AnyObject, occlusionState];
            state & (1 << 1) != 0
        }
    }

    pub fn set_shadow(ns_window: *mut c_void, shadow: bool) {
        if ns_window.is_null() {
            return;
        }
        unsafe {
            let _: () = msg_send![ns_window as *mut AnyObject, setHasShadow: Bool::new(shadow)];
        }
    }

    pub fn collection_behaviour(ns_window: *mut c_void) -> usize {
        if ns_window.is_null() {
            return 0;
        }
        unsafe { msg_send![ns_window as *mut AnyObject, collectionBehavior] }
    }

    static PREVIOUS: AtomicI32 = AtomicI32::new(0);

    fn own_pid() -> i32 {
        std::process::id() as i32
    }

    fn frontmost_pid() -> i32 {
        unsafe {
            let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            let front: *mut AnyObject = msg_send![ws, frontmostApplication];
            if front.is_null() {
                0
            } else {
                msg_send![front, processIdentifier]
            }
        }
    }

    /// Note the frontmost app when it is another one: where focus returns.
    pub fn track_frontmost() {
        autoreleasepool(|_| {
            let front = frontmost_pid();
            if front > 0 && front != own_pid() {
                PREVIOUS.store(front, Ordering::SeqCst);
            }
        })
    }

    /// Make Margin the active app, remembering the app that was active, so the
    /// Edit menu's ⌘V, ⌘C and ⌘Z reach the panel rather than that app.
    pub fn activate() {
        autoreleasepool(|_| unsafe {
            let front = frontmost_pid();
            if front > 0 && front != own_pid() {
                PREVIOUS.store(front, Ordering::SeqCst);
            }
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![app, activateIgnoringOtherApps: Bool::YES];
        })
    }

    /// Hand focus back to the app active before Margin, but only while Margin
    /// is still frontmost: an app the user clicked into keeps focus.
    pub fn restore() -> bool {
        autoreleasepool(|_| unsafe {
            let previous = PREVIOUS.load(Ordering::SeqCst);
            if previous <= 0 || frontmost_pid() != own_pid() {
                return false;
            }
            let app: *mut AnyObject = msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: previous];
            if app.is_null() {
                return false;
            }
            let terminated: Bool = msg_send![app, isTerminated];
            if terminated.as_bool() {
                return false;
            }
            let ok: Bool = msg_send![app, activateWithOptions: 0usize];
            ok.as_bool()
        })
    }

    fn workspace_flag(selector: &str) -> bool {
        autoreleasepool(|_| unsafe {
            let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            let v: Bool = match selector {
                "transparency" => msg_send![ws, accessibilityDisplayShouldReduceTransparency],
                _ => msg_send![ws, accessibilityDisplayShouldReduceMotion],
            };
            v.as_bool()
        })
    }
    pub fn reduce_transparency() -> bool {
        workspace_flag("transparency")
    }
    pub fn reduce_motion() -> bool {
        workspace_flag("motion")
    }

    /// SMAppService.mainApp's status: 0 not registered, 1 enabled,
    /// 2 requires approval, 3 not found.
    pub fn login_status() -> isize {
        autoreleasepool(|_| unsafe {
            let service: *mut AnyObject = msg_send![class!(SMAppService), mainAppService];
            msg_send![service, status]
        })
    }

    pub fn set_login(enabled: bool) -> Result<(), String> {
        autoreleasepool(|_| unsafe {
            let service: *mut AnyObject = msg_send![class!(SMAppService), mainAppService];
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let ok: Bool = if enabled { msg_send![service, registerAndReturnError: &mut error] } else { msg_send![service, unregisterAndReturnError: &mut error] };
            if ok.as_bool() {
                return Ok(());
            }
            if error.is_null() {
                return Err("Login item change failed.".into());
            }
            let desc: *mut AnyObject = msg_send![error, localizedDescription];
            let utf8: *const std::ffi::c_char = msg_send![desc, UTF8String];
            Err(std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned())
        })
    }

    pub fn open_settings_login_items() {
        autoreleasepool(|_| unsafe {
            let _: () = msg_send![class!(SMAppService), openSystemSettingsLoginItems];
        })
    }
}

#[cfg(target_os = "macos")]
pub use mac::*;

#[cfg(not(target_os = "macos"))]
mod other {
    use std::ffi::c_void;
    pub fn app_icon_png(_: &str) -> Option<Vec<u8>> {
        None
    }
    pub fn blur_available() -> bool {
        false
    }
    pub fn set_blur(_: *mut c_void, _: i32) -> i32 {
        -1
    }
    pub fn float_everywhere(_: *mut c_void) {}
    pub fn round_corners(_: *mut c_void) {}
    pub fn park(_: *mut c_void, _: bool) {}
    pub fn draw_at_display_rate(_: *mut c_void) -> bool {
        false
    }
    pub fn dragged_files() -> Vec<std::path::PathBuf> {
        vec![]
    }
    pub fn occlusion_visible(_: *mut c_void) -> bool {
        true
    }
    pub fn set_shadow(_: *mut c_void, _: bool) {}
    pub fn collection_behaviour(_: *mut c_void) -> usize {
        0
    }
    pub fn activate() {}
    pub fn track_frontmost() {}
    pub fn restore() -> bool {
        false
    }
    pub fn reduce_transparency() -> bool {
        false
    }
    pub fn reduce_motion() -> bool {
        false
    }
    pub fn login_status() -> isize {
        3
    }
    pub fn set_login(_: bool) -> Result<(), String> {
        Err("Launch at startup is available in the installed Mac app.".into())
    }
    pub fn open_settings_login_items() {}
}
#[cfg(not(target_os = "macos"))]
pub use other::*;

/// Crop an RGBA image to its visible pixels (alpha above 16), centred on a
/// square, then scale it to `size`, as `trimmedSquare` did.
pub fn trimmed_square(img: &image::RgbaImage, size: u32) -> Option<image::RgbaImage> {
    let (w, h) = img.dimensions();
    let (mut left, mut top, mut right, mut bottom) = (w, h, 0u32, 0u32);
    let mut any = false;
    for (x, y, p) in img.enumerate_pixels() {
        if p[3] > 16 {
            any = true;
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
    }
    if !any {
        return None;
    }
    let (cw, ch) = (right - left + 1, bottom - top + 1);
    let side = cw.max(ch);
    let mut square = image::RgbaImage::new(side, side);
    let (ox, oy) = ((side - cw) / 2, (side - ch) / 2);
    image::imageops::replace(&mut square, &image::imageops::crop_imm(img, left, top, cw, ch).to_image(), ox as i64, oy as i64);
    Some(image::imageops::resize(&square, size, size, image::imageops::FilterType::Lanczos3))
}

pub fn png_bytes(img: &image::RgbaImage) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).expect("PNG encoding");
    out.into_inner()
}

pub fn data_url(png: &[u8]) -> String {
    use base64::Engine;
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
}

/// An app's icon, trimmed so every app fills the same box, as a PNG data URL.
pub fn app_icon_data_url(app: &std::path::Path, size: u32) -> Option<String> {
    let png = app_icon_png(&app.to_string_lossy())?;
    let img = image::load_from_memory(&png).ok()?.to_rgba8();
    let img = image::imageops::resize(&img, 128, 128, image::imageops::FilterType::Lanczos3);
    let square = trimmed_square(&img, size).unwrap_or_else(|| image::imageops::resize(&img, size, size, image::imageops::FilterType::Lanczos3));
    Some(data_url(&png_bytes(&square)))
}

/// Freeze an imported icon into small PNGs (`iconCandidates`): the image
/// trimmed to 64 px, and, when its corners share one opaque colour, a
/// version with that background cut out.
pub fn icon_candidates(file: &std::path::Path) -> Result<Vec<serde_json::Value>, String> {
    let meta = std::fs::metadata(file).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > 5 * 1024 * 1024 {
        return Err("Choose a PNG or JPEG image up to 5 MB.".into());
    }
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    let img = image::load_from_memory(&bytes).map_err(|_| "This image could not be read. Choose a PNG or JPEG.".to_string())?;
    if img.width() > 4096 || img.height() > 4096 {
        return Err("Choose an image no larger than 4096 pixels on each side.".into());
    }
    let img = if img.width().max(img.height()) > 512 { img.resize(512, 512, image::imageops::FilterType::Lanczos3) } else { img };
    let bitmap = img.to_rgba8();
    let finish = |pixels: &image::RgbaImage| -> Option<String> {
        let square = trimmed_square(pixels, 64)?;
        let url = data_url(&png_bytes(&square));
        crate::model::valid_image_icon(&url).then_some(url)
    };
    let label = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let original = finish(&bitmap).ok_or("This image has no visible pixels.")?;
    let mut out = vec![serde_json::json!({ "label": label, "dataUrl": original, "cutout": false })];
    let (w, h) = bitmap.dimensions();
    let first = *bitmap.get_pixel(0, 0);
    let distance = |p: &image::Rgba<u8>| (0..3).map(|c| (p[c] as i32 - first[c] as i32).abs()).max().unwrap();
    let corners = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)].map(|(x, y)| *bitmap.get_pixel(x, y));
    if corners.iter().all(|p| p[3] == 255 && distance(p) < 12) {
        let mut cut = bitmap.clone();
        for p in cut.pixels_mut() {
            let d = distance(p);
            if d < 88 {
                let factor = ((d as f64 - 48.0) / 40.0).max(0.0);
                p[3] = (p[3] as f64 * factor).round() as u8;
            }
        }
        if let Some(cutout) = finish(&cut) {
            if cutout != original {
                out.push(serde_json::json!({ "label": format!("{label} · no background"), "dataUrl": cutout, "cutout": true }));
            }
        }
    }
    Ok(out)
}

/// Any image the clipboard holds (PNG, JPEG, TIFF, GIF, WebP…) as PNG bytes.
pub fn to_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) && image::load_from_memory_with_format(bytes, image::ImageFormat::Png).is_ok() {
        return Ok(bytes.to_vec());
    }
    let img = image::load_from_memory(bytes).map_err(|_| "Couldn’t read the pasted image.".to_string())?;
    Ok(png_bytes(&img.to_rgba8()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_to_visible_pixels_and_cuts_flat_backgrounds() {
        let mut img = image::RgbaImage::from_pixel(40, 20, image::Rgba([255, 255, 255, 255]));
        for x in 15..25 {
            for y in 5..15 {
                img.put_pixel(x, y, image::Rgba([200, 0, 0, 255]));
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("icon.png");
        img.save(&file).unwrap();
        let out = icon_candidates(&file).unwrap();
        assert_eq!(out.len(), 2, "a white background offers a cut-out");
        assert!(crate::model::valid_image_icon(out[0]["dataUrl"].as_str().unwrap()));
        let clear = image::RgbaImage::new(4, 4);
        assert!(trimmed_square(&clear, 8).is_none());
    }

    #[test]
    fn pasted_images_become_png() {
        let img = image::RgbaImage::from_pixel(3, 3, image::Rgba([1, 2, 3, 255]));
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img).to_rgb8().write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
        let png = to_png(jpeg.get_ref()).unwrap();
        assert!(png.starts_with(&[137, 80, 78, 71]));
        assert!(to_png(b"nope").is_err());
    }
}
