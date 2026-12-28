//! Minimal Win32 `WS_CHILD` window host for zero-copy GPU rendering via
//! Servo's `WindowRenderingContext`, plus native mouse/wheel/keyboard/cursor routing.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use browser_engine::{PageCursor, PointerButton};

#[derive(Debug, Clone)]
pub enum ChildInputEvent {
    Expose,
    StartResize(i32),
    MouseMove { x: f32, y: f32 },
    MouseButton {
        button: PointerButton,
        pressed: bool,
        x: f32,
        y: f32,
    },
    Wheel { dx: f64, dy: f64, x: f32, y: f32 },
    Key { text: String, pressed: bool },
}

fn event_queue() -> &'static Mutex<VecDeque<ChildInputEvent>> {
    static Q: OnceLock<Mutex<VecDeque<ChildInputEvent>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(VecDeque::new()))
}

pub fn drain_child_events() -> Vec<ChildInputEvent> {
    let mut q = event_queue().lock().unwrap_or_else(|e| e.into_inner());
    q.drain(..).collect()
}

#[cfg(windows)]
mod win {
    use super::{ChildInputEvent, PageCursor, PointerButton, event_queue};
    use std::sync::Once;
    use std::sync::atomic::{AtomicIsize, Ordering};

    // Mandatory for WGL OpenGL surfaces so GetDC returns a persistent DC with its pixel format!
    const CS_OWNDC: u32 = 0x0020;
    const CS_HREDRAW: u32 = 0x0002;
    const CS_VREDRAW: u32 = 0x0001;

    const GWL_STYLE: i32 = -16;
    const WS_CHILD: u32 = 0x4000_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const WS_CLIPCHILDREN: u32 = 0x0200_0000;
    const WS_CLIPSIBLINGS: u32 = 0x0400_0000;

    const SW_HIDE: i32 = 0;
    const SW_SHOW: i32 = 5;

    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOSIZE: u32 = 0x0001;

    const WM_PAINT: u32 = 0x000F;
    const WM_ERASEBKGND: u32 = 0x0014;
    const WM_SETCURSOR: u32 = 0x0020;
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_KEYUP: u32 = 0x0101;
    const WM_CHAR: u32 = 0x0102;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_RBUTTONDOWN: u32 = 0x0204;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_MBUTTONDOWN: u32 = 0x0207;
    const WM_MBUTTONUP: u32 = 0x0208;
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const WM_MOUSEHWHEEL: u32 = 0x020E;

    const IDC_ARROW: usize = 32512;
    const IDC_IBEAM: usize = 32513;
    const IDC_WAIT: usize = 32514;
    const IDC_CROSS: usize = 32515;
    const IDC_SIZENWSE: usize = 32642;
    const IDC_SIZENESW: usize = 32643;
    const IDC_SIZEWE: usize = 32644;
    const IDC_SIZENS: usize = 32645;
    const IDC_NO: usize = 32648;
    const IDC_HAND: usize = 32649;

    const RESIZE_GRIP_PX: i32 = 6;

    static CURRENT_CURSOR_ID: AtomicIsize = AtomicIsize::new(IDC_ARROW as isize);
    static REGISTER_CLASS: Once = Once::new();

    #[repr(C)]
    #[allow(non_snake_case)]
    struct WndClassW {
        style: u32,
        lpfnWndProc: unsafe extern "system" fn(isize, u32, usize, isize) -> isize,
        cbClsExtra: i32,
        cbWndExtra: i32,
        hInstance: isize,
        hIcon: isize,
        hCursor: isize,
        hbrBackground: isize,
        lpszMenuName: *const u16,
        lpszClassName: *const u16,
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    unsafe extern "system" {
        fn GetModuleHandleW(lpModuleName: *const u16) -> isize;
        fn RegisterClassW(lpWndClass: *const WndClassW) -> u16;
        fn CreateWindowExW(
            dwExStyle: u32,
            lpClassName: *const u16,
            lpWindowName: *const u16,
            dwStyle: u32,
            X: i32,
            Y: i32,
            nWidth: i32,
            nHeight: i32,
            hWndParent: isize,
            hMenu: isize,
            hInstance: isize,
            lpParam: *mut core::ffi::c_void,
        ) -> isize;
        fn DestroyWindow(hWnd: isize) -> i32;
        fn ShowWindow(hWnd: isize, nCmdShow: i32) -> i32;
        fn SetWindowPos(
            hWnd: isize,
            hWndInsertAfter: isize,
            X: i32,
            Y: i32,
            cx: i32,
            cy: i32,
            uFlags: u32,
        ) -> i32;
        fn GetWindowLongPtrW(hWnd: isize, nIndex: i32) -> isize;
        fn SetWindowLongPtrW(hWnd: isize, nIndex: i32, dwNewLong: isize) -> isize;
        fn ValidateRect(hWnd: isize, lpRect: *const core::ffi::c_void) -> i32;
        fn SetFocus(hWnd: isize) -> isize;
        fn DefWindowProcW(hWnd: isize, Msg: u32, wParam: usize, lParam: isize) -> isize;
        fn LoadCursorW(hInstance: isize, lpCursorName: *const u16) -> isize;
        fn SetCursor(hCursor: isize) -> isize;
        fn ScreenToClient(hWnd: isize, lpPoint: *mut Point) -> i32;
        fn GetCursorPos(lpPoint: *mut Point) -> i32;
        fn GetClientRect(hWnd: isize, lpRect: *mut WinRect) -> i32;
        fn GetParent(hWnd: isize) -> isize;
        fn IsZoomed(hWnd: isize) -> i32;
    }

