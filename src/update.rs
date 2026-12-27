//! Atualizacao automatica silenciosa via releases do GitHub (WinHTTP + SHA-256).

use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Duration;
use windows_sys::Win32::Networking::WinHttp::*;

pub const REPO: &str = "diegovansavis/pcpulsefps";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const API_URL: &str = "https://api.github.com/repos/diegovansavis/pcpulsefps/releases/latest";

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    crate::win::wide(s)
}

fn parse_https(url: &str) -> Result<(String, String), String> {
    let rest = url.strip_prefix("https://").ok_or("URL sem https")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty() {
        return Err("URL sem host".into());
    }
    Ok((host.to_string(), path.to_string()))
}

fn get_bytes(url: &str, headers: Option<&str>, max_len: usize) -> Result<Vec<u8>, String> {
    unsafe {
        let (host, path) = parse_https(url)?;
        let session = Handle(WinHttpOpen(wide("PCPulseFPS").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0));
        if session.0.is_null() {
            return Err(format!("WinHttpOpen: {}", crate::win::last_error()));
        }
        for (opt, ms) in [(WINHTTP_OPTION_CONNECT_TIMEOUT, 8000u32), (WINHTTP_OPTION_RECEIVE_TIMEOUT, 15000)] {
            let _ = WinHttpSetOption(session.0, opt, (&ms as *const u32).cast(), 4);
        }
        let connect = Handle(WinHttpConnect(session.0, wide(&host).as_ptr(), 443u16, 0));
        if connect.0.is_null() {
            return Err("WinHttpConnect falhou".into());
        }
        let req = Handle(WinHttpOpenRequest(
            connect.0,
            wide("GET").as_ptr(),
            wide(&path).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE | WINHTTP_FLAG_REFRESH,
        ));
        if req.0.is_null() {
            return Err("WinHttpOpenRequest falhou".into());
        }
        let hdr = headers.map(wide);
        if WinHttpSendRequest(
            req.0,
            hdr.as_ref().map(|h| h.as_ptr()).unwrap_or(std::ptr::null()),
            if hdr.is_some() { u32::MAX } else { 0 },
            std::ptr::null(),
            0,
            0,
            0,
        ) == 0
        {
            return Err(format!("WinHttpSendRequest: {}", crate::win::last_error()));
        }
        if WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0 {
            return Err(format!("WinHttpReceiveResponse: {}", crate::win::last_error()));
        }
        let mut status: u32 = 0;
        let mut slen = 4u32;
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status as *mut u32).cast(),
            &mut slen,
            std::ptr::null_mut(),
        );
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 16384];
        loop {
            let mut n = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                return Err("WinHttpReadData falhou".into());
            }
            if n == 0 {
                break;
            }
            if out.len() + n as usize > max_len {
                return Err("resposta grande demais".into());
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        Ok(out)
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub asset_name: String,
    pub asset_url: String,
    pub digest_hex: Option<String>,
    pub notes: String,
}

fn parse_version(v: &str) -> Vec<u32> {
    v.trim_start_matches(['v', 'V'])
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| p.parse::<u32>().unwrap_or(0))
        .collect()
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    let a = parse_version(latest);
    let b = parse_version(current);
    for i in 0..a.len().max(b.len()) {
        let av = *a.get(i).unwrap_or(&0);
        let bv = *b.get(i).unwrap_or(&0);
        if av != bv {
            return av > bv;
        }
    }
    false
}

fn extract_sha256(notes: &str) -> Option<String> {
    for tag in ["SHA256:", "sha256:", "Sha256:"] {
        if let Some(i) = notes.find(tag) {
            let hex: String = notes[i + tag.len()..]
                .chars()
                .skip_while(|c| c.is_whitespace())
                .take_while(|c| c.is_ascii_hexdigit())
                .collect();
            if hex.len() == 64 {
                return Some(hex.to_ascii_lowercase());
            }
        }
    }
    None
}

