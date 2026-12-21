use gpui::{App, Bounds, Pixels, Size, TitlebarOptions, Window, WindowBounds, WindowOptions};

pub(crate) const FRAME: u32 = 0x222125;
pub(crate) const WORKSPACE_FRAME: u32 = 0x25272b;
pub(crate) const BODY: u32 = 0x1e2023;
pub(crate) const PANEL: u32 = 0x191a1d;
pub(crate) const RULE: u32 = 0x2c2a31;
pub(crate) const WORKSPACE_TITLEBAR_HEIGHT: f32 = 32.;

pub(crate) fn window_options(
    window_size: Size<Pixels>,
    minimum: Option<Size<Pixels>>,
    titlebar: TitlebarOptions,
    cx: &App,
) -> WindowOptions {
    WindowOptions {
        titlebar: Some(titlebar),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            window_size,
            cx,
        ))),
        window_min_size: minimum,
        is_resizable: minimum.is_some(),
        // On Windows, apply the caption style before the frame is first shown.
        show: !cfg!(target_os = "windows"),
        ..Default::default()
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn configure_titlebar(window: &Window, extend_frame: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Dwm::{
            DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWINDOWATTRIBUTE, DwmDefWindowProc,
            DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
        },
        UI::{
            Controls::MARGINS,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                GWL_EXSTYLE, GetWindowLongW, HTCLIENT, SWP_FRAMECHANGED, SWP_NOACTIVATE,
                SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongW, SetWindowPos,
                USER_DEFAULT_SCREEN_DPI, WM_DPICHANGED, WM_NCDESTROY, WM_NCHITTEST,
                WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE,
                WS_EX_DLGMODALFRAME,
            },
        },
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as _);

    fn extend_caption(hwnd: HWND, scale: f32) {
        let margins = MARGINS {
            cyTopHeight: (WORKSPACE_TITLEBAR_HEIGHT * scale).round() as i32,
            ..Default::default()
        };
        // Both callers run on the owner thread with a live HWND.
        let _ = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };
    }

    unsafe extern "system" fn caption_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        match message {
            WM_NCHITTEST | WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_NCLBUTTONDOWN | WM_NCLBUTTONUP => {
                let mut result = LRESULT(0);
                // DWM handles the real caption buttons over the extended client region.
                if unsafe { DwmDefWindowProc(hwnd, message, wparam, lparam, &mut result) }.as_bool()
                    && (message != WM_NCHITTEST || result.0 != HTCLIENT as isize)
                {
                    return result;
                }
            }
            WM_DPICHANGED => {
                let scale = (wparam.0 as u16) as f32 / USER_DEFAULT_SCREEN_DPI as f32;
                extend_caption(hwnd, scale);
            }
            WM_NCDESTROY => {
                // The callback has no allocated state and is removed with its window.
                let _ = unsafe { RemoveWindowSubclass(hwnd, Some(caption_proc), id) };
            }
            _ => {}
        }
        // Preserve the GPUI window procedure for all unhandled messages.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    // Suppress the caption icon while keeping the system menu and window buttons.
    // GPUI owns this HWND on the current UI thread for the duration of this borrow.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        SetWindowLongW(hwnd, GWL_EXSTYLE, style | WS_EX_DLGMODALFRAME.0 as i32);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );

        if extend_frame {
            extend_caption(hwnd, window.scale_factor());
            let _ = SetWindowSubclass(hwnd, Some(caption_proc), 1, 0);
        }
    }

    let set_color = |attribute: DWMWINDOWATTRIBUTE, rgb: u32| {
        let color = COLORREF(rgb.swap_bytes() >> 8);
        // GPUI owns the HWND for this borrow. DWM reads the COLORREF during the call.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute,
                (&raw const color).cast(),
                size_of::<COLORREF>() as u32,
            )
        }
    };

    // Keep the system colors on versions without caption color support.
    let frame_color = if extend_frame { WORKSPACE_FRAME } else { FRAME };
    if set_color(DWMWA_CAPTION_COLOR, frame_color).is_ok() {
        let _ = set_color(DWMWA_TEXT_COLOR, 0xf0eff5);
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn configure_titlebar(_: &Window, _: bool) {}