    /// Returns `Some((resize_dir, cursor_id))` when `(x, y)` in child client coordinates
    /// lies within the outer 6px left/right/bottom resize border of an unmaximized parent window.
    fn hit_test_resize_border(hwnd: isize, x: i32, y: i32) -> Option<(i32, usize)> {
        unsafe {
            let parent = GetParent(hwnd);
            if parent != 0 && IsZoomed(parent) != 0 {
                return None;
            }
            let mut rc = WinRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetClientRect(hwnd, &mut rc) == 0 {
                return None;
            }
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w <= 24 || h <= 24 {
                return None;
            }
            let on_left = x >= 0 && x < RESIZE_GRIP_PX;
            let on_right = x <= w && x >= w - RESIZE_GRIP_PX;
            let on_bottom = y <= h && y >= h - RESIZE_GRIP_PX;
            let corner = RESIZE_GRIP_PX * 2;
            let near_left = x >= 0 && x < corner;
            let near_right = x <= w && x >= w - corner;
            let near_bottom = y <= h && y >= h - corner;

            if (on_left && near_bottom) || (near_left && on_bottom) {
                Some((7, IDC_SIZENESW)) // SouthWest
            } else if (on_right && near_bottom) || (near_right && on_bottom) {
                Some((8, IDC_SIZENWSE)) // SouthEast
            } else if on_left {
                Some((3, IDC_SIZEWE)) // West
            } else if on_right {
                Some((4, IDC_SIZEWE)) // East
            } else if on_bottom {
                Some((2, IDC_SIZENS)) // South
            } else {
                None
            }
        }
    }

    fn loword(v: isize) -> i16 {
        (v & 0xFFFF) as i16
    }

    fn hiword(v: isize) -> i16 {
        ((v >> 16) & 0xFFFF) as i16
    }

    fn wheel_delta(wparam: usize) -> f64 {
        (((wparam >> 16) & 0xFFFF) as i16) as f64 / 120.0 * 90.0
    }

    fn push(ev: ChildInputEvent) {
        if let Ok(mut q) = event_queue().lock() {
            q.push_back(ev);
        }
    }

