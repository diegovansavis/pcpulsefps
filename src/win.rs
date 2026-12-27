//! Pequenos utilitarios Win32 usados pelos dois executaveis.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

/// Converte texto Rust em sequencia UTF-16 terminada em zero.
pub fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Converte texto Rust em UTF-16 sem o terminador (para buffers de tamanho fixo).
pub fn wide_no_nul(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().collect()
}

/// Le um buffer UTF-16 terminado em zero.
pub fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Caminho da pasta de dados do usuario: %LOCALAPPDATA%\PCPulse
pub fn data_dir() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("PCPulse")
}

/// Caminho da pasta de dados da maquina (servico): %ProgramData%\PCPulse
pub fn machine_data_dir() -> std::path::PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData"));
    base.join("PCPulse")
}

/// Pasta onde o executavel atual esta instalado.
pub fn exe_dir() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// Nome do executavel atual (ex.: PCPulse.exe).
pub fn exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// Ultimo erro do Windows como texto legivel.
pub fn last_error() -> String {
    let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    format!("erro Win32 {code}: {}", std::io::Error::from_raw_os_error(code as i32))
}
