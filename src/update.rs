//! Atualizacao automatica delta silenciosa via releases do GitHub (WinHTTP + tamanho + SHA-256).

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows_sys::Win32::Networking::WinHttp::*;

pub const REPO: &str = "diegovansavis/pcpulsefps";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const API_URL: &str = "https://api.github.com/repos/diegovansavis/pcpulsefps/releases/latest";

#[derive(Debug, Clone)]
pub struct ManifestFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct Manifest {
    pub version: String,
    pub exe: String,
    pub files: Vec<ManifestFile>,
}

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
        let mut redir: u32 = 2;
        let _ = WinHttpSetOption(session.0, WINHTTP_OPTION_REDIRECT_POLICY, (&mut redir as *mut u32).cast(), 4);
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
    pub manifest: Manifest,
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

/// Consulta a ultima release e baixa `manifest.json` se for mais nova que a atual.
pub fn check_latest() -> Result<Option<Release>, String> {
    let raw = match get_bytes(API_URL, Some("User-Agent: PCPulseFPS\r\nAccept: application/vnd.github+json\r\n"), 1024 * 1024) {
        Ok(r) => r,
        Err(e) if e == "HTTP 404" => return Ok(None),
        Err(e) => return Err(e),
    };
    let json: serde_json::Value = serde_json::from_slice(&raw).map_err(|e| format!("JSON release invalido: {e}"))?;
    let tag = json["tag_name"].as_str().unwrap_or("").to_string();
    let notes = json["body"].as_str().unwrap_or("").to_string();
    let version = parse_version(&tag).iter().map(|n| n.to_string()).collect::<Vec<_>>().join(".");
    if version.is_empty() || !is_newer(&version, CURRENT) {
        return Ok(None);
    }
    let assets = json["assets"].as_array().cloned().unwrap_or_default();
    let Some(manifest_asset) = assets.iter().find(|a| {
        a["name"].as_str().map(|n| n.eq_ignore_ascii_case("manifest.json")).unwrap_or(false)
    }) else {
        return Ok(None);
    };
    let manifest_url = manifest_asset["browser_download_url"].as_str().unwrap_or("");
    if manifest_url.is_empty() {
        return Ok(None);
    }
    let manifest_raw = get_bytes(manifest_url, Some("User-Agent: PCPulseFPS\r\n"), 512 * 1024)?;
    let mv: serde_json::Value = serde_json::from_slice(&manifest_raw).map_err(|e| format!("manifest.json invalido: {e}"))?;
    let mut files = Vec::new();
    if let Some(arr) = mv["files"].as_array() {
        for item in arr {
            let name = item["name"].as_str().unwrap_or("").to_string();
            let size = item["size"].as_u64().unwrap_or(0);
            let sha256 = item["sha256"].as_str().unwrap_or("").to_string();
            let url = item["url"].as_str().unwrap_or("").to_string();
            if !name.is_empty() && size > 0 && !sha256.is_empty() && !url.is_empty() {
                files.push(ManifestFile { name, size, sha256, url });
            }
        }
    }
    if files.is_empty() {
        return Ok(None);
    }
    let manifest = Manifest {
        version: mv["version"].as_str().unwrap_or(&version).to_string(),
        exe: mv["exe"].as_str().unwrap_or("PCPulse.exe").to_string(),
        files,
    };
    Ok(Some(Release { version, manifest, notes }))
}

pub fn sha256_file_and_size(path: &Path) -> Result<(u64, String), String> {
    use sha2::{Digest, Sha256};
    let mut f = File::open(path).map_err(|e| format!("abrir {}: {e}", path.display()))?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = std::io::Read::read(&mut f, &mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((size, hex))
}

fn download_verified_file(url: &str, dest: &Path, expected_size: u64, expected_sha256: &str) -> Result<(), String> {
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = dest.with_extension("part");
    unsafe {
        let (host, path) = parse_https(url)?;
        let session = Handle(WinHttpOpen(wide("PCPulseFPS").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0));
        if session.0.is_null() {
            return Err("WinHttpOpen falhou".into());
        }
        let mut redir: u32 = 2;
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
        let mut f = File::create(&tmp).map_err(|e| format!("criar arquivo: {e}"))?;
        let mut buf = [0u8; 65536];
        loop {
            let mut n = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                let _ = fs::remove_file(&tmp);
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
    let (actual_size, got) = sha256_file_and_size(&tmp)?;
    if actual_size != expected_size || !got.eq_ignore_ascii_case(expected_sha256) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("tamanho/SHA-256 nao confere ({actual_size}/{expected_size})"));
    }
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&tmp, dest).map_err(|e| format!("mover arquivo: {e}"))?;
    Ok(())
}

