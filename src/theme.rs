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

/// Funciones no documentadas de uxtheme.dll (por ordinal), las mismas que usan Explorer,
/// Notepad++ y otros para el modo oscuro Win32 (Windows 10 1809+).
fn ux(ordinal: usize) -> Option<usize> {
    unsafe {
        let lib = LoadLibraryW(wide("uxtheme.dll").as_ptr());
        if lib.is_null() {
            return None;
        }
        let f = GetProcAddress(lib, ordinal as *const i8);
        if f.is_null() { None } else { Some(f as usize) }
    }
}

fn set_app_mode(dark: bool) {
    unsafe {
        if let Some(f) = ux(135) {
            // SetPreferredAppMode (1903+): 1 = AllowDark, 3 = ForceLight
            let f: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(if dark { 1 } else { 3 });
        }
        if let Some(f) = ux(104) {
            // RefreshImmersiveColorPolicyState
            let f: extern "system" fn() = std::mem::transmute(f);
            f();
        }
        if let Some(f) = ux(136) {
            // FlushMenuThemes
            let f: extern "system" fn() = std::mem::transmute(f);
            f();
        }
    }
}

fn allow_dark(h: HWND, dark: bool) {
    unsafe {
        if let Some(f) = ux(133) {
            // AllowDarkModeForWindow
            let f: extern "system" fn(HWND, BOOL) -> BOOL = std::mem::transmute(f);
            f(h, dark as BOOL);
        }
    }
}

/// Llamar antes de crear ventanas.
pub fn init(dark: bool) {
    set_app_mode(dark);
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, buf.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn set_theme(h: HWND, name: Option<&str>) {
    let w = name.map(wide);
    unsafe {
        SetWindowTheme(h, w.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()), std::ptr::null());
    }
}

unsafe extern "system" fn theme_child(h: HWND, l: LPARAM) -> BOOL {
    use winapi::um::winuser::{GWL_STYLE, GetWindowLongW, WM_THEMECHANGED};
    let dark = l != 0;
    let class = class_of(h);
    allow_dark(h, dark);
    match class.as_str() {
        "Button" => {
            let kind = unsafe { GetWindowLongW(h, GWL_STYLE) } & 0xF;
            if dark && (kind == 2 || kind == 3) {
                // Casillas sin tema, para que el texto use el color claro de WM_CTLCOLORSTATIC.
                let e = wide("");
                unsafe { SetWindowTheme(h, e.as_ptr(), e.as_ptr()) };
            } else if kind == 0 || kind == 1 || kind == 0xB {
                // Botones normales: en oscuro se dibujan a mano (WM_DRAWITEM), en claro, los de Windows.
                use winapi::um::winuser::SetWindowLongW;
                let style = unsafe { GetWindowLongW(h, GWL_STYLE) } & !0xF;
                let new_kind = if dark { 0xB } else { 0 }; // BS_OWNERDRAW / BS_PUSHBUTTON
                unsafe { SetWindowLongW(h, GWL_STYLE, style | new_kind) };
                set_theme(h, Some("Explorer"));
                unsafe { InvalidateRect(h, std::ptr::null(), TRUE) };
            }
        }
        "SysListView32" => {
            set_theme(h, Some(if dark { "DarkMode_Explorer" } else { "Explorer" }));
            const LVM_GETHEADER: UINT = 0x101F;
            let header = unsafe { SendMessageW(h, LVM_GETHEADER, 0, 0) } as HWND;
            if !header.is_null() {
                allow_dark(header, dark);
                set_theme(header, Some(if dark { "DarkMode_ItemsView" } else { "ItemsView" }));
                unsafe { SendMessageW(header, WM_THEMECHANGED, 0, 0) };
                unsafe {
                    winapi::um::commctrl::SetWindowSubclass(h, Some(list_subclass), 1, 0);
                }
            }
            list_colors(h);
        }
        "SysHeader32" => set_theme(h, Some(if dark { "DarkMode_ItemsView" } else { "ItemsView" })),
        "Edit" => set_theme(h, Some(if dark { "DarkMode_CFD" } else { "CFD" })),
        "ScrollBar" | "msctls_trackbar32" => set_theme(h, Some(if dark { "DarkMode_Explorer" } else { "Explorer" })),
        _ => {}
    }
    unsafe { SendMessageW(h, WM_THEMECHANGED, 0, 0) };
    if class == "SysListView32" {
        // WM_THEMECHANGED restablece los colores de la lista: se aplican después.
        list_colors(h);
    }
    TRUE
}

