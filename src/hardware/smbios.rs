//! Le a tabela SMBIOS (RSMB) para descobrir modelo, geracao e velocidade da RAM
//! sem WMI e sem administrador.

use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;

#[derive(Clone, Debug, Default)]
pub struct RamInfo {
    pub model: String,
    pub speed_mhz: u32,
    pub generation: String,
    pub modules: u32,
}

impl RamInfo {
    /// Texto curto para o overlay, ex.: "CT8G48C40S5.M4A1 DDR5-4800".
    pub fn short(&self) -> String {
        let mut s = String::new();
        if !self.model.is_empty() {
            s.push_str(&self.model);
        }
        if !self.generation.is_empty() || self.speed_mhz > 0 {
            if !s.is_empty() {
                s.push(' ');
            }
            let kind = if !self.generation.is_empty() {
                self.generation.clone()
            } else {
                "DDR".to_string()
            };
            if self.speed_mhz > 0 {
                s.push_str(&format!("{}-{}", kind, self.speed_mhz));
            } else {
                s.push_str(&kind);
            }
        }
        if s.is_empty() {
            "Memoria RAM".to_string()
        } else {
            s
        }
    }
}

fn ddr_name(code: u8) -> &'static str {
    match code {
        0x14 => "DDR",
        0x15 => "DDR2",
        0x18 => "DDR3",
        0x1A => "DDR4",
        0x1E => "LPDDR4",
        0x1F => "LPDDR4X",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        0x24 => "LPDDR5X",
        _ => "",
    }
}

pub fn ram_info() -> RamInfo {
    let mut info = RamInfo::default();
    let Some(table) = firmware_table() else {
        return info;
    };
    if table.len() < 8 {
        return info;
    }
    let table_len = u32::from_le_bytes([table[4], table[5], table[6], table[7]]) as usize;
    let data = &table[8..table.len().min(8 + table_len)];
    let mut off = 0usize;
    let mut seen: Vec<String> = Vec::new();
    while off + 4 <= data.len() {
        let stype = data[off];
        let slen = data[off + 1] as usize;
        if slen < 4 || off + slen > data.len() {
            break;
        }
        // Acha o fim da area de strings (dois NULs seguidos).
        let mut p = off + slen;
        while p + 1 < data.len() && !(data[p] == 0 && data[p + 1] == 0) {
            p += 1;
        }
        let strings_end = (p + 2).min(data.len());
        let raw = &data[off..off + slen];
        let strings = &data[off + slen..strings_end];

        if stype == 17 && slen >= 0x15 {
            let size = u16::from_le_bytes([raw[0x0C], raw[0x0D]]);
            let size_mb = if size == 0xFFFF || size == 0 {
                if slen >= 0x20 {
                    let ext = u32::from_le_bytes([raw[0x1C], raw[0x1D], raw[0x1E], raw[0x1F]]);
                    if ext == 0 { 0 } else { (ext & 0x7FFF_FFFF) as u64 }
                } else {
                    0
                }
            } else {
                size as u64
            };
            if size_mb > 0 {
                info.modules += 1;
                let mut speed = u16::from_le_bytes([raw[0x15], raw[0x16]]) as u32;
                if slen >= 0x22 {
                    let cfg = u16::from_le_bytes([raw[0x20], raw[0x21]]) as u32;
                    if cfg > 0 {
                        speed = cfg;
                    }
                }
                if speed > 0 && speed < 20000 {
                    info.speed_mhz = info.speed_mhz.max(speed);
                }
                let mem_type = ddr_name(raw[0x12]);
                if !mem_type.is_empty() && info.generation.is_empty() {
                    info.generation = mem_type.to_string();
                }
                let part_idx = if slen > 0x1A { raw[0x1A] } else { 0 };
                let man_idx = if slen > 0x17 { raw[0x17] } else { 0 };
                let part = get_string(strings, part_idx);
                let man = get_string(strings, man_idx);
                let model = if plausible(&part) {
                    part
                } else if plausible(&man) {
                    man
                } else {
                    String::new()
                };
                if !model.is_empty() && !seen.contains(&model) {
                    seen.push(model);
                }
            }
        }
        off = strings_end;
        if off >= data.len() {
            break;
        }
    }
    info.model = seen.join(" + ");
    info
}

fn plausible(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let low = t.to_ascii_lowercase();
    !(low.contains("not specified")
        || low.contains("unknown")
        || low.contains("no dimm")
        || low.contains("empty")
        || low.contains("to be filled")
        || low.contains("undefined")
        || low.contains("manufacturer")
        || low.contains("part number")
        || low == "none")
}

fn get_string(strings: &[u8], index: u8) -> String {
    if index == 0 {
        return String::new();
    }
    let mut cur = 0u8;
    let mut start = 0usize;
    let mut i = 0usize;
    while i <= strings.len() {
        if i == strings.len() || strings[i] == 0 {
            cur += 1;
            if cur == index {
                return String::from_utf8_lossy(&strings[start..i]).trim().to_string();
            }
            start = i + 1;
            if i == strings.len() {
                break;
            }
        }
        i += 1;
    }
    String::new()
}

fn firmware_table() -> Option<Vec<u8>> {
    // 'RSMB' = Raw SMBIOS
    let provider: u32 = 0x5253_4D42;
    let size = unsafe { GetSystemFirmwareTable(provider, 0, std::ptr::null_mut(), 0) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let got = unsafe { GetSystemFirmwareTable(provider, 0, buf.as_mut_ptr(), size) };
    if got == 0 {
        return None;
    }
    buf.truncate(got as usize);
    Some(buf)
}
