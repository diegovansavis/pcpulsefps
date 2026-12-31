//! Atualizacao automatica delta silenciosa via releases do GitHub (WinHTTP + tamanho + SHA-256).

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows_sys::Win32::Networking::WinHttp::*;

pub const REPO: &str = "diegovansavis/pcpulsefps";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const MANIFEST_URL: &str = "https://github.com/diegovansavis/pcpulsefps/releases/latest/download/manifest.json";
pub const REQUIRED_FILES: [&str; 3] = ["PCPulse.exe", "PCPulseSvc.exe", "PresentMon.exe"];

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

fn parse_manifest(raw: &[u8]) -> Result<Option<Release>, String> {
    let mv: serde_json::Value = serde_json::from_slice(raw).map_err(|e| format!("manifest.json invalido: {e}"))?;
    let version_raw = mv["version"].as_str().unwrap_or("");
    let version = parse_version(version_raw).iter().map(|n| n.to_string()).collect::<Vec<_>>().join(".");
    if version.is_empty() || !is_newer(&version, CURRENT) {
        return Ok(None);
    }
    let mut files = Vec::new();
    if let Some(arr) = mv["files"].as_array() {
        for item in arr {
            let name = item["name"].as_str().unwrap_or("").to_string();
            let size = item["size"].as_u64().unwrap_or(0);
            let sha256 = item["sha256"].as_str().unwrap_or("").to_string();
            let url = item["url"].as_str().unwrap_or("").to_string();
            if REQUIRED_FILES.iter().any(|r| r.eq_ignore_ascii_case(&name))
                && size > 0
                && sha256.len() == 64
                && sha256.chars().all(|c| c.is_ascii_hexdigit())
                && url.starts_with("https://github.com/diegovansavis/pcpulsefps/releases/download/")
            {
                files.push(ManifestFile { name, size, sha256, url });
            }
        }
    }
    for req in REQUIRED_FILES {
        if !files.iter().any(|f| f.name.eq_ignore_ascii_case(req)) {
            return Err(format!("manifest.json sem {req}"));
        }
    }
    if files.len() != REQUIRED_FILES.len() {
        return Err("manifest.json com arquivo repetido ou inesperado".into());
    }
    let manifest = Manifest { version: version.clone(), exe: "PCPulse.exe".into(), files };
    Ok(Some(Release { version, manifest, notes: String::new() }))
}