/// Colores de la lista (se reaplican también al cambiar su contenido).
pub fn list_colors(h: HWND) {
    const LVM_SETBKCOLOR: UINT = 0x1001;
    const LVM_SETTEXTCOLOR: UINT = 0x1024;
    const LVM_SETTEXTBKCOLOR: UINT = 0x1026;
    let dark = DARK.load(Ordering::Relaxed);
    let (bg, fg) = if dark { (BG, FG) } else { (0x00FFFFFF, 0x00000000) };
    unsafe {
        // LVS_EX_DOUBLEBUFFER nativo: sin parpadeo y respeta el color de fondo.
        SendMessageW(h, 0x1036, 0x0001_0000, 0x0001_0000);
        SendMessageW(h, LVM_SETBKCOLOR, 0, bg as LPARAM);
        SendMessageW(h, LVM_SETTEXTCOLOR, 0, fg as LPARAM);
        SendMessageW(h, LVM_SETTEXTBKCOLOR, 0, bg as LPARAM);
        InvalidateRect(h, std::ptr::null(), TRUE);
    }
}

/// Aplica (o quita) el modo oscuro a la ventana y todos sus controles.
pub fn apply(hwnd: HWND, dark: bool) {
    use winapi::um::winuser::{
        SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WM_NCACTIVATE,
    };
    DARK.store(dark, Ordering::Relaxed);
    let _ = brushes();
    set_app_mode(dark);
    allow_dark(hwnd, dark);
    unsafe {
        let v: BOOL = if dark { 1 } else { 0 };
        // Barra de título: 20 (Win10 20H1+ y Win11) y 19 (Win10 1809-1909).
        DwmSetWindowAttribute(hwnd, 20, &v as *const _ as *const _, 4);
        DwmSetWindowAttribute(hwnd, 19, &v as *const _ as *const _, 4);
        EnumChildWindows(hwnd, Some(theme_child), dark as LPARAM);
        // Forzar el repintado del marco (si no, Win10 no cambia la barra hasta reactivar).
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        let active = winapi::um::winuser::GetForegroundWindow() == hwnd;
        SendMessageW(hwnd, WM_NCACTIVATE, (!active) as WPARAM, 0);
        SendMessageW(hwnd, WM_NCACTIVATE, active as WPARAM, 0);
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
            0x002B => draw_button(_l),       // WM_DRAWITEM
            0x004E => list_custom_draw(_l),  // WM_NOTIFY
            _ => None,
        }
    }
}

const BTN_BG: u32 = 0x00333333;
const BTN_DOWN: u32 = 0x00474747;
const BTN_BORDER: u32 = 0x00606060;
const SEL_BG: u32 = 0x00505050;

