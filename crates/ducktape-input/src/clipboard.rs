use ducktape_crypto::sha256_hash;
use ducktape_protocol::ControlMsg;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    MSG, PostMessageW, RegisterClassW, TranslateMessage, WM_APP, WM_CLIPBOARDUPDATE, WM_DESTROY,
    WNDCLASSW,
};
use windows::core::PCWSTR;

const WM_APPLY_CLIPBOARD: u32 = WM_APP + 50;
const WM_QUIT_CLIPBOARD: u32 = WM_APP + 51;
const MAX_DIB_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub enum ClipboardOutgoing {
    Text { seq: u64, text: String },
    ImageLz4 { seq: u64, raw_len: u32, lz4_dib: Vec<u8> },
}

struct ClipContext {
    tx_out: Sender<ClipboardOutgoing>,
    last_hash: [u8; 32],
    last_seq: u32,
}

pub struct ClipboardHandle {
    hwnd: HWND,
}

unsafe impl Send for ClipboardHandle {}
unsafe impl Sync for ClipboardHandle {}

impl ClipboardHandle {
    pub fn apply_remote(&self, msg: ControlMsg, pending_box: &Arc<Mutex<Option<ControlMsg>>>) {
        if let Ok(mut guard) = pending_box.lock() {
            *guard = Some(msg);
        }
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_APPLY_CLIPBOARD, WPARAM(0), LPARAM(0));
        }
    }

    pub fn stop(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_QUIT_CLIPBOARD, WPARAM(0), LPARAM(0));
        }
    }
}

fn open_clipboard_retry(hwnd: HWND) -> bool {
    for _ in 0..5 {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    false
}

fn read_clipboard(hwnd: HWND) -> Option<( [u8; 32], ClipboardOutgoing )> {
    if !open_clipboard_retry(hwnd) {
        return None;
    }
    let seq = unsafe { GetClipboardSequenceNumber() } as u64;
    let out = unsafe {
        let h_text = GetClipboardData(CF_UNICODETEXT.0 as u32).ok();
        if let Some(h) = h_text {
            let hg = HGLOBAL(h.0);
            let ptr = GlobalLock(hg) as *const u16;
            if !ptr.is_null() {
                let max_u16 = GlobalSize(hg) / 2;
                let mut len = 0usize;
                while len < max_u16 && *ptr.add(len) != 0 {
                    len += 1;
                }
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                let _ = GlobalUnlock(hg);
                let _ = CloseClipboard();
                let hash = sha256_hash(text.as_bytes());
                return Some((hash, ClipboardOutgoing::Text { seq, text }));
            }
        }
        if let Ok(h) = GetClipboardData(CF_DIB.0 as u32) {
            let hg = HGLOBAL(h.0);
            let sz = GlobalSize(hg);
            if sz > 0 && sz <= MAX_DIB_BYTES {
                let ptr = GlobalLock(hg) as *const u8;
                if !ptr.is_null() {
                    let raw = std::slice::from_raw_parts(ptr, sz).to_vec();
                    let _ = GlobalUnlock(hg);
                    let _ = CloseClipboard();
                    let hash = sha256_hash(&raw);
                    let lz4_dib = lz4_flex::compress_prepend_size(&raw);
                    return Some((
                        hash,
                        ClipboardOutgoing::ImageLz4 {
                            seq,
                            raw_len: raw.len() as u32,
                            lz4_dib,
                        },
                    ));
                }
            }
        }
        let _ = CloseClipboard();
        None
    };
    out
}

fn write_clipboard(hwnd: HWND, msg: &ControlMsg) -> Option<[u8; 32]> {
    if !open_clipboard_retry(hwnd) {
        return None;
    }
    unsafe {
        if EmptyClipboard().is_err() {
            let _ = CloseClipboard();
            return None;
        }
        match msg {
            ControlMsg::ClipboardText { text, .. } => {
                let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes_len = utf16.len() * 2;
                if let Ok(hg) = GlobalAlloc(GMEM_MOVEABLE, bytes_len) {
                    let dst = GlobalLock(hg) as *mut u16;
                    if !dst.is_null() {
                        std::ptr::copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
                        let _ = GlobalUnlock(hg);
                        let _ = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hg.0)));
                    }
                }
                let _ = CloseClipboard();
                Some(sha256_hash(text.as_bytes()))
            }
            ControlMsg::ClipboardImageLz4 {
                raw_len, lz4_dib, ..
            } => {
                if (*raw_len as usize) <= MAX_DIB_BYTES
                    && let Ok(raw) = lz4_flex::decompress_size_prepended(lz4_dib)
                {
                    if let Ok(hg) = GlobalAlloc(GMEM_MOVEABLE, raw.len()) {
                        let dst = GlobalLock(hg) as *mut u8;
                        if !dst.is_null() {
                            std::ptr::copy_nonoverlapping(raw.as_ptr(), dst, raw.len());
                            let _ = GlobalUnlock(hg);
                            let _ = SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hg.0)));
                        }
                    }
                    let _ = CloseClipboard();
                    return Some(sha256_hash(&raw));
                }
                let _ = CloseClipboard();
                None
            }
            _ => {
                let _ = CloseClipboard();
                None
            }
        }
    }
}

