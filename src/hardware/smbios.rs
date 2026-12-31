//! Le a tabela SMBIOS (RSMB) para descobrir capacidade, geracao e velocidade da RAM
//! sem WMI e sem administrador.

use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;

#[derive(Clone, Debug, Default)]
pub struct RamInfo {
    pub total_mb: u64,
    pub speed_mhz: u32,
    pub generation: String,
    pub modules: u32,
}

fn capacity_label(total_mb: u64) -> Option<String> {
    if total_mb == 0 {
        return None;
    }
    if total_mb < 1024 {
        return Some(format!("{}MB", total_mb));
    }
    let gb = total_mb as f64 / 1024.0;
    if (gb - gb.round()).abs() < 0.01 {
        Some(format!("{}GB", gb.round() as u64))
    } else {
        let text = format!("{:.1}", gb);
        Some(format!("{}GB", text.trim_end_matches(".0")))
    }
}

impl RamInfo {
    /// Texto curto para o overlay, ex.: "RAM 8GB DDR5 4800".
    /// Nunca mostra codigo/modelo do pente. `fallback_mb` e o total fisico
    /// do Windows, usado so se o SMBIOS nao informar a capacidade instalada;
    /// ele vem um pouco menor por reserva do sistema, entao arredonda para
    /// cima ao GB inteiro (7,7 GB instalados viram 8GB).
    pub fn short_with_fallback(&self, fallback_mb: f32) -> String {
        let total_mb = if self.total_mb > 0 {
            self.total_mb
        } else if fallback_mb > 0.0 {
            ((fallback_mb / 1024.0).ceil() as u64) * 1024
        } else {
            0
        };
        let mut parts: Vec<String> = vec!["RAM".to_string()];
        if let Some(cap) = capacity_label(total_mb) {
            parts.push(cap);
        }
        if !self.generation.is_empty() {
            parts.push(self.generation.clone());
        }
        if self.speed_mhz > 0 {
            parts.push(self.speed_mhz.to_string());
        }
        parts.join(" ")
    }
}

fn ddr_name(code: u8) -> &'static str {
    // Codigos SMBIOS tipo 17 (Memory Type), conferidos na tabela oficial:
    // DDR=0x12, DDR2=0x13, DDR2 FB-DIMM=0x14, DDR3=0x18, DDR4=0x1A,
    // LPDDR=0x1B..0x1F, DDR5=0x22, LPDDR5=0x23.
    match code {
        0x12 => "DDR",
        0x13 | 0x14 => "DDR2",
        0x18 => "DDR3",
        0x1A => "DDR4",
        0x1B => "LPDDR",
        0x1C => "LPDDR2",
        0x1D => "LPDDR3",
        0x1E => "LPDDR4",
        0x1F => "LPDDR4X",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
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

        if stype == 17 && slen >= 0x15 {
            // SMBIOS tipo 17, campo Size (0x0C): 0 = desconhecido/sem pente,
            // 0x7FFF = usar Extended Size (0x1C, em MB), bit 15 ligado =
            // valor em KB, senao valor em MB.
            let size = u16::from_le_bytes([raw[0x0C], raw[0x0D]]);
            let size_mb = if size == 0x7FFF {
                if slen >= 0x20 {
                    let ext = u32::from_le_bytes([raw[0x1C], raw[0x1D], raw[0x1E], raw[0x1F]]);
                    (ext & 0x7FFF_FFFF) as u64
                } else {
                    0
                }
            } else if size == 0 {
                0
            } else if size & 0x8000 != 0 {
                ((size & 0x7FFF) as u64) / 1024
            } else {
                size as u64
            };
            if size_mb > 0 {
                info.modules += 1;
                info.total_mb += size_mb;
                let mut speed = u16::from_le_bytes([raw[0x15], raw[0x16]]) as u32;
                if slen >= 0x22 {
                    let cfg = u16::from_le_bytes([raw[0x20], raw[0x21]]) as u32;
                    if cfg > 0 && cfg < 20000 {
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
            }
        }
        off = strings_end;
        if off >= data.len() {
            break;
        }
    }
    info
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_curta_sem_codigo() {
        let info = RamInfo { total_mb: 8192, speed_mhz: 4800, generation: "DDR5".into(), modules: 1 };
        assert_eq!(info.short_with_fallback(0.0), "RAM 8GB DDR5 4800");
    }

    #[test]
    fn ram_dois_pentes_soma() {
        let info = RamInfo { total_mb: 16384, speed_mhz: 3200, generation: "DDR4".into(), modules: 2 };
        assert_eq!(info.short_with_fallback(0.0), "RAM 16GB DDR4 3200");
    }

    #[test]
    fn ram_fallback_windows_arredonda() {
        let info = RamInfo { total_mb: 0, speed_mhz: 4800, generation: "DDR5".into(), modules: 0 };
        assert_eq!(info.short_with_fallback(7880.0), "RAM 8GB DDR5 4800");
    }

    #[test]
    fn ram_geracoes() {
        assert_eq!(ddr_name(0x12), "DDR");
        assert_eq!(ddr_name(0x13), "DDR2");
        assert_eq!(ddr_name(0x18), "DDR3");
        assert_eq!(ddr_name(0x1A), "DDR4");
        assert_eq!(ddr_name(0x22), "DDR5");
    }
}
