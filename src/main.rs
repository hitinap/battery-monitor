#![windows_subsystem = "windows"]

mod devices;

use devices::{DeviceEntry, WM_DEVICES_UPDATED, WM_REQUEST_REFRESH};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use windows::core::*;
use windows::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_LBUTTON};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const TRAY_ID: u32 = 1;
const WM_TRAYICON: u32 = WM_APP;
const EXIT_ROW: i32 = i32::MAX;

const PAD: i32 = 14;
const ROW_H: i32 = 40;
const GAP: i32 = 6;
const BAR_W: i32 = 96;
const BAR_H: i32 = 9;
const FOOTER_H: i32 = 30;

struct AppState {
    main_hwnd: HWND,
    popup_hwnd: HWND,
    popup_visible: bool,
    devices: Vec<DeviceEntry>,
    hover: i32,
    refresh_tx: Option<Sender<()>>,
}

unsafe impl Send for AppState {}

static STATE: OnceLock<Mutex<AppState>> = OnceLock::new();
fn state() -> &'static Mutex<AppState> {
    STATE.get_or_init(|| {
        Mutex::new(AppState {
            main_hwnd: HWND::default(),
            popup_hwnd: HWND::default(),
            popup_visible: false,
            devices: Vec::new(),
            hover: -1,
            refresh_tx: None,
        })
    })
}

fn main() {
    unsafe {
        let mutex = CreateMutexW(None, true, w!("Local\\TrayBatteryMonitorRust"));
        if mutex.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }

        let module = GetModuleHandleW(None).unwrap_or_default();
        let hinst = HINSTANCE(module.0);
        register_classes(hinst);

        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("TrayBatteryMain"),
            w!("TrayBattery"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        let popup = match CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("TrayBatteryPopup"),
            w!(""),
            WS_POPUP,
            0,
            0,
            200,
            100,
            None,
            None,
            hinst,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        {
            let mut st = state().lock().unwrap();
            st.main_hwnd = hwnd;
            st.popup_hwnd = popup;
        }

        setup_tray_icon(hwnd);

        let hid_guid = HidD_GetHidGuid();
        let filter = DEV_BROADCAST_HANDLE {
            dbch_size: size_of::<DEV_BROADCAST_HANDLE>() as u32,
            dbch_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbch_reserved: 0,
            dbch_handle: HANDLE::default(),
            dbch_hdevnotify: HDEVNOTIFY::default(),
            dbch_eventguid: hid_guid,
            dbch_nameoffset: 0,
            dbch_data: [0],
        };
        let _ = RegisterDeviceNotificationW(
            hwnd,
            &filter as *const _ as *const _,
            DEVICE_NOTIFY_ALL_INTERFACE_CLASSES,
        );

        let (tx, rx) = std::sync::mpsc::channel::<()>();
        state().lock().unwrap().refresh_tx = Some(tx);
        devices::start_monitor(hwnd, rx);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn register_classes(hinst: HINSTANCE) {
    unsafe {
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(main_wndproc),
            hInstance: hinst,
            lpszClassName: w!("TrayBatteryMain"),
            ..Default::default()
        });
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(popup_wndproc),
            hInstance: hinst,
            lpszClassName: w!("TrayBatteryPopup"),
            ..Default::default()
        });
    }
}

fn setup_tray_icon(hwnd: HWND) {
    unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: load_icon(),
            ..Default::default()
        };
        let tip: Vec<u16> = "Заряд устройств".encode_utf16().chain([0]).collect();
        nid.szTip[..tip.len()].copy_from_slice(&tip);
        let _ = Shell_NotifyIconW(NIM_ADD, &mut nid);
    }
}

fn load_icon() -> HICON {
    unsafe {
        let bytes = include_bytes!("../res/tray.ico");
        if bytes.len() < 6 {
            return HICON::default();
        }
        let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        if count == 0 {
            return HICON::default();
        }
        let mut best = 0usize;
        let mut best_size = 0u32;
        for i in 0..count {
            let off = 6 + 16 * i;
            if off + 16 > bytes.len() {
                break;
            }
            let sz = u32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap_or([0; 4]));
            if sz > best_size {
                best_size = sz;
                best = off;
            }
        }
        if best_size == 0 {
            return HICON::default();
        }
        let offset = u32::from_le_bytes(bytes[best + 12..best + 16].try_into().unwrap_or([0; 4])) as usize;
        if offset + best_size as usize > bytes.len() {
            return HICON::default();
        }
        let icon = CreateIconFromResourceEx(
            &bytes[offset..offset + best_size as usize],
            true,
            0x00030000,
            0,
            0,
            LR_DEFAULTCOLOR,
        );
        match icon {
            Ok(h) if !h.is_invalid() => h,
            _ => HICON::default(),
        }
    }
}

