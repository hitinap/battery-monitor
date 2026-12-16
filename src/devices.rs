//! Обнаружение устройств и запрос уровня заряда.
//!
//! Два источника данных:
//! 1. WinRT `Windows.Devices.Power.Battery` — Bluetooth-устройства
//!    и часть USB-устройств (отдающих батарею через стек Windows).
//! 2. HID feature-отчёты (SetupAPI) — fallback для USB-периферии.
//!
//! Всё выполняется в фоновом потоке с MTA-апартаментом COM; в UI-поток
//! результаты доставляются через PostMessage.

use std::sync::mpsc::Receiver;
use std::thread;
use windows::core::*;
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationUpdate, DeviceWatcher};
use windows::Devices::Power::{Battery, BatteryReport};
use windows::System::Power::BatteryStatus;
use windows::Foundation::TypedEventHandler;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_DEVICES_UPDATED: u32 = WM_APP + 1;
pub const WM_REQUEST_REFRESH: u32 = WM_APP + 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Connection {
    Bluetooth,
    Usb,
    Other,
}

#[derive(Clone, Debug)]
pub struct DeviceEntry {
    pub id: String,
    pub name: String,
    pub percent: Option<u8>,
    pub charging: bool,
    pub connection: Connection,
}

pub fn start_monitor(hwnd: HWND, rx: Receiver<()>) {
    // 1. Преобразуем сырой указатель HWND в isize ДО создания потока.
    // Тип isize реализует трейт Send, что удовлетворяет требованиям thread::spawn.
    let raw_hwnd = hwnd.0 as isize;

    thread::spawn(move || unsafe {
        // 2. Восстанавливаем HWND внутри потока для удобства использования
        let hwnd = HWND(raw_hwnd as _);
        
        let _com = CoInitializeEx(None, COINIT_MULTITHREADED);
        post_devices(hwnd);
        
        // Added receives DeviceInformation; Updated and Removed receive DeviceInformationUpdate.
        let mut keep: Option<(
            DeviceWatcher,
            TypedEventHandler<DeviceWatcher, DeviceInformation>,
            TypedEventHandler<DeviceWatcher, DeviceInformationUpdate>,
            TypedEventHandler<DeviceWatcher, DeviceInformationUpdate>,
        )> = None;
        
        if let Ok(selector) = Battery::GetDeviceSelector() {
            if let Ok(watcher) = DeviceInformation::CreateWatcherAqsFilter(&selector) {
                // 3. Используем raw_hwnd внутри замыканий обработчиков событий
                let on_added = TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(move |_, _| {
                    unsafe { let _ = PostMessageW(HWND(raw_hwnd as _), WM_REQUEST_REFRESH, WPARAM(0), LPARAM(0)); }
                    Ok(())
                });
                
                let on_updated = TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, _| {
                    unsafe { let _ = PostMessageW(HWND(raw_hwnd as _), WM_REQUEST_REFRESH, WPARAM(0), LPARAM(0)); }
                    Ok(())
                });
                
                let on_removed = TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, _| {
                    unsafe { let _ = PostMessageW(HWND(raw_hwnd as _), WM_REQUEST_REFRESH, WPARAM(0), LPARAM(0)); }
                    Ok(())
                });
                
                if watcher.Added(&on_added).is_ok()
                    && watcher.Removed(&on_removed).is_ok()
                    && watcher.Updated(&on_updated).is_ok()
                {
                    let _ = watcher.Start();
                    keep = Some((watcher, on_added, on_updated, on_removed));
                }
            }
        }
        let _ = keep;
        
        while rx.recv().is_ok() {
            post_devices(hwnd);
        }
    });
}

fn post_devices(hwnd: HWND) {
    let devices = query_all();
    let boxed = Box::into_raw(Box::new(devices)) as isize;
    unsafe {
        let _ = PostMessageW(hwnd, WM_DEVICES_UPDATED, WPARAM(0), LPARAM(boxed));
    }
}

pub fn query_all() -> Vec<DeviceEntry> {
    let mut out = Vec::new();
    collect_winrt(&mut out);
    collect_hid(&mut out);
    out
}

fn collect_winrt(out: &mut Vec<DeviceEntry>) {
    let Ok(selector) = Battery::GetDeviceSelector() else { return };
    let Ok(op) = DeviceInformation::FindAllAsyncAqsFilter(&selector) else { return };
    let Ok(col) = op.get() else { return };

    let size = col.Size().unwrap_or(0);
    for i in 0..size {
        let Ok(info) = col.GetAt(i) else { continue };
        let id = info.Id().map(|s| s.to_string()).unwrap_or_default();
        let name = info.Name().map(|s| s.to_string()).unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let Ok(bop) = Battery::FromIdAsync(&HSTRING::from(&id)) else { continue };
        let Ok(battery) = bop.get() else { continue };
        let Ok(report) = battery.GetReport() else { continue };

        let percent = compute_percent(&report);
        let charging = report.Status().ok().map(|status| status == BatteryStatus::Charging).unwrap_or(false);
        let connection = if id.contains("BTH") {
            Connection::Bluetooth
        } else if id.to_uppercase().contains("USB") {
            Connection::Usb
        } else {
            Connection::Other
        };
        out.push(DeviceEntry {
            id: format!("winrt::{id}"),
            name,
            percent,
            charging,
            connection,
        });
    }
}