/// Baixa somente os arquivos alterados/novos da release para staging e aplica via
/// script oculto (parando o serviço, trocando apenas os arquivos alterados, gravando
/// updated.flag e reiniciando o serviço).
pub fn apply_delta_update(rel: &Release, app_dir: &Path) -> Result<(), String> {
    let staging = crate::win::machine_data_dir().join("update_staging");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let mut changed = Vec::new();
    for f in &rel.manifest.files {
        let local_path = app_dir.join(&f.name);
        let same = match sha256_file_and_size(&local_path) {
            Ok((sz, h)) => sz == f.size && h.eq_ignore_ascii_case(&f.sha256),
            Err(_) => false,
        };
        if same {
            continue;
        }
        let staged = staging.join(&f.name);
        if let Err(e) = download_verified_file(&f.url, &staged, f.size, &f.sha256) {
            let _ = fs::remove_dir_all(&staging);
            return Err(e);
        }
        changed.push(f.name.clone());
    }

    let flag_path = crate::win::machine_data_dir().join("updated.flag");
    if changed.is_empty() {
        let _ = fs::write(&flag_path, &rel.version);
        let _ = fs::remove_dir_all(&staging);
        return Ok(());
    }

    let script_path = crate::win::machine_data_dir().join("apply_update.ps1");
    let mut lines = Vec::new();
    lines.push("Stop-Service -Name 'PCPulseFpsSvc' -Force -ErrorAction SilentlyContinue".to_string());
    lines.push("Stop-Process -Name 'PCPulse' -Force -ErrorAction SilentlyContinue".to_string());
    lines.push("Stop-Process -Name 'PCPulseSvc' -Force -ErrorAction SilentlyContinue".to_string());
    lines.push("Stop-Process -Name 'PresentMon' -Force -ErrorAction SilentlyContinue".to_string());
    lines.push("Start-Sleep -Milliseconds 1200".to_string());
    for name in &changed {
        let src = staging.join(name);
        let dst = app_dir.join(name);
        lines.push(format!(
            "Copy-Item -LiteralPath '{}' -Destination '{}' -Force",
            src.to_string_lossy().replace('\'', "''"),
            dst.to_string_lossy().replace('\'', "''")
        ));
    }
    lines.push(format!(
        "Set-Content -LiteralPath '{}' -Value '{}' -NoNewline -Encoding UTF8",
        flag_path.to_string_lossy().replace('\'', "''"),
        rel.version.replace('\'', "''")
    ));
    lines.push(format!(
        "Remove-Item -LiteralPath '{}' -Recurse -Force -ErrorAction SilentlyContinue",
        staging.to_string_lossy().replace('\'', "''")
    ));
    lines.push("Start-Service -Name 'PCPulseFpsSvc' -ErrorAction SilentlyContinue".to_string());

    fs::write(&script_path, lines.join("\r\n")).map_err(|e| e.to_string())?;
    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
            &script_path.to_string_lossy(),
        ])
        .spawn()
        .map_err(|e| format!("iniciar script de atualizacao: {e}"))?;
    Ok(())
}

pub fn update_dir() -> PathBuf {
    std::env::temp_dir().join("PCPulseUpdate")
}

pub fn wait_flag(version: &str, timeout: Duration) -> bool {
    let flag = crate::win::machine_data_dir().join("updated.flag");
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if let Ok(text) = fs::read_to_string(&flag) {
            if text.trim().trim_start_matches('v') == version {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}