/// Dibuja un botón en modo oscuro (fondo gris oscuro, borde, texto claro).
unsafe fn draw_button(l: LPARAM) -> Option<LRESULT> {
    use winapi::um::{
        wingdi::{DeleteObject, SetBkMode, TRANSPARENT},
        winuser::{DRAWITEMSTRUCT, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DrawTextW, FrameRect, GetWindowTextW, ODS_DISABLED, ODS_SELECTED, ODT_BUTTON},
    };
    let d = unsafe { &*(l as *const DRAWITEMSTRUCT) };
    if d.CtlType != ODT_BUTTON {
        return None;
    }
    unsafe {
        let down = d.itemState & ODS_SELECTED != 0;
        let disabled = d.itemState & ODS_DISABLED != 0;
        let fill = CreateSolidBrush(if down { BTN_DOWN } else { BTN_BG });
        FillRect(d.hDC, &d.rcItem, fill);
        DeleteObject(fill as _);
        let border = CreateSolidBrush(BTN_BORDER);
        FrameRect(d.hDC, &d.rcItem, border);
        DeleteObject(border as _);
        let mut buf = [0u16; 128];
        let n = GetWindowTextW(d.hwndItem, buf.as_mut_ptr(), 128);
        SetBkMode(d.hDC, TRANSPARENT as i32);
        SetTextColor(d.hDC, if disabled { 0x00808080 } else { FG });
        let mut r = d.rcItem;
        DrawTextW(d.hDC, buf.as_ptr(), n, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    Some(1)
}

/// Fila seleccionada de la lista: gris medio con texto claro (en vez de blanco).
unsafe fn list_custom_draw(l: LPARAM) -> Option<LRESULT> {
    use winapi::um::commctrl::{
        CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDIS_FOCUS, CDIS_SELECTED, CDRF_NEWFONT, CDRF_NOTIFYITEMDRAW,
        LVIS_SELECTED, LVM_GETITEMSTATE, NM_CUSTOMDRAW, NMLVCUSTOMDRAW,
    };
    let hdr = unsafe { &*(l as *const winapi::um::winuser::NMHDR) };
    if hdr.code != NM_CUSTOMDRAW || class_of(hdr.hwndFrom) != "SysListView32" {
        return None;
    }
    let cd = unsafe { &mut *(l as *mut NMLVCUSTOMDRAW) };
    match cd.nmcd.dwDrawStage {
        CDDS_PREPAINT => Some(CDRF_NOTIFYITEMDRAW as LRESULT),
        CDDS_ITEMPREPAINT => {
            let item = cd.nmcd.dwItemSpec;
            let st = unsafe { SendMessageW(hdr.hwndFrom, LVM_GETITEMSTATE, item, LVIS_SELECTED as LPARAM) };
            if st as u32 & LVIS_SELECTED != 0 {
                cd.clrText = 0x00FFFFFF;
                cd.clrTextBk = SEL_BG;
                cd.nmcd.uItemState &= !(CDIS_SELECTED | CDIS_FOCUS);
                Some(CDRF_NEWFONT as LRESULT)
            } else {
                cd.clrText = FG;
                cd.clrTextBk = BG;
                Some(CDRF_NEWFONT as LRESULT)
            }
        }
        _ => None,
    }
}

/// La cabecera de columnas manda su NM_CUSTOMDRAW a la lista: texto claro en oscuro.
unsafe extern "system" fn list_subclass(h: HWND, msg: UINT, w: WPARAM, l: LPARAM, _id: usize, _data: usize) -> LRESULT {
    use winapi::um::commctrl::{CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_NOTIFYITEMDRAW, DefSubclassProc, NM_CUSTOMDRAW, NMCUSTOMDRAW};
    if msg == 0x004E && DARK.load(Ordering::Relaxed) {
        let hdr = unsafe { &*(l as *const winapi::um::winuser::NMHDR) };
        if hdr.code == NM_CUSTOMDRAW && class_of(hdr.hwndFrom) == "SysHeader32" {
            let cd = unsafe { &*(l as *const NMCUSTOMDRAW) };
            match cd.dwDrawStage {
                CDDS_PREPAINT => return CDRF_NOTIFYITEMDRAW as LRESULT,
                CDDS_ITEMPREPAINT => {
                    unsafe { SetTextColor(cd.hdc, FG) };
                    return 0;
                }
                _ => {}
            }
        }
    }
    unsafe { DefSubclassProc(h, msg, w, l) }
}

#[allow(dead_code)]
fn _rgb() -> u32 {
    RGB(0, 0, 0)
}