/// Consulta a ultima release; devolve Some apenas se for mais nova que a atual.
pub fn check_latest() -> Result<Option<Release>, String> {
    let raw = match get_bytes(API_URL, Some("User-Agent: PCPulseFPS\r\nAccept: application/vnd.github+json\r\n"), 1024 * 1024) {
        Ok(r) => r,
        Err(e) if e == "HTTP 404" => return Ok(None), // repo sem release ainda — não é erro
        Err(e) => return Err(e),
    };
    let json: serde_json::Value = serde_json::from_slice(&raw).map_err(|e| format!("JSON release invalido: {e}"))?;
    let tag = json["tag_name"].as_str().unwrap_or("").to_string();
    let notes = json["body"].as_str().unwrap_or("").to_string();
    let version = parse_version(&tag).iter().map(|n| n.to_string()).collect::<Vec<_>>().join(".");
    if version.is_empty() || !is_newer(&version, CURRENT) {
        return Ok(None);
    }
    let asset_name = format!("PCPulse-Setup-{version}.exe");
    let assets = json["assets"].as_array().cloned().unwrap_or_default();
    let asset = assets
        .iter()
        .find(|a| a["name"].as_str().map(|n| n.eq_ignore_ascii_case(&asset_name)).unwrap_or(false))
        .or_else(|| assets.iter().find(|a| a["name"].as_str().map(|n| n.starts_with("PCPulse-Setup-") && n.ends_with(".exe")).unwrap_or(false)));
    let Some(asset) = asset else {
        return Ok(None);
    };
    let name = asset["name"].as_str().unwrap_or(&asset_name).to_string();
    let url = asset["browser_download_url"].as_str().unwrap_or("").to_string();
    if url.is_empty() {
        return Ok(None);
    }
    let mut digest_hex = None;
    if let Some(d) = asset["digest"].as_str() {
        if let Some(hex) = d.strip_prefix("sha256:") {
            if hex.len() == 64 {
                digest_hex = Some(hex.to_ascii_lowercase());
            }
        }
    }
    if digest_hex.is_none() {
        digest_hex = extract_sha256(&notes);
    }
    Ok(Some(Release { version, asset_name: name, asset_url: url, digest_hex, notes }))
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut f = File::open(path).map_err(|e| format!("abrir {}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = std::io::Read::read(&mut f, &mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Baixa o instalador da release e confere o SHA-256 publicado no GitHub.
pub fn download_verified(rel: &Release, dest: &Path) -> Result<(), String> {
    let want = rel.digest_hex.as_deref().ok_or("release sem SHA256 para conferir")?;
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = dest.with_extension("part");
    unsafe {
        let (host, path) = parse_https(&rel.asset_url)?;
        let session = Handle(WinHttpOpen(wide("PCPulseFPS").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0));
        if session.0.is_null() {
            return Err("WinHttpOpen falhou".into());
        }
        let mut redir: u32 = 2; // sempre seguir redirecionamentos https
        let _ = WinHttpSetOption(session.0, WINHTTP_OPTION_REDIRECT_POLICY, (&mut redir as *mut u32).cast(), 4);
        let _ = WinHttpSetOption(session.0, WINHTTP_OPTION_CONNECT_TIMEOUT, (&8000u32 as *const u32).cast(), 4);
        let _ = WinHttpSetOption(session.0, WINHTTP_OPTION_RECEIVE_TIMEOUT, (&30000u32 as *const u32).cast(), 4);
        let connect = Handle(WinHttpConnect(session.0, wide(&host).as_ptr(), 443u16, 0));
        if connect.0.is_null() {
            return Err("WinHttpConnect falhou".into());
        }
        let req = Handle(WinHttpOpenRequest(
            connect.0,
            wide("GET").as_ptr(),
            wide(&path).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE | WINHTTP_FLAG_REFRESH,
        ));
        if req.0.is_null() {
            return Err("WinHttpOpenRequest falhou".into());
        }
        let hdr = wide("User-Agent: PCPulseFPS\r\n");
        if WinHttpSendRequest(req.0, hdr.as_ptr(), u32::MAX, std::ptr::null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0
        {
            return Err(format!("download falhou: {}", crate::win::last_error()));
        }
        let mut status: u32 = 0;
        let mut slen = 4u32;
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status as *mut u32).cast(),
            &mut slen,
            std::ptr::null_mut(),
        );
        if status != 200 {
            return Err(format!("download HTTP {status}"));
        }
        let mut f = File::create(&tmp).map_err(|e| format!("criar instalador: {e}"))?;
        let mut buf = [0u8; 65536];
        loop {
            let mut n = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                let _ = std::fs::remove_file(&tmp);
                return Err("leitura do download falhou".into());
            }
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n as usize]).map_err(|e| e.to_string())?;
        }
        let _ = f.flush();
        drop(f);
    }
    let got = sha256_file(&tmp)?;
    if !got.eq_ignore_ascii_case(want) {
        let _ = std::fs::remove_file(&tmp);
        return Err("SHA-256 do instalador nao confere".into());
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("mover instalador: {e}"))?;
    Ok(())
}

/// Executa o instalador em modo silencioso (sem UAC quando chamado pelo servico).
pub fn run_installer(path: &Path) -> Result<(), String> {
    let args = format!("\"{}\" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS", path.display());
    let exe = wide(&path.to_string_lossy());
    let mut cmd = crate::win::wide_no_nul(&args);
    let mut pi: windows_sys::Win32::System::Threading::PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let si: windows_sys::Win32::System::Threading::STARTUPINFOW = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        windows_sys::Win32::System::Threading::CreateProcessW(
            exe.as_ptr(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0x08000000, // CREATE_NO_WINDOW
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(format!("iniciar instalador: {}", crate::win::last_error()));
    }
    unsafe {
        windows_sys::Win32::Foundation::CloseHandle(pi.hThread);
        windows_sys::Win32::Foundation::CloseHandle(pi.hProcess);
    }
    Ok(())
}

pub fn update_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("PCPulseUpdate")
}

pub fn wait_flag(version: &str, timeout: Duration) -> bool {
    let flag = crate::win::machine_data_dir().join("updated.flag");
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if let Ok(text) = std::fs::read_to_string(&flag) {
            if text.trim().trim_start_matches('v') == version {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}
