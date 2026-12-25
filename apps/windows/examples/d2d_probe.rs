//! Dev-only: what the flyout's Direct2D device costs in memory, and what letting it go gives
//! back. Nothing ships it.
//!
//! On a hidden window that never shows: a factory as `render::Renderer` makes it, then
//! `--rounds` times a render target as `render::make_target` makes it, one cleared frame, and
//! the target let go, as on a hide. Then the factory goes, then one working-set trim. Each step
//! reads private bytes, working set and whether the graphics driver's DLLs are loaded.
//!
//! `cargo run --release -p osprey-windows --example d2d_probe --target $OSPREY_TARGET`

#[cfg(not(windows))]
fn main() {
    eprintln!("d2d_probe runs on Windows only");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    probe::run();
}

#[cfg(windows)]
mod probe {
    use std::ffi::c_void;
    use std::mem;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
    use windows::Win32::Graphics::Direct2D::{
        D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_HWND_RENDER_TARGET_PROPERTIES,
        D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        D2D1_RENDER_TARGET_USAGE_NONE, D2D1CreateFactory, ID2D1Factory,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_POPUP,
    };
    use windows::core::{HSTRING, PCWSTR, w};

    const ROUNDS: usize = 5;
    /// User-mode display drivers and the D3D runtime, to see what a device loads.
    const DRIVERS: [&str; 6] = ["d3d11.dll", "dxgi.dll", "d3d10warp.dll", "amdxx64.dll", "nvwgf2umx.dll", "igd10iumd64.dll"];

    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_non_paged: usize,
        quota_non_paged: usize,
        pagefile: usize,
        peak_pagefile: usize,
        private: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut Counters, cb: u32) -> i32;
        fn SetProcessWorkingSetSizeEx(process: *mut c_void, min: usize, max: usize, flags: u32) -> i32;
    }

    fn read(label: &str) {
        let mut counters = Counters { cb: mem::size_of::<Counters>() as u32, ..Counters::default() };
        // SAFETY: the pseudo handle needs no closing, and `counters` is the EX layout `cb` names.
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        let loaded: Vec<&str> = DRIVERS
            .iter()
            .copied()
            // SAFETY: only asks whether a module is loaded; takes no reference.
            .filter(|name| unsafe { GetModuleHandleW(&HSTRING::from(*name)) }.is_ok())
            .collect();
        println!(
            "{label:<40} private {:>6.1} MB  working set {:>6.1} MB  loaded: {}",
            counters.private as f64 / 1e6,
            counters.working_set as f64 / 1e6,
            loaded.join(" "),
        );
    }

    extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: the default handling for a window this thread owns.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    fn draw_once(factory: &ID2D1Factory, hwnd: HWND) {
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: if std::env::args().any(|arg| arg == "--software") { D2D1_RENDER_TARGET_TYPE_SOFTWARE } else { D2D1_RENDER_TARGET_TYPE_DEFAULT },
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let size = D2D_SIZE_U { width: 680, height: 624 };
        let window = D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd, pixelSize: size, presentOptions: D2D1_PRESENT_OPTIONS_NONE };
        // SAFETY: filled property structs and a live window; the frame only clears.
        unsafe {
            let target = factory.CreateHwndRenderTarget(&properties, &window).expect("render target");
            let brush = target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None).expect("brush");
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.1, g: 0.1, b: 0.1, a: 1.0 }));
            let _ = target.EndDraw(None, None);
            drop(brush);
        }
    }

    pub fn run() {
        read("start");
        // SAFETY: a class with a static name and procedure, and a window that is never shown.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(PCWSTR::null()).expect("module");
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance.into(),
                lpszClassName: w!("OspreyD2DProbe"),
                ..Default::default()
            };
            RegisterClassW(&class);
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("OspreyD2DProbe"), w!(""), WS_POPUP, 0, 0, 340, 312, None, None, Some(instance.into()), None)
                .expect("window")
        };
        read("hidden window");
        // SAFETY: a documented factory type and no options.
        let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.expect("factory");
        read("factory");
        for round in 1..=ROUNDS {
            let started = std::time::Instant::now();
            draw_once(&factory, hwnd);
            let took = started.elapsed().as_secs_f64() * 1e3;
            read(&format!("target {round} drawn and let go ({took:.1} ms)"));
        }
        drop(factory);
        read("factory let go");
        // What a show and hide costs when the factory goes with the target.
        for round in 1..=ROUNDS {
            let started = std::time::Instant::now();
            // SAFETY: as above.
            let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.expect("factory");
            draw_once(&factory, hwnd);
            let took = started.elapsed().as_secs_f64() * 1e3;
            drop(factory);
            read(&format!("factory and target {round} let go ({took:.1} ms)"));
        }
        // SAFETY: (-1, -1) asks the system to trim this process's working set; nothing is freed.
        unsafe { SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0) };
        read("working set trimmed");
        // SAFETY: the window this thread made.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}
