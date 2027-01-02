//! Sensores de hardware leves: CPU (uso/clock/temp), GPU (NVML ou contadores
//! genericos), RAM. Sem driver de kernel, sem WMI, sem administrador.

pub mod nvml;
pub mod pdh;
pub mod smbios;

use pdh::PdhQuery;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Power::{CallNtPowerInformation, PROCESSOR_POWER_INFORMATION, ProcessorInformation};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_QWORD, REG_SZ, RegCloseKey,
    RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
use windows_sys::Win32::System::SystemInformation::{
    GlobalMemoryStatusEx, MEMORYSTATUSEX, GetSystemInfo, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::GetSystemTimes;

#[derive(Clone, Debug, Default)]
pub struct Sensors {
    pub gpu_util: Option<f32>,
    pub gpu_temp: Option<f32>,
    pub gpu_clock: Option<u32>,
    pub gpu_vram_used_mb: Option<f32>,
    pub gpu_vram_total_mb: Option<f32>,
    pub gpu_power_w: Option<f32>,
    pub cpu_util: Option<f32>,
    pub cpu_temp: Option<f32>,
    pub cpu_clock: Option<u32>,
    pub ram_used_mb: f32,
    pub ram_total_mb: f32,
    pub ram_pct: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub cpu_name: String,
    pub gpu_name: String,
    pub gpu_vendor: String,
    pub gpu_vram_total_mb: Option<f32>,
    pub ram_model: String,
    pub ram_total_mb: f32,
    pub nvml_active: bool,
}

impl Info {
    pub fn ram_short(&self) -> String {
        if self.ram_model.is_empty() {
            "Memoria RAM".to_string()
        } else {
            self.ram_model.clone()
        }
    }
}

pub fn shorten_cpu(raw: &str) -> String {
    let mut s = raw.to_string();
    for pat in ["(R)", "(TM)", "(r)", "(tm)", "(tm)", "CPU ", "Processor", "processor"] {
        s = s.replace(pat, "");
    }
    if let Some(at) = s.find('@') {
        s.truncate(at);
    }
    for pat in ["AMD ", "Intel ", "Intel(R) ", "Corporation "] {
        s = s.replace(pat, "");
    }
    // Remove "12th Gen ", "13th Gen " etc.
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        if words[i].ends_with("th")
            || words[i].ends_with("st")
            || words[i].ends_with("nd")
            || words[i].ends_with("rd")
        {
            if let Some(next) = words.get(i + 1) {
                if next.eq_ignore_ascii_case("Gen") {
                    i += 2;
                    continue;
                }
            }
        }
        if words[i].eq_ignore_ascii_case("Core") {
            // mantem "Core i5"
        }
        out.push(words[i].to_string());
        i += 1;
    }
    let joined = out.join(" ");
    joined.trim().to_string()
}