fn compute_percent(report: &BatteryReport) -> Option<u8> {
    let rem = report.RemainingCapacityInMilliwattHours().ok()?.Value().ok()?;
    let full = report.FullChargeCapacityInMilliwattHours().ok()?.Value().ok()?;
    if full <= 0 {
        return None;
    }
    Some(((rem as i64 * 100) / full as i64).clamp(0, 100) as u8)
}

fn collect_hid(out: &mut Vec<DeviceEntry>) {
    unsafe {
        let guid = HidD_GetHidGuid();
        let Ok(hdev) = SetupDiGetClassDevsW(Some(&guid), None, None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE)
        else {
            return;
        };

        let mut idx = 0u32;
        loop {
            let mut ifdata = SP_DEVICE_INTERFACE_DATA::default();
            ifdata.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if SetupDiEnumDeviceInterfaces(hdev, None, &guid, idx, &mut ifdata).is_err() {
                break;
            }
            idx += 1;

            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(hdev, &ifdata, None, 0, Some(&mut required), None);
            if required == 0 {
                continue;
            }
            let mut buf = vec![0u8; required as usize];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(hdev, &ifdata, Some(detail), required, None, None).is_err() {
                continue;
            }
            let path = PWSTR::from_raw((*detail).DevicePath.as_mut_ptr()).to_string().unwrap_or_default();
            if path.is_empty() {
                continue;
            }

            if let Some(entry) = probe_hid_device(&path) {
                if out.iter().any(|e| e.name.eq_ignore_ascii_case(&entry.name)) {
                    continue;
                }
                out.push(entry);
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(hdev);
    }
}

fn probe_hid_device(path: &str) -> Option<DeviceEntry> {
    unsafe {
        let hfile = CreateFileW(
            &HSTRING::from(path),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        );
        if hfile.is_err() {
            return None;
        }
        let hfile = hfile.unwrap();
        if hfile.is_invalid() {
            return None;
        }

        let mut attrs = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        let _ = HidD_GetAttributes(hfile, &mut attrs);
        let name = product_string(hfile);

        let mut preparsed: PHIDP_PREPARSED_DATA = PHIDP_PREPARSED_DATA::default();
        if !HidD_GetPreparsedData(hfile, &mut preparsed).as_bool() {
            let _ = CloseHandle(hfile);
            return None;
        }
        let mut caps = HIDP_CAPS::default();
        let caps_ok = HidP_GetCaps(preparsed, &mut caps) == NTSTATUS(0);
        let percent = if caps_ok {
            query_hid_battery(hfile, preparsed, &caps)
        } else {
            None
        };
        HidD_FreePreparsedData(preparsed);
        let _ = CloseHandle(hfile);

        let known_input = caps_ok && caps.UsagePage == 0x01 && (0x01..=0x06).contains(&caps.Usage);
        if percent.is_none() && !known_input {
            return None;
        }

        let connection = if path.contains("BTHENUM") || path.starts_with("\\\\?\\BTH") {
            Connection::Bluetooth
        } else if path.to_uppercase().contains("USB") {
            Connection::Usb
        } else {
            Connection::Other
        };

        Some(DeviceEntry {
            id: format!("hid::{:04X}:{:04X}", attrs.VendorID, attrs.ProductID),
            name: name.unwrap_or_else(|| "Устройство HID".to_string()),
            percent,
            charging: false,
            connection,
        })
    }
}

fn query_hid_battery(hfile: HANDLE, preparsed: PHIDP_PREPARSED_DATA, caps: &HIDP_CAPS) -> Option<u8> {
    unsafe {
        let mut len = caps.NumberFeatureValueCaps;
        if len == 0 {
            return None;
        }
        let mut value_caps = vec![HIDP_VALUE_CAPS::default(); len as usize];
        if HidP_GetValueCaps(
            HIDP_REPORT_TYPE(2), // HidP_Feature
            value_caps.as_mut_ptr(),
            &mut len,
            preparsed,
        ) != NTSTATUS(0)
        {
            return None;
        }

        let target = value_caps[..len as usize].iter().find(|c| {
            let usage = c.Anonymous.NotRange.Usage;
            (c.UsagePage == 0x84 && usage == 0x66)
                || (c.UsagePage == 0x85 && usage == 0x66)
                || (c.UsagePage == 0x0B && usage == 0x2F)
        })?;

        let report_len = caps.FeatureReportByteLength as usize;
        if report_len == 0 {
            return None;
        }
        let mut report = vec![0u8; report_len];
        if target.ReportID != 0 {
            report[0] = target.ReportID;
        }
        if !HidD_GetFeature(hfile, report.as_mut_ptr() as *mut _, report.len() as u32).as_bool() {
            return None;
        }
        let mut value = 0u32;
        if HidP_GetUsageValue(
            HIDP_REPORT_TYPE(2), // HidP_Feature
            target.UsagePage,
            target.LinkCollection,
            target.Anonymous.NotRange.Usage,
            &mut value,
            preparsed,
            &report,
        ) != NTSTATUS(0)
        {
            return None;
        }
        if value <= 100 { Some(value as u8) } else { None }
    }
}

fn product_string(hfile: HANDLE) -> Option<String> {
    unsafe {
        let mut buf = [0u16; 128];
        if !HidD_GetProductString(hfile, buf.as_mut_ptr() as *mut _, buf.len() as u32).as_bool() {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if end == 0 {
            return None;
        }
        let s = String::from_utf16_lossy(&buf[..end]);
        if s.trim().is_empty() {
            None
        } else {
            Some(s)
        }
    }
}
