//! Cliente do pipe do servico PCPulseSvc: recebe a lista de apps com FPS
//! suavizado (media de 1 s) e o 1% low, sem precisar de administrador.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

const PIPE_NAME: &str = r"\\.\pipe\pcpulsefps";

#[derive(Clone, Debug, Default)]
pub struct AppFps {
    pub name: String,
    pub fps: f32,
    pub low: f32,
    pub frames: u32,
}

#[derive(Clone, Debug, Default)]
pub struct FpsState {
    pub apps: Vec<AppFps>,
    pub updated: Option<Instant>,
}

impl FpsState {
    /// Escolhe o FPS do app em primeiro plano (jogo) ou, se ele nao estiver
    /// apresentando quadros, o app mais ativo da lista.
    pub fn choose(&self, foreground_exe: Option<&str>) -> Option<&AppFps> {
        if let Some(u) = self.updated {
            if u.elapsed() > Duration::from_millis(1800) {
                return None;
            }
        } else {
            return None;
        }
        // So o app em primeiro plano: fora de jogo nao pegar app aleatorio
        // da lista (navegador/desktop oscilando). Quem chama usa a taxa da tela.
        let fg = foreground_exe?;
        self.apps.iter().find(|a| a.name.eq_ignore_ascii_case(fg))
    }
}

pub fn parse_snapshot(line: &str) -> Option<Vec<AppFps>> {
    let rest = line.strip_prefix("S|")?;
    let mut out = Vec::new();
    for part in rest.split(';') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        // app,fps,low,frames
        let mut it = p.rsplitn(4, ',');
        let frames = it.next()?.parse::<u32>().ok()?;
        let low = it.next()?.parse::<f32>().ok()?;
        let fps = it.next()?.parse::<f32>().ok()?;
        let name = it.next()?.trim().to_string();
        if name.is_empty() {
            continue;
        }
        out.push(AppFps { name, fps, low, frames });
    }
    Some(out)
}

/// Inicia a thread que le o pipe e mantem o estado atualizado.
/// Com o overlay oculto na bandeja ela nem conecta: sem cliente, o
/// servico nao sobe o PresentMon/ETW, que e a parte pesada do PCPulse.
pub fn start_client(active: Arc<AtomicBool>) -> Arc<Mutex<FpsState>> {
    let state = Arc::new(Mutex::new(FpsState::default()));
    let out = state.clone();
    let _ = std::thread::Builder::new()
        .name("pcpulse-fps-client".into())
        .spawn(move || client_loop(out, active));
    state
}

fn client_loop(state: Arc<Mutex<FpsState>>, active: Arc<AtomicBool>) {
    let name = crate::win::wide(PIPE_NAME);
    loop {
        if !active.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                0x8000_0000, // GENERIC_READ
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let _ = unsafe { GetLastError() };
            std::thread::sleep(Duration::from_millis(600));
            continue;
        }
        read_session(handle, &state, &active);
        unsafe { CloseHandle(handle) };
        // Servico caiu/reiniciou: limpa e tenta reconectar.
        if let Ok(mut g) = state.lock() {
            g.apps.clear();
            g.updated = None;
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

fn read_session(handle: HANDLE, state: &Arc<Mutex<FpsState>>, active: &AtomicBool) {
    let mut pending: Vec<u8> = Vec::with_capacity(4096);
    let mut buf = [0u8; 8192];
    loop {
        // Overlay ocultado no meio da sessao: desconecta para o servico
        // encerrar o PresentMon em vez de seguir capturando ETW a toa.
        // PeekNamedPipe evita prender a thread num ReadFile bloqueante.
        if !active.load(Ordering::SeqCst) {
            return;
        }
        let mut avail = 0u32;
        let peeked = unsafe {
            PeekNamedPipe(
                handle,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut avail,
                std::ptr::null_mut(),
            )
        };
        if peeked == 0 {
            return;
        }
        if avail == 0 {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let mut read = 0u32;
        let ok = unsafe { ReadFile(handle, buf.as_mut_ptr(), buf.len() as u32, &mut read, std::ptr::null_mut()) };
        if ok == 0 || read == 0 {
            return;
        }
        pending.extend_from_slice(&buf[..read as usize]);
        while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
            let bytes: Vec<u8> = pending.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&bytes);
            let line = line.trim();
            if let Some(apps) = parse_snapshot(line) {
                if let Ok(mut g) = state.lock() {
                    g.apps = apps;
                    g.updated = Some(Instant::now());
                }
            }
        }
        if pending.len() > 1_000_000 {
            pending.clear();
        }
    }
}