pub fn shorten_gpu(raw: &str) -> String {
    let mut s = raw.to_string();
    for pat in [
        "(R)", "(TM)", "(r)", "(tm)", "NVIDIA ", "AMD ", "Intel(R) ", "Intel ", "Corporation ",
        "Advanced Micro Devices Inc. ", "Advanced Micro Devices, Inc. ",
    ] {
        s = s.replace(pat, "");
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_quotes(s: &str) -> String {
    s.trim().trim_matches('\0').trim().trim_matches('"').to_string()
}

fn reg_open(root: HKEY, subkey: &str, extra: u32) -> Option<HKEY> {
    let w = crate::win::wide(subkey);
    let mut h: HKEY = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(root, w.as_ptr(), 0, KEY_READ | extra, &mut h) };
    if rc == 0 && !h.is_null() { Some(h) } else { None }
}

fn reg_query_raw(h: HKEY, value: &str) -> Option<(u32, Vec<u8>)> {
    let w = crate::win::wide(value);
    let mut ty = 0u32;
    let mut size = 0u32;
    let rc = unsafe {
        RegQueryValueExW(h, w.as_ptr(), std::ptr::null(), &mut ty, std::ptr::null_mut(), &mut size)
    };
    if rc != 0 || size == 0 || size > 65536 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let rc = unsafe {
        RegQueryValueExW(h, w.as_ptr(), std::ptr::null(), &mut ty, buf.as_mut_ptr(), &mut size)
    };
    if rc != 0 {
        return None;
    }
    buf.truncate(size as usize);
    Some((ty, buf))
}

fn reg_sz(h: HKEY, value: &str) -> Option<String> {
    let (ty, buf) = reg_query_raw(h, value)?;
    if ty != REG_SZ && ty != 2 {
        return None;
    }
    let mut u16s: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    while u16s.last() == Some(&0) {
        u16s.pop();
    }
    Some(strip_quotes(&crate::win::from_wide(&u16s)))
}

fn reg_num(h: HKEY, value: &str) -> Option<u64> {
    let (ty, buf) = reg_query_raw(h, value)?;
    match ty {
        REG_QWORD if buf.len() >= 8 => {
            Some(u64::from_le_bytes(buf[..8].try_into().ok()?))
        }
        4 if buf.len() >= 4 => Some(u32::from_le_bytes(buf[..4].try_into().ok()?) as u64),
        _ if buf.len() >= 4 => {
            // REG_BINARY de 4 ou 8 bytes (HardwareInformation.MemorySize)
            if buf.len() >= 8 {
                Some(u64::from_le_bytes(buf[..8].try_into().ok()?))
            } else {
                Some(u32::from_le_bytes(buf[..4].try_into().ok()?) as u64)
            }
        }
        _ => None,
    }
}

fn cpu_name() -> String {
    if let Some(h) = reg_open(
        HKEY_LOCAL_MACHINE,
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        KEY_WOW64_64KEY,
    ) {
        let name = reg_sz(h, "ProcessorNameString");
        unsafe { RegCloseKey(h) };
        if let Some(n) = name {
            if !n.is_empty() {
                return shorten_cpu(&n);
            }
        }
    }
    "CPU".to_string()
}

struct GpuEntry {
    name: String,
    vendor: String,
    vram_mb: Option<f32>,
    rank: u8,
}

fn gpu_from_registry() -> Option<GpuEntry> {
    let base = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let root = reg_open(HKEY_LOCAL_MACHINE, base, KEY_WOW64_64KEY)?;
    let mut best: Option<GpuEntry> = None;
    let mut index = 0u32;
    loop {
        let mut namebuf = [0u16; 64];
        let mut namelen = namebuf.len() as u32;
        let rc = unsafe {
            RegEnumKeyExW(
                root,
                index,
                namebuf.as_mut_ptr(),
                &mut namelen,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if rc != 0 {
            break;
        }
        index += 1;
        let keyname = crate::win::from_wide(&namebuf[..namelen as usize]);
        if keyname.len() != 4 || !keyname.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let sub = format!("{}\\{}", base, keyname);
        if let Some(h) = reg_open(HKEY_LOCAL_MACHINE, &sub, KEY_WOW64_64KEY) {
            let desc = reg_sz(h, "DriverDesc").unwrap_or_default();
            let mut vram_bytes = reg_num(h, "HardwareInformation.qwMemorySize");
            if vram_bytes.is_none() || vram_bytes == Some(0) {
                vram_bytes = reg_num(h, "HardwareInformation.MemorySize");
            }
            unsafe { RegCloseKey(h) };
            let low = desc.to_ascii_lowercase();
            if desc.is_empty()
                || low.contains("basic display")
                || low.contains("virtual")
                || low.contains("remote")
                || low.contains("indirect display")
            {
                continue;
            }
            let (vendor, rank) = if low.contains("nvidia") || low.contains("geforce") || low.contains("rtx") || low.contains("gtx") || low.contains("quadro") {
                ("NVIDIA", 0u8)
            } else if low.contains("amd") || low.contains("radeon") || low.contains("firepro") {
                ("AMD", 1u8)
            } else if low.contains("arc") && low.contains("intel") {
                ("Intel", 1u8)
            } else {
                ("Intel", 2u8)
            };
            let vram_mb = vram_bytes.filter(|&b| b > 0).map(|b| (b / (1024 * 1024)) as f32);
            let entry = GpuEntry {
                name: shorten_gpu(&desc),
                vendor: vendor.to_string(),
                vram_mb,
                rank,
            };
            let better = match &best {
                None => true,
                Some(b) => {
                    entry.rank < b.rank
                        || (entry.rank == b.rank
                            && entry.vram_mb.unwrap_or(0.0) > b.vram_mb.unwrap_or(0.0))
                }
            };
            if better {
                best = Some(entry);
            }
        }
    }
    unsafe { RegCloseKey(root) };
    best
}

pub fn ram_total_mb() -> f32 {
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
        (m.ullTotalPhys / (1024 * 1024)) as f32
    } else {
        0.0
    }
}

/// Detecta as pecas do PC uma unica vez (rapido, sem WMI).
pub fn detect_info() -> Info {
    let mut info = Info::default();
    info.cpu_name = cpu_name();
    let smbios_ram = smbios::ram_info();
    info.ram_total_mb = ram_total_mb();
    info.ram_model = smbios_ram.short_with_fallback(info.ram_total_mb);
    if let Some(g) = gpu_from_registry() {
        info.gpu_name = g.name;
        info.gpu_vendor = g.vendor;
        info.gpu_vram_total_mb = g.vram_mb;
    }
    if info.gpu_name.is_empty() {
        info.gpu_name = "GPU".to_string();
        info.gpu_vendor = "Generico".to_string();
    }
    if info.gpu_vendor == "NVIDIA" {
        if let Some(n) = nvml::nvidia_name() {
            info.gpu_name = shorten_gpu(&n);
            info.nvml_active = true;
        }
    }
    info
}

struct GpuCounters {
    query: PdhQuery,
    engine: Option<pdh::Counter>,
    memory: Option<pdh::Counter>,
}

fn fallback_gpu_sample(c: &GpuCounters) -> (Option<f32>, Option<f32>) {
    let mut util = None;
    let mut vram = None;
    if let Some(engine) = &c.engine {
        let items = PdhQuery::array(engine);
        let mut sum = 0.0f32;
        let mut found = false;
        for (name, v) in items {
            if name.to_ascii_lowercase().contains("engtype_3d") {
                sum += v as f32;
                found = true;
            }
        }
        if found {
            util = Some(sum.clamp(0.0, 100.0));
        }
    }
    if let Some(mem) = &c.memory {
        let items = PdhQuery::array(mem);
        let mut best = 0.0f64;
        for (_, v) in items {
            if v > best {
                best = v;
            }
        }
        if best > 0.0 {
            vram = Some((best / (1024.0 * 1024.0)) as f32);
        }
    }
    (util, vram)
}

fn nt_cpu_clock() -> Option<u32> {
    let mut si: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    unsafe { GetSystemInfo(&mut si) };
    let n = si.dwNumberOfProcessors.max(1) as usize;
    let mut buf = vec![PROCESSOR_POWER_INFORMATION::default(); n];
    let bytes = (n * std::mem::size_of::<PROCESSOR_POWER_INFORMATION>()) as u32;
    let rc = unsafe {
        CallNtPowerInformation(
            ProcessorInformation,
            std::ptr::null(),
            0,
            buf.as_mut_ptr().cast(),
            bytes,
        )
    };
    if rc < 0 {
        return None;
    }
    let max = buf.iter().map(|p| p.CurrentMhz).max().unwrap_or(0);
    if max > 0 && max < 10000 {
        Some(max)
    } else {
        None
    }
}

fn filetime_u64(ft: &FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

fn cpu_times() -> Option<(u64, u64, u64)> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some((filetime_u64(&idle), filetime_u64(&kernel), filetime_u64(&user)))
}

/// Inicia a coleta em segundo plano (a cada 500 ms) e devolve o estado
/// compartilhado. Com o overlay oculto na bandeja nao coleta nada:
/// PDH/NVML a cada 500 ms sem ninguem olhando e peso a toa no PC.
pub fn start_collector(active: Arc<AtomicBool>) -> Arc<Mutex<Sensors>> {
    let shared = Arc::new(Mutex::new(Sensors::default()));
    let out = shared.clone();
    let _ = std::thread::Builder::new()
        .name("pcpulse-sensors".into())
        .spawn(move || collector_loop(out, active));
    shared
}

fn collector_loop(out: Arc<Mutex<Sensors>>, active: Arc<AtomicBool>) {
    let nvml = nvml::Nvml::open();
    let info_gpu_vendor = gpu_vendor_from_registry();
    let has_nvml = nvml.is_some();

    let q_clock = PdhQuery::open();
    let c_freq = q_clock.as_ref().and_then(|q| q.add(r"\Processor Information(_Total)\Processor Frequency"));
    let c_perf = q_clock.as_ref().and_then(|q| q.add(r"\Processor Information(_Total)\% Processor Performance"));
    let q_temp = PdhQuery::open();
    let c_temp_hi = q_temp.as_ref().and_then(|q| q.add(r"\Thermal Zone Information(*)\High Precision Temperature"));
    let c_temp_lo = q_temp.as_ref().and_then(|q| q.add(r"\Thermal Zone Information(*)\Temperature"));

    let gpu_pdh = if !has_nvml && info_gpu_vendor != "NVIDIA" {
        PdhQuery::open().map(|query| {
            let engine = query.add(r"\GPU Engine(*)\Utilization Percentage");
            let memory = query.add(r"\GPU Adapter Memory(*)\Dedicated Usage");
            GpuCounters { query, engine, memory }
        })
    } else {
        None
    };

    let mut prev_times = None;
    let mut primed = false;

    loop {
        if !active.load(Ordering::SeqCst) {
            // Oculto: dorme sem coletar e forca uma primeira coleta
            // limpa ao voltar, para o uso de CPU nao virar pico falso.
            primed = false;
            prev_times = None;
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        if !primed {
            // Primeira coleta para os contadores de taxa/temperatura.
            for q in [&q_clock, &q_temp].into_iter().flatten() {
                q.collect();
            }
            if let Some(g) = &gpu_pdh {
                g.query.collect();
            }
            prev_times = cpu_times();
            primed = true;
            std::thread::sleep(Duration::from_millis(250));
        }
        let start = std::time::Instant::now();
        let mut s = Sensors::default();

        // ---- RAM ----
        let mut ms: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut ms) } != 0 {
            s.ram_total_mb = (ms.ullTotalPhys / (1024 * 1024)) as f32;
            let used = ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys);
            s.ram_used_mb = (used / (1024 * 1024)) as f32;
            if ms.ullTotalPhys > 0 {
                s.ram_pct = Some((used as f64 / ms.ullTotalPhys as f64 * 100.0) as f32);
            }
        }

        // ---- CPU uso ----
        if let (Some(prev), Some(cur)) = (prev_times, cpu_times()) {
            let d_idle = cur.0.saturating_sub(prev.0);
            let d_kernel = cur.1.saturating_sub(prev.1);
            let d_user = cur.2.saturating_sub(prev.2);
            let total = d_kernel + d_user;
            if total > 0 {
                let busy = total.saturating_sub(d_idle);
                s.cpu_util = Some(((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32);
            }
            prev_times = Some(cur);
        } else {
            prev_times = cpu_times();
        }

        // ---- CPU clock ----
        let mut clock = None;
        if let Some(q) = &q_clock {
            q.collect();
            if let (Some(f), Some(p)) = (
                c_freq.as_ref().and_then(PdhQuery::value),
                c_perf.as_ref().and_then(PdhQuery::value),
            ) {
                if f > 0.0 && p > 0.0 {
                    let mhz = f * (p / 100.0);
                    if mhz > 100.0 && mhz < 10000.0 {
                        clock = Some(mhz.round() as u32);
                    }
                }
            }
        }
        if clock.is_none() {
            clock = nt_cpu_clock();
        }
        s.cpu_clock = clock;

        // ---- CPU temperatura ----
        if let Some(q) = &q_temp {
            q.collect();
            let mut temp = None;
            if let Some(c) = &c_temp_hi {
                temp = read_thermal(PdhQuery::array(c), true);
            }
            if temp.is_none() {
                if let Some(c) = &c_temp_lo {
                    temp = read_thermal(PdhQuery::array(c), false);
                }
            }
            s.cpu_temp = temp;
        }

        // ---- GPU ----
        if let Some(n) = &nvml {
            let sample = n.sample();
            s.gpu_util = sample.gpu_util;
            s.gpu_temp = sample.temp_c;
            s.gpu_clock = sample.clock_mhz;
            s.gpu_vram_used_mb = sample.vram_used_mb;
            s.gpu_vram_total_mb = sample.vram_total_mb;
            s.gpu_power_w = sample.power_w;
        } else if let Some(g) = &gpu_pdh {
            g.query.collect();
            let (util, vram) = fallback_gpu_sample(g);
            s.gpu_util = util;
            s.gpu_vram_used_mb = vram;
        }

        if let Ok(mut w) = out.lock() {
            *w = s;
        }
        let elapsed = start.elapsed();
        let sleep = Duration::from_millis(500).saturating_sub(elapsed);
        std::thread::sleep(sleep);
    }
}

fn read_thermal(items: Vec<(String, f64)>, high_precision: bool) -> Option<f32> {
    for (_, v) in items {
        if v <= 0.0 {
            continue;
        }
        let kelvin = if high_precision { v / 10.0 } else { v };
        let c = kelvin - 273.15;
        if c > -20.0 && c < 130.0 {
            return Some(c as f32);
        }
    }
    None
}

fn gpu_vendor_from_registry() -> String {
    gpu_from_registry().map(|g| g.vendor).unwrap_or_default()
}
