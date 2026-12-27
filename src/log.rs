//! Log discreto: grava SO erros, com teto de 512 KB, sem dados pessoais.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

static LOCK: Mutex<()> = Mutex::new(());

fn log_path(machine: bool) -> PathBuf {
    let dir = if machine {
        crate::win::machine_data_dir()
    } else {
        crate::win::data_dir()
    };
    dir.join("log.txt")
}

fn stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Data/hora local simplificada via GetLocalTime.
    let mut st = unsafe { std::mem::zeroed::<windows_sys::Win32::Foundation::SYSTEMTIME>() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st) };
    let _ = secs;
    format!(
        "{:02}/{:02} {:02}:{:02}:{:02}",
        st.wDay, st.wMonth, st.wHour, st.wMinute, st.wSecond
    )
}

/// Grava uma linha de erro. Nunca entra em panic se o disco falhar.
pub fn error(where_: &str, detail: impl AsRef<str>) {
    error_in(where_, detail, false);
}

/// Log do servico em %ProgramData%\PCPulse.
pub fn error_machine(where_: &str, detail: impl AsRef<str>) {
    error_in(where_, detail, true);
}

fn error_in(where_: &str, detail: impl AsRef<str>, machine: bool) {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = log_path(machine);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    // Rotacao simples: se passar de 512 KB, mantem so os ultimos 200 KB.
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > 512 * 1024 {
            if let Ok(bytes) = fs::read(&path) {
                let start = bytes.len().saturating_sub(200 * 1024);
                let keep = String::from_utf8_lossy(&bytes[start..]).into_owned();
                let _ = fs::write(&path, keep);
            }
        }
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let msg = format!("[{}] {} -> {}\r\n", stamp(), where_, detail.as_ref());
        let _ = f.write_all(msg.as_bytes());
    }
}

/// Le o log para o botao "Ver log" / diagnostico (vazio se nao existir).
pub fn read(machine: bool) -> String {
    fs::read_to_string(log_path(machine)).unwrap_or_default()
}