extern "system" fn main_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TRAYICON => {
                let event = lparam.0 as u32;
                if event == WM_LBUTTONUP || event == WM_RBUTTONUP {
                    toggle_popup();
                }
                LRESULT(0)
            }
            WM_REQUEST_REFRESH | WM_DEVICECHANGE => {
                if let Some(tx) = &state().lock().unwrap().refresh_tx {
                    let _ = tx.send(());
                }
                LRESULT(0)
            }
            WM_DEVICES_UPDATED => {
                let boxed = Box::from_raw(lparam.0 as *mut Vec<DeviceEntry>);
                let mut st = state().lock().unwrap();
                st.devices = *boxed;
                if st.popup_visible {
                    let (w, h) = calc_popup_size(&st.devices);
                    let _ = SetWindowPos(
                        st.popup_hwnd,
                        HWND_TOP,
                        0,
                        0,
                        w,
                        h,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    set_round_region(st.popup_hwnd, w, h);
                    let _ = InvalidateRect(st.popup_hwnd, None, false);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let st = state().lock().unwrap();
                let mut nid = NOTIFYICONDATAW {
                    cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: st.main_hwnd,
                    uID: TRAY_ID,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &mut nid);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

extern "system" fn popup_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                paint_popup(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_TIMER => {
                let mut close = GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0;
                if !close {
                    let mut cur = POINT::default();
                    let _ = GetCursorPos(&mut cur);
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rc);
                    let inside = PtInRect(&rc, cur).as_bool();
                    if !inside && GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 {
                        close = true;
                    }
                }
                if close {
                    hide_popup();
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let idx = hit_test(lparam);
                let changed = {
                    let mut st = state().lock().unwrap();
                    let changed = st.hover != idx;
                    st.hover = idx;
                    changed
                };
                if changed {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                LRESULT(0)
            }
            0x02A3 => { // WM_MOUSELEAVE
                state().lock().unwrap().hover = -1;
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if hit_test(lparam) == EXIT_ROW {
                    hide_popup();
                    let main = state().lock().unwrap().main_hwnd;
                    let _ = PostMessageW(main, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                hide_popup();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn toggle_popup() {
    let (popup, visible) = {
        let st = state().lock().unwrap();
        (st.popup_hwnd, st.popup_visible)
    };
    if visible {
        hide_popup();
    } else {
        show_popup(popup);
    }
    if let Some(tx) = &state().lock().unwrap().refresh_tx {
        let _ = tx.send(());
    }
}

fn show_popup(popup: HWND) {
    let (devices, main) = {
        let st = state().lock().unwrap();
        (st.devices.clone(), st.main_hwnd)
    };
    let (w, h) = calc_popup_size(&devices);
    unsafe {
        let mut x;
        let mut y;
        let ident = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: main,
            uID: TRAY_ID,
            guidItem: GUID::zeroed(),
        };
        match Shell_NotifyIconGetRect(&ident) {
            Ok(rc) => {
                x = rc.right - w;
                y = rc.top - h;
            }
            Err(_) => {
                let mut cur = POINT::default();
                let _ = GetCursorPos(&mut cur);
                x = cur.x - w;
                y = cur.y - h;
            }
        }
        let scr_w = GetSystemMetrics(SM_CXSCREEN);
        let scr_h = GetSystemMetrics(SM_CYSCREEN);
        if x < 0 {
            x = 0;
        }
        if y < 0 {
            y = 0;
        }
        if x + w > scr_w {
            x = scr_w - w;
        }
        if y + h > scr_h {
            y = scr_h - h;
        }

        let _ = SetWindowPos(popup, HWND_TOP, x, y, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
        set_round_region(popup, w, h);
        let _ = SetTimer(popup, 1, 150, None);
        state().lock().unwrap().popup_visible = true;
        let _ = InvalidateRect(popup, None, true);
    }
}

fn hide_popup() {
    let mut st = state().lock().unwrap();
    unsafe {
        let _ = KillTimer(st.popup_hwnd, 1);
        let _ = ShowWindow(st.popup_hwnd, SW_HIDE);
        st.popup_visible = false;
        st.hover = -1;
    }
}

fn set_round_region(hwnd: HWND, w: i32, h: i32) {
    unsafe {
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, 10, 10);
        let _ = SetWindowRgn(hwnd, rgn, true);
    }
}

fn rows_height(n: usize) -> i32 {
    let rows = n.max(1) as i32;
    PAD + rows * ROW_H + (rows - 1) * GAP + 10 + FOOTER_H + PAD
}

fn hit_test(lparam: LPARAM) -> i32 {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let _ = x;
    let n = state().lock().unwrap().devices.len() as i32;
    let max_y = PAD + n.max(1) * ROW_H + (n.max(1) - 1) * GAP;
    if (PAD..max_y).contains(&y) {
        let idx = (y - PAD) / (ROW_H + GAP);
        if idx < n {
            return idx;
        }
        return -1;
    }
    let foot_y = max_y + 4;
    if (foot_y + 4..foot_y + 4 + FOOTER_H - 6).contains(&y) {
        return EXIT_ROW;
    }
    -1
}

fn calc_popup_size(devices: &[DeviceEntry]) -> (i32, i32) {
    unsafe {
        let hdc = GetDC(None);
        let font = create_font(16);
        let old = SelectObject(hdc, font);
        let mut text_w = extent(hdc, "Устройства не найдены").cx;
        for d in devices {
            text_w = text_w.max(extent(hdc, &d.name).cx);
        }
        text_w = text_w.max(extent(hdc, "100% (зарядка)").cx);
        text_w = text_w.max(extent(hdc, "Подключено").cx);
        text_w = text_w.max(extent(hdc, "Выход").cx + 10);
        let _ = SelectObject(hdc, old);
        let _ = DeleteObject(font);
        let _ = ReleaseDC(None, hdc);

        let w = (PAD * 2 + text_w + 12).max(240);
        (w, rows_height(devices.len()))
    }
}

fn extent(hdc: HDC, s: &str) -> SIZE {
    unsafe {
        let mut size = SIZE::default();
        let wide: Vec<u16> = s.encode_utf16().collect();
        let _ = GetTextExtentPoint32W(hdc, &wide, &mut size);
        size
    }
}

fn create_font(height: i32) -> HFONT {
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            DEFAULT_PITCH.0 as u32,
            w!("Segoe UI"),
        )
    }
}

struct SendSyncBrush(HBRUSH);
unsafe impl Send for SendSyncBrush {}
unsafe impl Sync for SendSyncBrush {}

fn hover_brush() -> HBRUSH {
    static B: OnceLock<SendSyncBrush> = OnceLock::new();
    B.get_or_init(|| SendSyncBrush(unsafe { CreateSolidBrush(COLORREF(0x00F0F0F0)) })).0
}

fn battery_color(p: u8, charging: bool) -> COLORREF {
    let v = if charging {
        0x00E5881E
    } else if p >= 50 {
        0x0050AF4C
    } else if p >= 20 {
        0x0026A7FF
    } else {
        0x003539E5
    };
    COLORREF(v)
}

fn paint_popup(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let w = client.right;
        let h = client.bottom;

        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem, bmp);

        FillRect(mem, &client, GetSysColorBrush(COLOR_WINDOW));
        SetBkMode(mem, TRANSPARENT);

        let font_name = create_font(16);
        let font_small = create_font(14);
        let old_font = SelectObject(mem, font_name);

        let (devices, hover) = {
            let st = state().lock().unwrap();
            (st.devices.clone(), st.hover)
        };

        if devices.is_empty() {
            SetTextColor(mem, COLORREF(GetSysColor(COLOR_GRAYTEXT)));
            let mut rc = RECT { left: PAD, top: PAD, right: w - PAD, bottom: PAD + ROW_H };
            let mut text: Vec<u16> = "Устройства не найдены".encode_utf16().chain([0]).collect();
            let _ = DrawTextW(mem, &mut text, &mut rc as *mut _, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        }

        let mut y = PAD;
        for (i, d) in devices.iter().enumerate() {
            if hover == i as i32 {
                let rc = RECT { left: PAD - 6, top: y - 3, right: w - PAD + 6, bottom: y + ROW_H + 3 };
                FillRect(mem, &rc, hover_brush());
            }

            SetTextColor(mem, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
            let name_rc = RECT { left: PAD, top: y, right: w - PAD, bottom: y + 20 };
            let mut name: Vec<u16> = d.name.encode_utf16().chain([0]).collect();
            let _ = DrawTextW(mem, &mut name, &mut name_rc.clone() as *mut _, DT_SINGLELINE | DT_END_ELLIPSIS | DT_LEFT | DT_VCENTER);

            let status_y = y + 22;
            match d.percent {
                Some(p) => {
                    let bar_rc = RECT {
                        left: PAD + 1,
                        top: status_y + 3,
                        right: PAD + 1 + BAR_W,
                        bottom: status_y + 3 + BAR_H,
                    };
                    let border = CreatePen(PS_SOLID, 1, COLORREF(0x00808080));
                    let old_pen = SelectObject(mem, border);
                    let old_brush = SelectObject(mem, GetStockObject(NULL_BRUSH));
                    let _ = RoundRect(mem, bar_rc.left, bar_rc.top, bar_rc.right, bar_rc.bottom, 4, 4);
                    let _ = SelectObject(mem, old_brush);
                    let _ = SelectObject(mem, old_pen);
                    let _ = DeleteObject(border);

                    let fill_w = (BAR_W - 4) * p as i32 / 100;
                    if fill_w > 0 {
                        let fill = CreateSolidBrush(battery_color(p, d.charging));
                        let fill_rc = RECT {
                            left: bar_rc.left + 2,
                            top: bar_rc.top + 2,
                            right: bar_rc.left + 2 + fill_w,
                            bottom: bar_rc.bottom - 2,
                        };
                        FillRect(mem, &fill_rc, fill);
                        let _ = DeleteObject(fill);
                    }

                    let _ = SelectObject(mem, font_small);
                    SetTextColor(mem, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
                    let label = if d.charging { format!("{p}% (зарядка)") } else { format!("{p}%") };
                    let pct_rc = RECT { left: bar_rc.right + 8, top: status_y - 2, right: w - PAD, bottom: status_y + 18 };
                    let mut label_wide: Vec<u16> = label.encode_utf16().chain([0]).collect();
                    let _ = DrawTextW(mem, &mut label_wide, &mut pct_rc.clone() as *mut _, DT_SINGLELINE | DT_LEFT | DT_VCENTER);
                    let _ = SelectObject(mem, font_name);
                }
                None => {
                    let pen = CreatePen(PS_SOLID, 2, COLORREF(0x002E7D32));
                    let old_pen = SelectObject(mem, pen);
                    let bx = PAD + 2;
                    let by = status_y + 10;
                    let _ = MoveToEx(mem, bx, by, None);
                    let _ = LineTo(mem, bx + 4, by + 4);
                    let _ = LineTo(mem, bx + 11, by - 5);
                    let _ = SelectObject(mem, old_pen);
                    let _ = DeleteObject(pen);

                    let _ = SelectObject(mem, font_small);
                    SetTextColor(mem, COLORREF(0x002E7D32));
                    let ok_rc = RECT { left: bx + 18, top: status_y - 2, right: w - PAD, bottom: status_y + 18 };
                    let mut text: Vec<u16> = "Подключено".encode_utf16().chain([0]).collect();
                    let _ = DrawTextW(mem, &mut text, &mut ok_rc.clone() as *mut _, DT_SINGLELINE | DT_LEFT | DT_VCENTER);
                    let _ = SelectObject(mem, font_name);
                }
            }
            y += ROW_H + GAP;
        }

        let foot_y = y + 4;
        let sep = RECT { left: PAD, top: foot_y, right: w - PAD, bottom: foot_y + 1 };
        FillRect(mem, &sep, GetSysColorBrush(COLOR_GRAYTEXT));
        if hover == EXIT_ROW {
            let rc = RECT { left: PAD - 6, top: foot_y + 4, right: w - PAD + 6, bottom: foot_y + 4 + FOOTER_H - 6 };
            FillRect(mem, &rc, hover_brush());
        }
        SetTextColor(mem, COLORREF(GetSysColor(COLOR_GRAYTEXT)));
        let exit_rc = RECT { left: PAD, top: foot_y + 4, right: w - PAD, bottom: foot_y + 4 + FOOTER_H - 6 };
        let mut text: Vec<u16> = "Выход".encode_utf16().chain([0]).collect();
        let _ = DrawTextW(mem, &mut text, &mut exit_rc.clone() as *mut _, DT_SINGLELINE | DT_LEFT | DT_VCENTER);

        let pen = CreatePen(PS_SOLID, 1, COLORREF(0x00B4B4B4));
        let old_pen = SelectObject(mem, pen);
        let old_brush = SelectObject(mem, GetStockObject(NULL_BRUSH));
        let _ = RoundRect(mem, 0, 0, w - 1, h - 1, 10, 10);
        let _ = SelectObject(mem, old_brush);
        let _ = SelectObject(mem, old_pen);
        let _ = DeleteObject(pen);

        let _ = BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        let _ = SelectObject(mem, old_font);
        let _ = SelectObject(mem, old_bmp);
        let _ = DeleteObject(font_name);
        let _ = DeleteObject(font_small);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}