    fn map_vk_to_key(vk: usize) -> Option<&'static str> {
        match vk {
            0x08 => Some("\u{8}"),
            0x09 => Some("\t"),
            0x0D => Some("\n"),
            0x1B => Some("\u{1b}"),
            0x2E => Some("\u{7f}"),
            0x25 => Some("\u{F702}"), // Left
            0x26 => Some("\u{F700}"), // Up
            0x27 => Some("\u{F703}"), // Right
            0x28 => Some("\u{F701}"), // Down
            0x24 => Some("\u{F729}"), // Home
            0x23 => Some("\u{F72B}"), // End
            0x21 => Some("\u{F72C}"), // PageUp
            0x22 => Some("\u{F72D}"), // PageDown
            _ => None,
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        match msg {
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                unsafe { ValidateRect(hwnd, std::ptr::null()) };
                push(ChildInputEvent::Expose);
                0
            }
            WM_SETCURSOR => {
                let mut pt = Point { x: 0, y: 0 };
                let cursor_id = unsafe {
                    if GetCursorPos(&mut pt) != 0 && ScreenToClient(hwnd, &mut pt) != 0 {
                        hit_test_resize_border(hwnd, pt.x, pt.y)
                            .map(|(_, cid)| cid)
                            .unwrap_or_else(|| CURRENT_CURSOR_ID.load(Ordering::Relaxed) as usize)
                    } else {
                        CURRENT_CURSOR_ID.load(Ordering::Relaxed) as usize
                    }
                };
                let hcursor = unsafe { LoadCursorW(0, cursor_id as *const u16) };
                if hcursor != 0 {
                    unsafe { SetCursor(hcursor) };
                }
                1
            }
            WM_MOUSEMOVE => {
                let mx = loword(lparam) as i32;
                let my = hiword(lparam) as i32;
                if let Some((_, cid)) = hit_test_resize_border(hwnd, mx, my) {
                    let hcursor = unsafe { LoadCursorW(0, cid as *const u16) };
                    if hcursor != 0 {
                        unsafe { SetCursor(hcursor) };
                    }
                }
                push(ChildInputEvent::MouseMove {
                    x: mx as f32,
                    y: my as f32,
                });
                0
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
            | WM_MBUTTONUP => {
                let mx = loword(lparam) as i32;
                let my = hiword(lparam) as i32;
                if msg == WM_LBUTTONDOWN {
                    if let Some((dir, _)) = hit_test_resize_border(hwnd, mx, my) {
                        push(ChildInputEvent::StartResize(dir));
                        return 0;
                    }
                }
                let (button, pressed) = match msg {
                    WM_LBUTTONDOWN => (PointerButton::Primary, true),
                    WM_LBUTTONUP => (PointerButton::Primary, false),
                    WM_RBUTTONDOWN => (PointerButton::Secondary, true),
                    WM_RBUTTONUP => (PointerButton::Secondary, false),
                    WM_MBUTTONDOWN => (PointerButton::Auxiliary, true),
                    _ => (PointerButton::Auxiliary, false),
                };
                if pressed {
                    unsafe { SetFocus(hwnd) };
                }
                push(ChildInputEvent::MouseButton {
                    button,
                    pressed,
                    x: loword(lparam) as f32,
                    y: hiword(lparam) as f32,
                });
                0
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let mut pt = Point {
                    x: loword(lparam) as i32,
                    y: hiword(lparam) as i32,
                };
                unsafe { ScreenToClient(hwnd, &mut pt) };
                let d = wheel_delta(wparam);
                let (dx, dy) = if msg == WM_MOUSEWHEEL {
                    (0.0, d)
                } else {
                    (-d, 0.0)
                };
                push(ChildInputEvent::Wheel {
                    dx,
                    dy,
                    x: pt.x as f32,
                    y: pt.y as f32,
                });
                0
            }
            WM_KEYDOWN | WM_KEYUP => {
                if let Some(key) = map_vk_to_key(wparam) {
                    push(ChildInputEvent::Key {
                        text: key.to_string(),
                        pressed: msg == WM_KEYDOWN,
                    });
                }
                0
            }
            WM_CHAR => {
                if let Some(ch) = char::from_u32(wparam as u32) {
                    if !ch.is_control() {
                        let s = ch.to_string();
                        push(ChildInputEvent::Key {
                            text: s.clone(),
                            pressed: true,
                        });
                        push(ChildInputEvent::Key {
                            text: s,
                            pressed: false,
                        });
                    }
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub struct ChildWindow {
        hwnd: isize,
    }

    impl ChildWindow {
        pub fn new(parent_hwnd: isize, x: i32, y: i32, width: i32, height: i32) -> Option<Self> {
            // Ensure the parent Slint/winit HWND clips around child windows so its
            // OpenGL SwapBuffers never paints white over our Servo GPU child HWND!
            unsafe {
                let style = GetWindowLongPtrW(parent_hwnd, GWL_STYLE);
                let desired = style | (WS_CLIPCHILDREN as isize);
                if style != desired {
                    SetWindowLongPtrW(parent_hwnd, GWL_STYLE, desired);
                    SetWindowPos(
                        parent_hwnd,
                        0,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                }
            }

            let class_name: Vec<u16> = "LumeServoViewport\0".encode_utf16().collect();
            let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };

            REGISTER_CLASS.call_once(|| {
                let wc = WndClassW {
                    style: CS_OWNDC | CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: wnd_proc,
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: 0,
                    hCursor: unsafe { LoadCursorW(0, IDC_ARROW as *const u16) },
                    hbrBackground: 0,
                    lpszMenuName: std::ptr::null(),
                    lpszClassName: class_name.as_ptr(),
                };
                unsafe { RegisterClassW(&wc) };
            });

            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    std::ptr::null(),
                    WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                    x,
                    y,
                    width.max(1),
                    height.max(1),
                    parent_hwnd,
                    0,
                    hinstance,
                    std::ptr::null_mut(),
                )
            };
            if hwnd == 0 {
                None
            } else {
                Some(Self { hwnd })
            }
        }

        pub fn hwnd(&self) -> isize {
            self.hwnd
        }

        pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    0,
                    x,
                    y,
                    width.max(1),
                    height.max(1),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }

        pub fn set_visible(&self, visible: bool) {
            unsafe {
                ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
            }
        }

        pub fn set_cursor(cursor: PageCursor) {
            let id = match cursor {
                PageCursor::Pointer => IDC_HAND,
                PageCursor::Text => IDC_IBEAM,
                PageCursor::Wait => IDC_WAIT,
                PageCursor::Crosshair => IDC_CROSS,
                PageCursor::NotAllowed => IDC_NO,
                PageCursor::Grab | PageCursor::Grabbing | PageCursor::Default => IDC_ARROW,
            };
            CURRENT_CURSOR_ID.store(id as isize, Ordering::Relaxed);
            let hcursor = unsafe { LoadCursorW(0, id as *const u16) };
            if hcursor != 0 {
                unsafe { SetCursor(hcursor) };
            }
        }
    }

    impl Drop for ChildWindow {
        fn drop(&mut self) {
            if self.hwnd != 0 {
                unsafe { DestroyWindow(self.hwnd) };
            }
        }
    }
}

#[cfg(windows)]
pub use win::ChildWindow;
