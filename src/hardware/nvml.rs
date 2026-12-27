//! Acesso direto a NVIDIA NVML (nvml.dll, instalada com o driver NVIDIA).
//! Nao abre processo do jogo, nao injeta nada; so le sensores da placa.

use std::ffi::c_void;
use std::sync::OnceLock;

type NvmlDevice = *mut c_void;

#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

struct Api {
    shutdown: unsafe extern "system" fn() -> i32,
    get_count: unsafe extern "system" fn(*mut u32) -> i32,
    get_handle: unsafe extern "system" fn(u32, *mut NvmlDevice) -> i32,
    get_name: unsafe extern "system" fn(NvmlDevice, *mut u8, u32) -> i32,
    get_util: unsafe extern "system" fn(NvmlDevice, *mut NvmlUtilization) -> i32,
    get_temp: unsafe extern "system" fn(NvmlDevice, i32, *mut u32) -> i32,
    get_clock: unsafe extern "system" fn(NvmlDevice, i32, *mut u32) -> i32,
    get_memory: unsafe extern "system" fn(NvmlDevice, *mut NvmlMemory) -> i32,
    get_power: unsafe extern "system" fn(NvmlDevice, *mut u32) -> i32,
}

pub struct Nvml {
    api: Api,
    handle: NvmlDevice,
}

#[derive(Clone, Debug, Default)]
pub struct NvmlSample {
    pub gpu_util: Option<f32>,
    pub mem_util: Option<f32>,
    pub temp_c: Option<f32>,
    pub clock_mhz: Option<u32>,
    pub mem_clock_mhz: Option<u32>,
    pub vram_used_mb: Option<f32>,
    pub vram_total_mb: Option<f32>,
    pub power_w: Option<f32>,
}

impl Nvml {
    fn load() -> Option<Api> {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let name = crate::win::wide("nvml.dll");
        let mut module = unsafe { LoadLibraryW(name.as_ptr()) };
        if module.is_null() {
            let alt = crate::win::wide(r"C:\Windows\System32\nvml.dll");
            module = unsafe { LoadLibraryW(alt.as_ptr()) };
        }
        if module.is_null() {
            return None;
        }
        unsafe fn sym(module: *mut c_void, names: &[&str]) -> Option<*const ()> {
            for n in names {
                // GetProcAddress usa nome ANSI (LPCSTR), nao UTF-16.
                let c = format!("{}\0", n);
                let p = unsafe { GetProcAddress(module, c.as_ptr()) };
                if let Some(p) = p {
                    return Some(p as *const ());
                }
            }
            None
        }
        macro_rules! load {
            ($names:expr, $ty:ty) => {{
                let ptr = unsafe { sym(module, $names) }?;
                unsafe { std::mem::transmute::<*const (), $ty>(ptr) }
            }};
        }
        let init = load!(&["nvmlInit_v2", "nvmlInit"], unsafe extern "system" fn() -> i32);
        if unsafe { init() } != 0 {
            return None;
        }
        let api = Api {
            shutdown: load!(&["nvmlShutdown"], unsafe extern "system" fn() -> i32),
            get_count: load!(&["nvmlDeviceGetCount_v2", "nvmlDeviceGetCount"], unsafe extern "system" fn(*mut u32) -> i32),
            get_handle: load!(&["nvmlDeviceGetHandleByIndex_v2", "nvmlDeviceGetHandleByIndex"], unsafe extern "system" fn(u32, *mut NvmlDevice) -> i32),
            get_name: load!(&["nvmlDeviceGetName"], unsafe extern "system" fn(NvmlDevice, *mut u8, u32) -> i32),
            get_util: load!(&["nvmlDeviceGetUtilizationRates"], unsafe extern "system" fn(NvmlDevice, *mut NvmlUtilization) -> i32),
            get_temp: load!(&["nvmlDeviceGetTemperature"], unsafe extern "system" fn(NvmlDevice, i32, *mut u32) -> i32),
            get_clock: load!(&["nvmlDeviceGetClockInfo"], unsafe extern "system" fn(NvmlDevice, i32, *mut u32) -> i32),
            get_memory: load!(&["nvmlDeviceGetMemoryInfo"], unsafe extern "system" fn(NvmlDevice, *mut NvmlMemory) -> i32),
            get_power: load!(&["nvmlDeviceGetPowerUsage"], unsafe extern "system" fn(NvmlDevice, *mut u32) -> i32),
        };
        Some(api)
    }

    pub fn open() -> Option<Self> {
        let api = Self::load()?;
        let mut count = 0u32;
        if unsafe { (api.get_count)(&mut count) } != 0 || count == 0 {
            unsafe { (api.shutdown)() };
            return None;
        }
        let mut handle: NvmlDevice = std::ptr::null_mut();
        if unsafe { (api.get_handle)(0, &mut handle) } != 0 || handle.is_null() {
            unsafe { (api.shutdown)() };
            return None;
        }
        Some(Self { api, handle })
    }

    pub fn name(&self) -> Option<String> {
        let mut buf = [0u8; 96];
        let rc = unsafe { (self.api.get_name)(self.handle, buf.as_mut_ptr(), buf.len() as u32) };
        if rc != 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[..end]).trim().to_string())
    }

    pub fn sample(&self) -> NvmlSample {
        let mut s = NvmlSample::default();
        unsafe {
            let mut u = NvmlUtilization { gpu: 0, memory: 0 };
            if (self.api.get_util)(self.handle, &mut u) == 0 {
                s.gpu_util = Some(u.gpu as f32);
                s.mem_util = Some(u.memory as f32);
            }
            let mut t = 0u32;
            if (self.api.get_temp)(self.handle, 0, &mut t) == 0 && t < 150 {
                s.temp_c = Some(t as f32);
            }
            let mut c = 0u32;
            if (self.api.get_clock)(self.handle, 0, &mut c) == 0 && c > 0 {
                s.clock_mhz = Some(c);
            }
            let mut mc = 0u32;
            if (self.api.get_clock)(self.handle, 2, &mut mc) == 0 && mc > 0 {
                s.mem_clock_mhz = Some(mc);
            }
            let mut m = NvmlMemory { total: 0, free: 0, used: 0 };
            if (self.api.get_memory)(self.handle, &mut m) == 0 && m.total > 0 {
                s.vram_used_mb = Some((m.used / (1024 * 1024)) as f32);
                s.vram_total_mb = Some((m.total / (1024 * 1024)) as f32);
            }
            let mut p = 0u32;
            if (self.api.get_power)(self.handle, &mut p) == 0 && p > 0 {
                s.power_w = Some(p as f32 / 1000.0);
            }
        }
        s
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            (self.api.shutdown)();
        }
    }
}

// O handle NVML e usado so pela thread de sensores; o compilador precisa saber que pode ir para la.
unsafe impl Send for Nvml {}

static NVML_NAME: OnceLock<Option<String>> = OnceLock::new();

/// Nome da GPU NVIDIA via NVML (se disponivel), sem abrir o driver de video.
pub fn nvidia_name() -> Option<String> {
    NVML_NAME
        .get_or_init(|| Nvml::open().and_then(|n| n.name()))
        .clone()
}