/// Consulta o manifesto direto da release mais nova, sem API do GitHub.
/// A API tem limite de requisicoes e ja mascarou atualizacao como falha.
pub fn check_latest() -> Result<Option<Release>, String> {
    let raw = match get_bytes(MANIFEST_URL, Some("User-Agent: PCPulseFPS\r\n"), 512 * 1024) {
        Ok(r) => r,
        Err(e) if e == "HTTP 404" => return Ok(None),
        Err(e) => return Err(e),
    };
    parse_manifest(&raw)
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

#[derive(Debug, Clone)]
pub struct StagedUpdate {
    pub version: String,
    pub staging: PathBuf,
    pub changed: Vec<String>,
    pub updater: PathBuf,
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text).map_err(|e| e.to_string())?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub fn flag_path() -> PathBuf {
    crate::win::machine_data_dir().join("updated.flag")
}

pub fn failed_flag_path() -> PathBuf {
    crate::win::machine_data_dir().join("update-failed.flag")
}

pub fn clear_outcome_flags() {
    let _ = fs::remove_file(flag_path());
    let _ = fs::remove_file(failed_flag_path());
}

pub fn write_failed_flag(version: &str, error: &str) {
    let clean: String = error.chars().filter(|c| *c != '\n' && *c != '\r').take(300).collect();
    let _ = write_atomic(&failed_flag_path(), &format!("{version}\n{clean}"));
}

/// Baixa somente os arquivos alterados/novos, conferindo tamanho e SHA-256.
/// O PCPulseSvc novo (ou copia local, se nao mudou) fica fora da pasta do
/// programa para aplicar a troca depois que o servico parar.
pub fn stage_delta_update(rel: &Release, app_dir: &Path) -> Result<StagedUpdate, String> {
    let staging = crate::win::machine_data_dir().join("update_staging");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let result = (|| {
        let mut changed = Vec::new();
        for f in &rel.manifest.files {
            let local_path = app_dir.join(&f.name);
            let same = match sha256_file_and_size(&local_path) {
                Ok((sz, h)) => sz == f.size && h.eq_ignore_ascii_case(&f.sha256),
                Err(_) => false,
            };
            let staged = staging.join(&f.name);
            if same {
                if f.name.eq_ignore_ascii_case("PCPulseSvc.exe") {
                    fs::copy(&local_path, &staged).map_err(|e| format!("copiar atualizador: {e}"))?;
                }
                continue;
            }
            download_verified_file(&f.url, &staged, f.size, &f.sha256)?;
            changed.push(f.name.clone());
        }
        let manifest_json = serde_json::json!({
            "version": rel.version,
            "changed": changed,
            "files": rel.manifest.files.iter().map(|f| serde_json::json!({
                "name": f.name, "size": f.size, "sha256": f.sha256, "url": f.url
            })).collect::<Vec<_>>()
        });
        fs::write(staging.join("update.json"), manifest_json.to_string()).map_err(|e| e.to_string())?;
        let updater = staging.join("PCPulseSvc.exe");
        if !updater.exists() {
            return Err("atualizador nao ficou no staging".into());
        }
        Ok(StagedUpdate { version: rel.version.clone(), staging: staging.clone(), changed, updater })
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn verify_file(path: &Path, size: u64, sha256: &str) -> Result<(), String> {
    let (actual, got) = sha256_file_and_size(path)?;
    if actual != size || !got.eq_ignore_ascii_case(sha256) {
        return Err(format!("{} nao confere apos copiar ({actual}/{size})", path.display()));
    }
    Ok(())
}

/// Aplica o staging com copia conferida e volta atras se qualquer troca falhar.
/// Quem chama e o atualizador separado, com servico e app ja parados.
pub fn apply_staged_update(staging: &Path, app_dir: &Path) -> Result<String, String> {
    let raw = fs::read(staging.join("update.json")).map_err(|e| format!("ler update.json: {e}"))?;
    let v: serde_json::Value = serde_json::from_slice(&raw).map_err(|e| format!("update.json invalido: {e}"))?;
    let version = v["version"].as_str().unwrap_or("").to_string();
    if version.is_empty() {
        return Err("update.json sem versao".into());
    }
    let changed: Vec<String> = v["changed"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let files: Vec<ManifestFile> = v["files"].as_array().map(|a| a.iter().filter_map(|item| {
        let name = item["name"].as_str()?.to_string();
        if !REQUIRED_FILES.iter().any(|r| r.eq_ignore_ascii_case(&name)) { return None; }
        Some(ManifestFile {
            name,
            size: item["size"].as_u64()?,
            sha256: item["sha256"].as_str()?.to_string(),
            url: item["url"].as_str().unwrap_or("").to_string(),
        })
    }).collect()).unwrap_or_default();
    if files.len() != REQUIRED_FILES.len() {
        return Err("update.json incompleto".into());
    }

    let mut replaced: Vec<String> = Vec::new();
    let apply = (|| -> Result<(), String> {
        for name in &changed {
            let Some(f) = files.iter().find(|f| f.name.eq_ignore_ascii_case(name)) else {
                return Err(format!("arquivo alterado fora do manifesto: {name}"));
            };
            let src = staging.join(name);
            verify_file(&src, f.size, &f.sha256)?;
            let dst = app_dir.join(name);
            let tmp = app_dir.join(format!("{name}.tmp-update"));
            let old = app_dir.join(format!("{name}.old-update"));
            let _ = fs::remove_file(&tmp);
            let _ = fs::remove_file(&old);
            fs::copy(&src, &tmp).map_err(|e| format!("copiar {name}: {e}"))?;
            verify_file(&tmp, f.size, &f.sha256)?;
            if dst.exists() {
                fs::rename(&dst, &old).map_err(|e| format!("guardar {name} antigo: {e}"))?;
            }
            if let Err(e) = fs::rename(&tmp, &dst) {
                if old.exists() {
                    let _ = fs::rename(&old, &dst);
                }
                return Err(format!("trocar {name}: {e}"));
            }
            replaced.push(name.clone());
        }
        for f in &files {
            verify_file(&app_dir.join(&f.name), f.size, &f.sha256)?;
        }
        Ok(())
    })();

    if let Err(e) = apply {
        for name in replaced.iter().rev() {
            let dst = app_dir.join(name);
            let old = app_dir.join(format!("{name}.old-update"));
            let _ = fs::remove_file(&dst);
            if old.exists() {
                let _ = fs::rename(&old, &dst);
            }
        }
        for name in &changed {
            let _ = fs::remove_file(app_dir.join(format!("{name}.tmp-update")));
        }
        return Err(e);
    }

    for name in &changed {
        let _ = fs::remove_file(app_dir.join(format!("{name}.old-update")));
    }
    write_atomic(&flag_path(), &version)?;
    let _ = fs::remove_file(failed_flag_path());
    Ok(version)
}

/// Inicia o atualizador fora da arvore do servico. Sem isso, parar o servico
/// podia matar o script filho no meio da troca e a atualizacao ficava parada.
pub fn spawn_detached_updater(staged: &StagedUpdate, app_dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(&staged.updater)
        .arg("--apply-update")
        .arg(&staged.staging)
        .arg(app_dir)
        .arg(&staged.version)
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB | DETACHED_PROCESS | CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("iniciar atualizador separado: {e}"))?;
    Ok(())
}

pub fn update_dir() -> PathBuf {
    std::env::temp_dir().join("PCPulseUpdate")
}

pub enum UpdateOutcome {
    Updated(String),
    Failed(String),
    Timeout,
}

pub fn wait_outcome(version: &str, timeout: Duration) -> UpdateOutcome {
    let start = std::time::Instant::now();
    let started_at = std::time::SystemTime::now();
    // Bandeira de tentativa anterior nao decide esta: so vale arquivo
    // gravado depois que este ajudante comecou (folga de 2 s do relogio).
    let fresh = |path: &Path| {
        fs::metadata(path)
            .and_then(|m| m.modified())
            .map(|t| t + Duration::from_secs(2) >= started_at)
            .unwrap_or(false)
    };
    while start.elapsed() < timeout {
        if fresh(&flag_path()) {
            if let Ok(text) = fs::read_to_string(flag_path()) {
                let got = text.trim().trim_start_matches('v').to_string();
                if !got.is_empty() && !is_newer(version, &got) {
                    return UpdateOutcome::Updated(got);
                }
            }
        }
        if fresh(&failed_flag_path()) {
            if let Ok(text) = fs::read_to_string(failed_flag_path()) {
                let mut lines = text.lines();
                let got = lines.next().unwrap_or("").trim().trim_start_matches('v');
                if got == version {
                    return UpdateOutcome::Failed(lines.next().unwrap_or("falha desconhecida").to_string());
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    UpdateOutcome::Timeout
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_exige_os_tres_arquivos() {
        let raw = br#"{"version":"99.0.0","files":[{"name":"PCPulse.exe","size":1,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","url":"https://github.com/diegovansavis/pcpulsefps/releases/download/v99.0.0/PCPulse.exe"}]}"#;
        assert!(parse_manifest(raw).is_err());
    }

    #[test]
    fn versao_maior_ou_igual_nao_atualiza() {
        assert!(is_newer("2.7.0", "2.6.0"));
        assert!(!is_newer("2.5.0", "2.5.0"));
        assert!(!is_newer("2.4.0", "2.5.0"));
    }
}