pub fn spawn_clipboard_thread(
    tx_out: Sender<ClipboardOutgoing>,
) -> (ClipboardHandle, Arc<Mutex<Option<ControlMsg>>>, std::thread::JoinHandle<()>) {
    let pending_apply: Arc<Mutex<Option<ControlMsg>>> = Arc::new(Mutex::new(None));
    let pending_clone = Arc::clone(&pending_apply);
    let (tx_ready, rx_ready) = std::sync::mpsc::channel();

    let handle = std::thread::Builder::new()
        .name("ducktape-clip".into())
        .spawn(move || {
            let class_name: Vec<u16> = "DuckTapeClipWnd\0".encode_utf16().collect();
            let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
            let wc = WNDCLASSW {
                lpfnWndProc: Some(clip_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            unsafe {
                RegisterClassW(&wc);
            }

            let ctx = Box::new(ClipContext {
                tx_out,
                last_hash: [0u8; 32],
                last_seq: unsafe { GetClipboardSequenceNumber() },
            });
            let ctx_ptr = Box::into_raw(ctx);

            let hwnd = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR::null(),
                    Default::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(hinst.into()),
                    Some(ctx_ptr.cast()),
                )
                .unwrap_or_default()
            };
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    ctx_ptr as isize,
                );
                let _ = windows::Win32::UI::WindowsAndMessaging::SetPropW(
                    hwnd,
                    PCWSTR("DT_CLIP_PENDING\0".encode_utf16().collect::<Vec<u16>>().as_ptr()),
                    Some(HANDLE(Arc::into_raw(pending_clone) as *mut _)),
                );
                let _ = AddClipboardFormatListener(hwnd);
            }
            let _ = tx_ready.send(ClipboardHandle { hwnd });

            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = RemoveClipboardFormatListener(hwnd);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(ctx_ptr));
            }
        })
        .expect("spawn clipboard thread");

    let ch = rx_ready.recv().expect("clipboard hwnd ready");
    (ch, pending_apply, handle)
}

unsafe extern "system" fn clip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ctx_ptr = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
        ) as *mut ClipContext
    };
    match msg {
        WM_CLIPBOARDUPDATE if !ctx_ptr.is_null() => {
            let ctx = unsafe { &mut *ctx_ptr };
            let seq = unsafe { GetClipboardSequenceNumber() };
            if seq != ctx.last_seq {
                ctx.last_seq = seq;
                if let Some((hash, out)) = read_clipboard(hwnd)
                    && hash != ctx.last_hash
                {
                    ctx.last_hash = hash;
                    let _ = ctx.tx_out.send(out);
                }
            }
            LRESULT(0)
        }
        WM_APPLY_CLIPBOARD if !ctx_ptr.is_null() => {
            let ctx = unsafe { &mut *ctx_ptr };
            let prop_name: Vec<u16> = "DT_CLIP_PENDING\0".encode_utf16().collect();
            let raw = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetPropW(
                    hwnd,
                    PCWSTR(prop_name.as_ptr()),
                )
            };
            if !raw.0.is_null() {
                let pending = unsafe { &*(raw.0 as *const Mutex<Option<ControlMsg>>) };
                if let Ok(mut guard) = pending.lock()
                    && let Some(cmsg) = guard.take()
                    && let Some(hash) = write_clipboard(hwnd, &cmsg)
                {
                    ctx.last_hash = hash;
                    ctx.last_seq = unsafe { GetClipboardSequenceNumber() };
                }
            }
            LRESULT(0)
        }
        WM_QUIT_CLIPBOARD => {
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
