//! Consulta leve de contadores de desempenho do Windows (PDH), sem WMI/PowerShell.
//! Usa nomes em ingles (PdhAddEnglishCounterW) para funcionar em Windows pt-BR.

use std::ffi::c_void;
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhOpenQueryW,
};

const PDH_FMT_DOUBLE_NOCAP: u32 = 512 | 0x8000;
const PDH_MORE_DATA: u32 = 0x800007D2;

pub struct PdhQuery {
    query: PDH_HQUERY,
}

pub struct Counter {
    handle: PDH_HCOUNTER,
}

impl PdhQuery {
    pub fn open() -> Option<Self> {
        let mut q: PDH_HQUERY = std::ptr::null_mut();
        let rc = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut q) };
        if rc == 0 && !q.is_null() {
            Some(Self { query: q })
        } else {
            None
        }
    }

    pub fn add(&self, path: &str) -> Option<Counter> {
        let wide = crate::win::wide(path);
        let mut h: PDH_HCOUNTER = std::ptr::null_mut();
        let rc = unsafe { PdhAddEnglishCounterW(self.query, wide.as_ptr(), 0, &mut h) };
        if rc == 0 && !h.is_null() {
            Some(Counter { handle: h })
        } else {
            None
        }
    }

    pub fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }

    pub fn value(counter: &Counter) -> Option<f64> {
        let mut val: windows_sys::Win32::System::Performance::PDH_FMT_COUNTERVALUE =
            unsafe { std::mem::zeroed() };
        let mut ty = 0u32;
        let rc = unsafe {
            PdhGetFormattedCounterValue(counter.handle, PDH_FMT_DOUBLE_NOCAP, &mut ty, &mut val)
        };
        if rc != 0 {
            return None;
        }
        if val.CStatus != 0 && val.CStatus != 1 {
            return None;
        }
        let v = unsafe { val.Anonymous.doubleValue };
        if v.is_finite() { Some(v) } else { None }
    }

    /// Le um contador com varias instancias (curinga *).
    pub fn array(counter: &Counter) -> Vec<(String, f64)> {
        let mut out = Vec::new();
        let mut size = 0u32;
        let mut count = 0u32;
        let rc = unsafe {
            PdhGetFormattedCounterArrayW(
                counter.handle,
                PDH_FMT_DOUBLE_NOCAP,
                &mut size,
                &mut count,
                std::ptr::null_mut(),
            )
        };
        if rc != PDH_MORE_DATA || size == 0 || count == 0 {
            return out;
        }
        // Buffer alinhado a 8 bytes.
        let mut buf: Vec<u64> = vec![0; (size as usize).div_ceil(8)];
        let rc = unsafe {
            PdhGetFormattedCounterArrayW(
                counter.handle,
                PDH_FMT_DOUBLE_NOCAP,
                &mut size,
                &mut count,
                buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
            )
        };
        if rc != 0 {
            return out;
        }
        let items = buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W;
        for i in 0..count as usize {
            let item = unsafe { &*items.add(i) };
            if item.FmtValue.CStatus != 0 && item.FmtValue.CStatus != 1 {
                continue;
            }
            let v = unsafe { item.FmtValue.Anonymous.doubleValue };
            if !v.is_finite() {
                continue;
            }
            let name = unsafe { pwstr_to_string(item.szName) };
            out.push((name, v));
        }
        out
    }
}

impl Drop for PdhQuery {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

unsafe fn pwstr_to_string(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while unsafe { *p.add(len) } != 0 && len < 512 {
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(p, len) };
    String::from_utf16_lossy(slice)
}

#[allow(dead_code)]
fn _assert_send(_: *mut c_void) {}
