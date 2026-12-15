//! Modo oscuro para controles Win32 nativos. Sin coste en reposo: solo cambia colores/temas
//! de los controles del sistema y responde a WM_CTLCOLOR* (que Windows envía al pintar).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use winapi::{
    shared::{
        minwindef::{BOOL, DWORD, LPARAM, LRESULT, TRUE, UINT, WPARAM},
        windef::{HBRUSH, HDC, HWND, RECT},
    },
    um::{
        dwmapi::DwmSetWindowAttribute,
        libloaderapi::{GetProcAddress, LoadLibraryW},
        uxtheme::SetWindowTheme,
        wingdi::{CreateSolidBrush, RGB, SetBkColor, SetTextColor},
        winuser::{
            EnumChildWindows, FillRect, GetClassNameW, GetClientRect, InvalidateRect, RedrawWindow,
            SendMessageW, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE,
        },
    },
};

pub static DARK: AtomicBool = AtomicBool::new(false);
static BG_BRUSH: AtomicUsize = AtomicUsize::new(0);
static EDIT_BRUSH: AtomicUsize = AtomicUsize::new(0);

const BG: u32 = 0x00202020; // COLORREF (0x00BBGGRR)
const EDIT_BG: u32 = 0x002B2B2B;
const FG: u32 = 0x00E6E6E6;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// ¿Windows está en modo oscuro para las apps?
pub fn system_dark() -> bool {
    use winapi::um::winreg::{HKEY_CURRENT_USER, RegGetValueW, RRF_RT_REG_DWORD};
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val = wide("AppsUseLightTheme");
    let mut data: DWORD = 1;
    let mut size: DWORD = 4;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut _ as *mut _,
            &mut size,
        )
    };
    r == 0 && data == 0
}

fn brushes() -> (HBRUSH, HBRUSH) {
    if BG_BRUSH.load(Ordering::Relaxed) == 0 {
        unsafe {
            BG_BRUSH.store(CreateSolidBrush(BG) as usize, Ordering::Relaxed);
            EDIT_BRUSH.store(CreateSolidBrush(EDIT_BG) as usize, Ordering::Relaxed);
        }
    }
    (BG_BRUSH.load(Ordering::Relaxed) as HBRUSH, EDIT_BRUSH.load(Ordering::Relaxed) as HBRUSH)
}

/// Menús (bandeja) oscuros: API no documentada de uxtheme (ordinal 135), presente en Win10 1903+.
fn set_app_mode(dark: bool) {
    unsafe {
        let lib = LoadLibraryW(wide("uxtheme.dll").as_ptr());
        if lib.is_null() {
            return;
        }
        let f = GetProcAddress(lib, 135 as *const i8);
        if !f.is_null() {
            let f: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(if dark { 2 } else { 3 }); // 2 = ForceDark, 3 = ForceLight
        }
        let flush = GetProcAddress(lib, 136 as *const i8);
        if !flush.is_null() {
            let flush: extern "system" fn() = std::mem::transmute(flush);
            flush();
        }
    }
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, buf.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

unsafe extern "system" fn theme_child(h: HWND, l: LPARAM) -> BOOL {
    let dark = l != 0;
    let class = class_of(h);
    let theme = match (dark, class.as_str()) {
        (false, _) => Some(""), // vuelve al tema por defecto
        (true, "SysListView32") | (true, "SysHeader32") => Some("DarkMode_ItemsView"),
        (true, "Edit") => Some("DarkMode_CFD"),
        (true, "Button") => Some("DarkMode_Explorer"),
        _ => None,
    };
    if let Some(t) = theme {
        let w = wide(t);
        unsafe {
            if t.is_empty() {
                SetWindowTheme(h, std::ptr::null(), std::ptr::null());
            } else {
                SetWindowTheme(h, w.as_ptr(), std::ptr::null());
            }
        }
    }
    if class == "SysListView32" {
        // Colores de la lista y su cabecera.
        const LVM_SETBKCOLOR: UINT = 0x1001;
        const LVM_SETTEXTCOLOR: UINT = 0x1024;
        const LVM_SETTEXTBKCOLOR: UINT = 0x1026;
        const LVM_GETHEADER: UINT = 0x101F;
        let (bg, fg) = if dark { (BG, FG) } else { (0x00FFFFFF, 0x00000000) };
        unsafe {
            SendMessageW(h, LVM_SETBKCOLOR, 0, bg as LPARAM);
            SendMessageW(h, LVM_SETTEXTCOLOR, 0, fg as LPARAM);
            SendMessageW(h, LVM_SETTEXTBKCOLOR, 0, bg as LPARAM);
            let header = SendMessageW(h, LVM_GETHEADER, 0, 0) as HWND;
            if !header.is_null() {
                let w = wide(if dark { "DarkMode_ItemsView" } else { "" });
                SetWindowTheme(header, if dark { w.as_ptr() } else { std::ptr::null() }, std::ptr::null());
            }
        }
    }
    if class == "Button" && dark {
        // Casillas: sin tema para que respeten el color de texto oscuro.
        const BM_GETCHECK_STYLE_MASK: i32 = 0xF;
        let style = unsafe { winapi::um::winuser::GetWindowLongW(h, winapi::um::winuser::GWL_STYLE) };
        let kind = style & BM_GETCHECK_STYLE_MASK;
        if kind == 2 || kind == 3 {
            // BS_CHECKBOX / BS_AUTOCHECKBOX
            let e = wide("");
            unsafe { SetWindowTheme(h, e.as_ptr(), e.as_ptr()) };
        }
    }
    TRUE
}

/// Aplica (o quita) el modo oscuro a la ventana y todos sus controles.
pub fn apply(hwnd: HWND, dark: bool) {
    DARK.store(dark, Ordering::Relaxed);
    let _ = brushes();
    set_app_mode(dark);
    unsafe {
        let v: BOOL = if dark { 1 } else { 0 };
        // 20 = DWMWA_USE_IMMERSIVE_DARK_MODE (19 en Win10 antiguos)
        if DwmSetWindowAttribute(hwnd, 20, &v as *const _ as *const _, 4) != 0 {
            DwmSetWindowAttribute(hwnd, 19, &v as *const _ as *const _, 4);
        }
        EnumChildWindows(hwnd, Some(theme_child), dark as LPARAM);
        RedrawWindow(
            hwnd,
            std::ptr::null(),
            std::ptr::null_mut(),
            RDW_ERASE | RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN,
        );
        InvalidateRect(hwnd, std::ptr::null(), TRUE);
    }
}

/// Manejador de mensajes de pintado para la ventana principal.
pub fn on_msg(hwnd: HWND, msg: UINT, w: WPARAM, _l: LPARAM) -> Option<LRESULT> {
    use winapi::um::winuser::{WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_ERASEBKGND};
    if !DARK.load(Ordering::Relaxed) {
        return None;
    }
    let (bg, edit) = brushes();
    unsafe {
        match msg {
            WM_ERASEBKGND => {
                let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                GetClientRect(hwnd, &mut r);
                FillRect(w as HDC, &r, bg);
                Some(1)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                SetTextColor(w as HDC, FG);
                SetBkColor(w as HDC, BG);
                Some(bg as LRESULT)
            }
            WM_CTLCOLOREDIT => {
                SetTextColor(w as HDC, FG);
                SetBkColor(w as HDC, EDIT_BG);
                Some(edit as LRESULT)
            }
            _ => None,
        }
    }
}

#[allow(dead_code)]
fn _rgb() -> u32 {
    RGB(0, 0, 0)
}
