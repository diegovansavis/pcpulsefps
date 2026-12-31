//! PCPulseSvc - servico do Windows que roda o PresentMon (ETW, sem injecao)
//! como SYSTEM e entrega o FPS suavizado por um named pipe local.
//! O app principal nao precisa de administrador para ler o FPS.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND, ReadFile, WriteFile,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, CreatePipe, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, GetExitCodeProcess, STARTF_USESTDHANDLES, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};

const SERVICE_NAME: &str = "PCPulseFpsSvc";
const SERVICE_DISPLAY: &str = "PCPulse FPS Sensor Service";
const SERVICE_DESC: &str = "Le o FPS real dos jogos via ETW (PresentMon) sem injetar nada nos jogos.";
const PIPE_NAME: &str = r"\\.\pipe\pcpulsefps";
const CTRL_PIPE_NAME: &str = r"\\.\pipe\pcpulsefps_ctrl";
const SD_OUT_READ: &str = "D:(A;;GR;;;AU)(A;;GA;;;SY)(A;;GA;;;BA)";
const SD_CTRL_WRITE: &str = "D:(A;;GW;;;AU)(A;;GA;;;SY)(A;;GA;;;BA)";

struct PipeSecurity {
    sa: SECURITY_ATTRIBUTES,
    sd: PSECURITY_DESCRIPTOR,
}
impl PipeSecurity {
    fn new(sddl: &str) -> Option<Self> {
        unsafe {
            let w = pcpulse::win::wide(sddl);
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(w.as_ptr(), 1, &mut sd, std::ptr::null_mut()) == 0 {
                return None;
            }
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            Some(Self { sa, sd })
        }
    }
    fn ptr(&self) -> *const SECURITY_ATTRIBUTES {
        &self.sa
    }
}
impl Drop for PipeSecurity {
    fn drop(&mut self) {
        if !self.sd.is_null() {
            unsafe { windows_sys::Win32::Foundation::LocalFree(self.sd) };
        }
    }
}

/// Espera conexao no pipe em fatias de 200 ms para o servico conseguir parar rapido.
unsafe fn accept_pipe(pipe: HANDLE) -> bool {
    let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if ev.is_null() {
        return false;
    }
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.hEvent = ev;
    let ok = unsafe { ConnectNamedPipe(pipe, &mut ov) };
    let mut connected = ok != 0;
    if !connected {
        let err = unsafe { GetLastError() };
        if err == 997 {
            // ERROR_IO_PENDING
            loop {
                let w = unsafe { WaitForSingleObject(ev, 200) };
                if w == WAIT_OBJECT_0 {
                    connected = true;
                    break;
                }
                if STOP.load(Ordering::SeqCst) {
                    unsafe {
                        windows_sys::Win32::System::IO::CancelIoEx(pipe, &ov);
                    }
                    break;
                }
            }
        } else if err == ERROR_PIPE_CONNECTED {
            connected = true;
        }
    }
    unsafe { CloseHandle(ev) };
    connected
}

/// Leitura em pipe sobreposto (FILE_FLAG_OVERLAPPED): sem isso o aceite
/// com OVERLAPPED ficava esperando evento que nunca sinalizava, a
/// instancia ficava ocupada e o clique em atualizar nao chegava.
unsafe fn read_overlapped(pipe: HANDLE, buf: &mut [u8]) -> Option<u32> {
    let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if ev.is_null() { return None; }
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.hEvent = ev;
    let mut n = 0u32;
    let ok = unsafe { ReadFile(pipe, buf.as_mut_ptr(), buf.len() as u32, &mut n, &mut ov) };
    let result = if ok != 0 {
        Some(n)
    } else if unsafe { GetLastError() } == 997 {
        // ERROR_IO_PENDING: espera com teto para nao prender o servico.
        let w = unsafe { WaitForSingleObject(ev, 5000) };
        if w == WAIT_OBJECT_0 {
            let mut done = 0u32;
            if (unsafe { GetOverlappedResult(pipe, &ov, &mut done, 0) }) != 0 { Some(done) } else { None }
        } else {
            unsafe { windows_sys::Win32::System::IO::CancelIoEx(pipe, &ov) };
            None
        }
    } else { None };
    unsafe { CloseHandle(ev) };
    result
}

unsafe fn write_overlapped(pipe: HANDLE, data: &[u8]) -> bool {
    let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if ev.is_null() { return false; }
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.hEvent = ev;
    let mut written = 0u32;
    let ok = unsafe { WriteFile(pipe, data.as_ptr(), data.len() as u32, &mut written, &mut ov) };
    let result = if ok != 0 {
        written as usize == data.len()
    } else if unsafe { GetLastError() } == 997 {
        let w = unsafe { WaitForSingleObject(ev, 5000) };
        if w == WAIT_OBJECT_0 {
            let mut done = 0u32;
            (unsafe { GetOverlappedResult(pipe, &ov, &mut done, 0) }) != 0 && done as usize == data.len()
        } else {
            unsafe { windows_sys::Win32::System::IO::CancelIoEx(pipe, &ov) };
            false
        }
    } else { false };
    unsafe { CloseHandle(ev) };
    result
}

static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct HandleSend(HANDLE);
unsafe impl Send for HandleSend {}
unsafe impl Sync for HandleSend {}

type HandleSlot = Arc<Mutex<Option<HandleSend>>>;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    match cmd.as_str() {
        "--install" => {
            let rc = install_service();
            std::process::exit(rc);
        }
        "--uninstall" => {
            let rc = uninstall_service();
            std::process::exit(rc);
        }
        "--console" => {
            run_pipe_worker();
        }
        "--apply-update" => {
            let staging = std::path::PathBuf::from(args.get(1).cloned().unwrap_or_default());
            let app_dir = std::path::PathBuf::from(args.get(2).cloned().unwrap_or_default());
            let version = args.get(3).cloned().unwrap_or_default();
            std::process::exit(apply_update_main(&staging, &app_dir, &version));
        }
        _ => {
            run_dispatcher();
        }
    }
}

// ---------------------------------------------------------------------------
// SCM: instalacao / remocao
// ---------------------------------------------------------------------------

fn install_service() -> i32 {
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
        if scm.is_null() {
            eprintln!("OpenSCManager falhou: {}", pcpulse::win::last_error());
            return 1;
        }
        let exe = std::env::current_exe().unwrap_or_default();
        let bin = format!("\"{}\"", exe.display());
        let wname = pcpulse::win::wide(SERVICE_NAME);
        let wdisp = pcpulse::win::wide(SERVICE_DISPLAY);
        let wbin = pcpulse::win::wide(&bin);

        let mut svc = CreateServiceW( // SERVICE_ALL_ACCESS
            scm,
            wname.as_ptr(),
            wdisp.as_ptr(),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            wbin.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
        );
        if svc.is_null() {
            let err = GetLastError();
            if err == 1073 {
                // ERROR_SERVICE_EXISTS: atualiza a configuracao.
                svc = OpenServiceW(scm, wname.as_ptr(), SERVICE_ALL_ACCESS);
                if svc.is_null() {
                    eprintln!("OpenService falhou: {}", pcpulse::win::last_error());
                    CloseServiceHandle(scm);
                    return 1;
                }
                let ok = ChangeServiceConfigW(
                    svc,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    wbin.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    wdisp.as_ptr(),
                );
                if ok == 0 {
                    eprintln!("ChangeServiceConfig falhou: {}", pcpulse::win::last_error());
                }
            } else {
                eprintln!("CreateService falhou: {}", pcpulse::win::last_error());
                CloseServiceHandle(scm);
                return 1;
            }
        }
        // Descricao (ignora falha em Windows antigo).
        let wdesc = pcpulse::win::wide(SERVICE_DESC);
        let desc = SERVICE_DESCRIPTIONW {
            lpDescription: wdesc.as_ptr() as *mut u16,
        };
        ChangeServiceConfig2W(svc, SERVICE_CONFIG_DESCRIPTION, (&desc as *const SERVICE_DESCRIPTIONW).cast());
        // Windows reinicia o servico sozinho se ele cair (5 s, 3 tentativas).
        let mut actions = [
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 15000 },
        ];
        let failure = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86400,
            lpRebootMsg: std::ptr::null_mut(),
            lpCommand: std::ptr::null_mut(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        ChangeServiceConfig2W(svc, SERVICE_CONFIG_FAILURE_ACTIONS, (&failure as *const SERVICE_FAILURE_ACTIONSW).cast());
        let flag = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
        ChangeServiceConfig2W(svc, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, (&flag as *const SERVICE_FAILURE_ACTIONS_FLAG).cast());
        let started = StartServiceW(svc, 0, std::ptr::null());
        if started == 0 && GetLastError() != 1056 {
            eprintln!("StartService falhou: {}", pcpulse::win::last_error());
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);
            return 1;
        }
        // So declara instalado com o servico rodando de verdade.
        let mut running = false;
        for _ in 0..25 {
            let mut q: SERVICE_STATUS = std::mem::zeroed();
            if QueryServiceStatus(svc, &mut q) != 0 && q.dwCurrentState == SERVICE_RUNNING {
                running = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        if running { 0 } else { 1 }
    }
}

fn uninstall_service() -> i32 {
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
        if scm.is_null() {
            return 0;
        }
        let wname = pcpulse::win::wide(SERVICE_NAME);
        // SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE
        let svc = OpenServiceW(scm, wname.as_ptr(), 0x0001_0024);
        if svc.is_null() {
            CloseServiceHandle(scm);
            return 0;
        }
        let mut st: SERVICE_STATUS = std::mem::zeroed();
        let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut st);
        for _ in 0..60 {
            let mut q: SERVICE_STATUS = std::mem::zeroed();
            if QueryServiceStatus(svc, &mut q) == 0 || q.dwCurrentState == SERVICE_STOPPED {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = DeleteService(svc);
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        // Garante que o processo do servico e o PresentMon filhos saiam antes do instalador copiar.
        for _ in 0..10 {
            let mut found = false;
            for name in ["PCPulseSvc.exe", "PresentMon.exe"] {
                let w = pcpulse::win::wide(name);
                let snap = windows_sys::Win32::System::Diagnostics::ToolHelp::CreateToolhelp32Snapshot(0x2, 0);
                if snap == INVALID_HANDLE_VALUE {
                    break;
                }
                let mut me: windows_sys::Win32::System::Diagnostics::ToolHelp::PROCESSENTRY32W = std::mem::zeroed();
                me.dwSize = std::mem::size_of_val(&me) as u32;
                if windows_sys::Win32::System::Diagnostics::ToolHelp::Process32FirstW(snap, &mut me) != 0 {
                    loop {
                        let n = pcpulse::win::from_wide(&me.szExeFile);
                        if n.eq_ignore_ascii_case(name) && me.th32ProcessID != std::process::id() {
                            let hp = windows_sys::Win32::System::Threading::OpenProcess(0x0001, 0, me.th32ProcessID);
                            if !hp.is_null() {
                                let _ = windows_sys::Win32::System::Threading::TerminateProcess(hp, 0);
                                CloseHandle(hp);
                                found = true;
                            }
                        }
                        if windows_sys::Win32::System::Diagnostics::ToolHelp::Process32NextW(snap, &mut me) == 0 {
                            break;
                        }
                    }
                }
                CloseHandle(snap);
                let _ = w;
            }
            if !found {
                break;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        0
    }
}

// ---------------------------------------------------------------------------
// SCM: ciclo de vida do servico
// ---------------------------------------------------------------------------

static mut SVC_STATUS_HANDLE: SERVICE_STATUS_HANDLE = std::ptr::null_mut();

unsafe extern "system" fn ctrl_handler(control: u32, _event_type: u32, _event_data: *mut c_void, _ctx: *mut c_void) -> u32 {
    if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Ordering::SeqCst);
    }
    0
}

fn set_status(state: u32, accept: u32) {
    unsafe {
        let h = *std::ptr::addr_of!(SVC_STATUS_HANDLE);
        if h.is_null() {
            return;
        }
        let mut st: SERVICE_STATUS = std::mem::zeroed();
        st.dwServiceType = SERVICE_WIN32_OWN_PROCESS;
        st.dwCurrentState = state;
        st.dwControlsAccepted = accept;
        st.dwWin32ExitCode = 0;
        let _ = SetServiceStatus(h, &st);
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let wname = pcpulse::win::wide(SERVICE_NAME);
    let h = unsafe { RegisterServiceCtrlHandlerExW(wname.as_ptr(), Some(ctrl_handler), std::ptr::null()) };
    if h.is_null() {
        return;
    }
    unsafe { *std::ptr::addr_of_mut!(SVC_STATUS_HANDLE) = h };
    set_status(SERVICE_START_PENDING, 0);
    set_status(SERVICE_RUNNING, SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN);

    let worker = std::thread::spawn(run_pipe_worker);
    let _ = std::thread::Builder::new().name("pcpulse-ctrl".into()).spawn(ctrl_worker);
    while !STOP.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(150));
    }
    // run_pipe_worker sai em ate ~1s; espera curta para encerrar limpo.
    let _ = worker.join();
    set_status(SERVICE_STOPPED, 0);
}

// ---------------------------------------------------------------------------
// Pipe de controle (pedido de atualizacao vindo do app) + atualizacao silenciosa
// ---------------------------------------------------------------------------

fn ctrl_worker() {
    let sec = PipeSecurity::new(SD_CTRL_WRITE);
    if sec.is_none() {
        pcpulse::log::error_machine("svc ctrl", "falha ao criar SDDL do pipe de controle");
    }
    let wname = pcpulse::win::wide(CTRL_PIPE_NAME);
    while !STOP.load(Ordering::SeqCst) {
        unsafe {
            let sa = sec.as_ref().map(|s| s.ptr()).unwrap_or(std::ptr::null());
            let pipe = CreateNamedPipeW(
                wname.as_ptr(),
                PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                4,
                512,
                512,
                0,
                sa,
            );
            if pipe == INVALID_HANDLE_VALUE {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            if !unsafe { accept_pipe(pipe) } {
                unsafe { CloseHandle(pipe) };
                continue;
            }
            let mut buf = [0u8; 128];
            let n = unsafe { read_overlapped(pipe, &mut buf) }.unwrap_or(0);
            let txt = String::from_utf8_lossy(&buf[..n as usize]).to_ascii_uppercase();
            unsafe {
                DisconnectNamedPipe(pipe);
                CloseHandle(pipe);
            }
            if txt.contains("UPDATE") && !STOP.load(Ordering::SeqCst) {
                let requested = txt.split_whitespace().nth(1).unwrap_or("").trim().to_string();
                let _ = std::thread::Builder::new().name("pcpulse-update".into()).spawn(move || service_update(requested));
            }
        }
    }
}

static UPDATING: AtomicBool = AtomicBool::new(false);

fn service_update(requested: String) {
    if STOP.load(Ordering::SeqCst) || UPDATING.swap(true, Ordering::SeqCst) {
        return;
    }
    pcpulse::update::clear_outcome_flags();
    let outcome = (|| -> Result<bool, String> {
        let rel = pcpulse::update::check_latest()?.ok_or_else(|| "nenhuma atualizacao encontrada pelo servico".to_string())?;
        if !requested.is_empty() && pcpulse::update::is_newer(&requested, &rel.version) {
            return Err(format!("servico achou {}, anterior a {} pedida", rel.version, requested));
        }
        let app_dir = pcpulse::win::exe_dir();
        let staged = pcpulse::update::stage_delta_update(&rel, &app_dir)?;
        if staged.changed.is_empty() {
            let _version = pcpulse::update::apply_staged_update(&staged.staging, &app_dir)?;
            let _ = std::fs::remove_dir_all(&staged.staging);
            return Ok(false);
        }
        pcpulse::update::spawn_detached_updater(&staged, &app_dir)?;
        Ok(true)
    })();
    match outcome {
        Ok(stop_service) => {
            if stop_service {
                // O atualizador separado espera este servico parar, troca os
                // arquivos conferidos, grava a bandeira e sobe o servico novo.
                STOP.store(true, Ordering::SeqCst);
            } else {
                UPDATING.store(false, Ordering::SeqCst);
            }
        }
        Err(e) => {
            UPDATING.store(false, Ordering::SeqCst);
            pcpulse::log::error_machine("svc update", &e);
            if !requested.is_empty() {
                pcpulse::update::write_failed_flag(&requested, &e);
            }
        }
    }
}

fn service_state() -> Option<u32> {
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() { return None; }
        let wname = pcpulse::win::wide(SERVICE_NAME);
        let svc = OpenServiceW(scm, wname.as_ptr(), SERVICE_QUERY_STATUS);
        if svc.is_null() {
            CloseServiceHandle(scm);
            return None;
        }
        let mut st: SERVICE_STATUS = std::mem::zeroed();
        let ok = QueryServiceStatus(svc, &mut st);
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        if ok == 0 { None } else { Some(st.dwCurrentState) }
    }
}

fn start_service() -> Result<(), String> {
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() { return Err(pcpulse::win::last_error()); }
        let wname = pcpulse::win::wide(SERVICE_NAME);
        let svc = OpenServiceW(scm, wname.as_ptr(), SERVICE_START | SERVICE_QUERY_STATUS);
        if svc.is_null() {
            let e = pcpulse::win::last_error();
            CloseServiceHandle(scm);
            return Err(e);
        }
        let ok = StartServiceW(svc, 0, std::ptr::null());
        let err = GetLastError();
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        // 1056 = ja rodando.
        if ok == 0 && err != 1056 {
            return Err(format!("StartService erro Win32 {err}"));
        }
        Ok(())
    }
}

fn kill_process_by_name(name: &str) {
    unsafe {
        let snap = windows_sys::Win32::System::Diagnostics::ToolHelp::CreateToolhelp32Snapshot(0x2, 0);
        if snap == INVALID_HANDLE_VALUE { return; }
        let mut me: windows_sys::Win32::System::Diagnostics::ToolHelp::PROCESSENTRY32W = std::mem::zeroed();
        me.dwSize = std::mem::size_of_val(&me) as u32;
        if windows_sys::Win32::System::Diagnostics::ToolHelp::Process32FirstW(snap, &mut me) != 0 {
            loop {
                let n = pcpulse::win::from_wide(&me.szExeFile);
                if n.eq_ignore_ascii_case(name) && me.th32ProcessID != std::process::id() {
                    let hp = windows_sys::Win32::System::Threading::OpenProcess(0x0001, 0, me.th32ProcessID);
                    if !hp.is_null() {
                        let _ = TerminateProcess(hp, 0);
                        CloseHandle(hp);
                    }
                }
                if windows_sys::Win32::System::Diagnostics::ToolHelp::Process32NextW(snap, &mut me) == 0 { break; }
            }
        }
        CloseHandle(snap);
    }
}

fn apply_update_main(staging: &std::path::Path, app_dir: &std::path::Path, version: &str) -> i32 {
    // Espera o servico antigo parar de verdade antes de trocar qualquer arquivo.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        match service_state() {
            Some(state) if state == SERVICE_STOPPED => break,
            None => break,
            _ => std::thread::sleep(Duration::from_millis(250)),
        }
    }
    if service_state().map(|s| s != SERVICE_STOPPED).unwrap_or(false) {
        let e = "servico nao parou para aplicar a atualizacao";
        pcpulse::log::error_machine("atualizador", e);
        pcpulse::update::write_failed_flag(version, e);
        let _ = start_service();
        return 1;
    }
    kill_process_by_name("PresentMon.exe");
    kill_process_by_name("PCPulse.exe");
    std::thread::sleep(Duration::from_millis(700));

    match pcpulse::update::apply_staged_update(staging, app_dir) {
        Ok(_) => {
            let _ = std::fs::remove_dir_all(staging);
            if let Err(e) = start_service() {
                pcpulse::log::error_machine("atualizador servico", &e);
                pcpulse::update::write_failed_flag(version, &e);
                return 1;
            }
            0
        }
        Err(e) => {
            pcpulse::log::error_machine("atualizador troca", &e);
            pcpulse::update::write_failed_flag(version, &e);
            let _ = start_service();
            1
        }
    }
}

fn run_dispatcher() {
    let name = pcpulse::win::wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_ptr() as *mut u16,
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: std::ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        if err == 1063 {
            // ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: iniciado fora do SCM.
            pcpulse::log::error_machine("svc", "iniciado fora do SCM; use --install ou --console");
        }
    }
}

// ---------------------------------------------------------------------------
// Pipe + sessao do PresentMon
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FpsStats {
    apps: HashMap<String, Vec<(Instant, f32)>>,
}

impl FpsStats {
    fn push(&mut self, app: String, ms: f32) {
        let now = Instant::now();
        let v = self.apps.entry(app).or_default();
        v.push((now, ms));
        // Mantem no maximo 2,5 s de amostras por app.
        let cut = now - Duration::from_millis(2500);
        let drop_n = v.iter().take_while(|(t, _)| *t < cut).count();
        if drop_n > 0 {
            v.drain(..drop_n);
        }
    }

    fn snapshot(&mut self) -> String {
        let now = Instant::now();
        let mut entries: Vec<(String, f32, f32, usize)> = Vec::new();
        let mut dead = Vec::new();
        for (app, rows) in self.apps.iter_mut() {
            let cut2 = now - Duration::from_millis(2200);
            let drop_n = rows.iter().take_while(|(t, _)| *t < cut2).count();
            if drop_n > 0 {
                rows.drain(..drop_n);
            }
            if rows.is_empty() {
                dead.push(app.clone());
                continue;
            }
            let cut1 = now - Duration::from_millis(1000);
            let w1: Vec<f32> = rows.iter().filter(|(t, _)| *t >= cut1).map(|(_, ms)| *ms).collect();
            if w1.len() < 3 {
                continue;
            }
            let sum: f32 = w1.iter().sum();
            if sum <= 0.0 {
                continue;
            }
            let fps = (1000.0 * w1.len() as f32 / sum).clamp(0.0, 999.0);
            // 1% low: media dos quadros mais lentos dos ultimos 2 s.
            let mut all: Vec<f32> = rows.iter().map(|(_, ms)| *ms).collect();
            all.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
            let k = (all.len() / 100).max(1).min(all.len());
            let slow_sum: f32 = all.iter().take(k).sum();
            let low = if slow_sum > 0.0 {
                (1000.0 * k as f32 / slow_sum).clamp(0.0, 999.0)
            } else {
                fps
            };
            entries.push((app.clone(), fps, low, w1.len()));
        }
        for a in dead {
            self.apps.remove(&a);
        }
        entries.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)));
        entries.truncate(8);
        let mut s = String::from("S|");
        for (i, (app, fps, low, n)) in entries.iter().enumerate() {
            if i > 0 {
                s.push(';');
            }
            s.push_str(&format!("{},{:.2},{:.2},{}", app, fps, low, n));
        }
        s.push('\n');
        s
    }
}

fn run_pipe_worker() {
    let stats = Arc::new(Mutex::new(FpsStats::default()));
    let wpipe = pcpulse::win::wide(PIPE_NAME);
    let sec = PipeSecurity::new(SD_OUT_READ);
    while !STOP.load(Ordering::SeqCst) {
        unsafe {
            let sa = sec.as_ref().map(|s| s.ptr()).unwrap_or(std::ptr::null());
            let pipe = CreateNamedPipeW(
                wpipe.as_ptr(),
                PIPE_ACCESS_OUTBOUND | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                65536,
                65536,
                0,
                sa,
            );
            if pipe == INVALID_HANDLE_VALUE {
                pcpulse::log::error_machine("svc pipe", pcpulse::win::last_error());
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            if !accept_pipe(pipe) {
                CloseHandle(pipe);
                continue;
            }

            // Cliente conectado: inicia o PresentMon e transmite o snapshot.
            let session_stop = Arc::new(AtomicBool::new(false));
            let child_slot: HandleSlot = Arc::new(Mutex::new(None));
            let ss = session_stop.clone();
            let slot = child_slot.clone();
            let st = stats.clone();
            let sess = std::thread::spawn(move || presentmon_session(ss, slot, st));

            let mut last_sent = String::new();
            while !STOP.load(Ordering::SeqCst) && !session_stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
                let line = {
                    let mut g = match stats.lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    g.snapshot()
                };
                last_sent = line;
                if !unsafe { write_overlapped(pipe, last_sent.as_bytes()) } {
                    break;
                }
            }
            let _ = last_sent;
            // Encerra a sessao e o PresentMon.
            session_stop.store(true, Ordering::SeqCst);
            if let Ok(g) = child_slot.lock() {
                if let Some(h) = *g {
                    unsafe { TerminateProcess(h.0, 1) };
                }
            }
            let _ = sess.join();
            unsafe {
                DisconnectNamedPipe(pipe);
                CloseHandle(pipe);
            }
            // Limpa estatisticas para a proxima conexao.
            if let Ok(mut g) = stats.lock() {
                g.apps.clear();
            }
        }
    }
}

fn presentmon_session(stop: Arc<AtomicBool>, child_slot: HandleSlot, stats: Arc<Mutex<FpsStats>>) {
    let exe = pcpulse::win::exe_dir().join("PresentMon.exe");
    if !exe.exists() {
        pcpulse::log::error_machine("svc presentmon", format!("nao encontrado: {}", exe.display()));
        return;
    }
    let exe = match std::fs::canonicalize(&exe) {
        Ok(p) => p,
        Err(_) => exe,
    };
    while !stop.load(Ordering::SeqCst) {
        if let Err(e) = run_presentmon_once(&exe, &stop, &child_slot, &stats) {
            pcpulse::log::error_machine("svc presentmon", e);
        }
        // Se o PresentMon sair sozinho, espera um pouco e reabre.
        for _ in 0..10 {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn run_presentmon_once(
    exe: &std::path::Path,
    stop: &AtomicBool,
    child_slot: &HandleSlot,
    stats: &Arc<Mutex<FpsStats>>,
) -> Result<(), String> {
    unsafe {
        let mut out_r: HANDLE = std::ptr::null_mut();
        let mut out_w: HANDLE = std::ptr::null_mut();
        let mut err_r: HANDLE = std::ptr::null_mut();
        let mut err_w: HANDLE = std::ptr::null_mut();
        let sa = windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        if CreatePipe(&mut out_r, &mut out_w, &sa, 0) == 0 {
            return Err(format!("CreatePipe stdout: {}", pcpulse::win::last_error()));
        }
        if CreatePipe(&mut err_r, &mut err_w, &sa, 0) == 0 {
            CloseHandle(out_r);
            CloseHandle(out_w);
            return Err(format!("CreatePipe stderr: {}", pcpulse::win::last_error()));
        }
        // Os handles de leitura nao podem ser herdados pelo filho.
        windows_sys::Win32::Foundation::SetHandleInformation(out_r, 1, 0);
        windows_sys::Win32::Foundation::SetHandleInformation(err_r, 1, 0);

        let exe_w = pcpulse::win::wide(&exe.to_string_lossy());
        let args = build_args(exe);
        let mut cmdline = pcpulse::win::wide_no_nul(&args);
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESTDHANDLES;
        si.hStdOutput = out_w;
        si.hStdError = err_w;
        // stdin: NUL
        let nulp = pcpulse::win::wide("NUL");
        let nul = CreateFileW(
            nulp.as_ptr(),
            0xC000_0000,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        si.hStdInput = if nul == INVALID_HANDLE_VALUE { std::ptr::null_mut() } else { nul };

        let mut pi: windows_sys::Win32::System::Threading::PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessW(
            exe_w.as_ptr(),
            cmdline.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        );
        // Fecha as pontas que so o filho usava.
        CloseHandle(out_w);
        CloseHandle(err_w);
        if nul != INVALID_HANDLE_VALUE {
            CloseHandle(nul);
        }
        if ok == 0 {
            let e = pcpulse::win::last_error();
            CloseHandle(out_r);
            CloseHandle(err_r);
            return Err(format!("CreateProcess PresentMon: {}", e));
        }
        CloseHandle(pi.hThread);
        if let Ok(mut g) = child_slot.lock() {
            *g = Some(HandleSend(pi.hProcess));
        }

        // Drena stderr em thread separada (guarda so o inicio).
        let err_handle = HandleSend(err_r);
        let err_raw = err_handle.0 as usize;
        let err_thread = std::thread::spawn(move || {
            let mut f = File::from_raw_handle_checked(err_raw as HANDLE);
            let mut buf = [0u8; 1024];
            let mut first = Vec::new();
            loop {
                match f.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if first.len() < 2048 {
                            first.extend_from_slice(&buf[..n]);
                        }
                    }
                }
            }
            first
        });

        let mut f = File::from_raw_handle_checked(out_r);
        let mut chunk = [0u8; 16384];
        let mut pending: Vec<u8> = Vec::with_capacity(16384);
        let mut header: Option<CsvCols> = None;
        loop {
            match f.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    pending.extend_from_slice(&chunk[..n]);
                    let mut batch: Vec<(String, f32)> = Vec::new();
                    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                        let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
                        let line = String::from_utf8_lossy(&line_bytes);
                        let line = line.trim().trim_start_matches('\u{feff}');
                        if line.is_empty() {
                            continue;
                        }
                        if header.is_none() && CsvCols::is_header(line) {
                            header = Some(CsvCols::from_header(line));
                            continue;
                        }
                        let cols = header.unwrap_or_default();
                        if let Some(row) = cols.parse_row(line) {
                            batch.push(row);
                        }
                    }
                    if !batch.is_empty() {
                        if let Ok(mut g) = stats.lock() {
                            for (app, ms) in batch { g.push(app, ms); }
                        }
                    }
                    if pending.len() > 1_000_000 {
                        pending.clear();
                    }
                }
                Err(_) => break,
            }
        }
        // Fim do stdout: processo terminou ou foi encerrado.
        let _ = WaitForSingleObject(pi.hProcess, 500);
        let mut code = 0u32;
        let _ = GetExitCodeProcess(pi.hProcess, &mut code);
        if let Ok(mut g) = child_slot.lock() {
            if g.as_ref().map(|h| h.0) == Some(pi.hProcess) {
                *g = None;
            }
        }
        CloseHandle(pi.hProcess);
        drop(f);
        let err_text = err_thread.join().unwrap_or_default();
        if !stop.load(Ordering::SeqCst) && (code != 0 || !err_text.is_empty()) {
            let txt = String::from_utf8_lossy(&err_text);
            let txt = txt.trim();
            let detail = if txt.is_empty() {
                format!("PresentMon terminou (codigo {})", code)
            } else {
                format!("PresentMon terminou (codigo {}): {}", code, txt.chars().take(500).collect::<String>())
            };
            return Err(detail);
        }
    }
    Ok(())
}

fn build_args(exe: &std::path::Path) -> String {
    let mut s = format!("\"{}\" --output_stdout --session_name PCPulseFps --stop_existing_session --no_console_stats --set_circular_buffer_size 8192", exe.display());
    for ex in [
        "dwm.exe",
        "explorer.exe",
        "PCPulse.exe",
        "PCPulseSvc.exe",
        "PresentMon.exe",
        "TextInputHost.exe",
        "SearchHost.exe",
        "StartMenuExperienceHost.exe",
        "ShellExperienceHost.exe",
        "ApplicationFrameHost.exe",
        "LockApp.exe",
        "Widgets.exe",
        "WidgetService.exe",
    ] {
        s.push_str(&format!(" --exclude {}", ex));
    }
    s
}

#[derive(Clone, Copy)]
struct CsvCols {
    app: usize,
    ms: usize,
}

impl Default for CsvCols {
    fn default() -> Self {
        // Layout padrao do PresentMon 2.6 (v2 metrics): Application=0, msBetweenPresents=10.
        Self { app: 0, ms: 10 }
    }
}

impl CsvCols {
    fn is_header(line: &str) -> bool {
        let low = line.to_ascii_lowercase();
        low.starts_with("application,") || (low.contains("application") && low.contains("msbetweenpresents"))
    }

    fn from_header(line: &str) -> Self {
        let mut c = CsvCols::default();
        for (i, name) in line.split(',').enumerate() {
            let n = name.trim().trim_matches('"');
            if n.eq_ignore_ascii_case("Application") {
                c.app = i;
            } else if n.eq_ignore_ascii_case("msBetweenPresents") {
                c.ms = i;
            }
        }
        c
    }

    fn parse_row(&self, line: &str) -> Option<(String, f32)> {
        let parts: Vec<&str> = line.split(',').collect();
        if parts.len() <= self.app.max(self.ms) {
            return None;
        }
        let mut app = parts[self.app].trim().trim_matches('"').to_string();
        if let Some(pos) = app.rfind('\\') {
            app = app[pos + 1..].to_string();
        }
        if app.is_empty() || app.eq_ignore_ascii_case("unknown") || app.starts_with('<') {
            return None;
        }
        let low = app.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "dwm.exe" | "explorer.exe" | "pcpulse.exe" | "pcpulsesvc.exe" | "presentmon.exe"
        ) {
            return None;
        }
        let ms: f32 = parts[self.ms].trim().trim_matches('"').parse().ok()?;
        if !(ms > 0.0 && ms < 5000.0) || !ms.is_finite() {
            return None;
        }
        Some((app, ms))
    }
}

// Wrapper para transformar um HANDLE de pipe em File com fechamento automatico.
struct OwnedHandle(HANDLE);

impl std::os::windows::io::AsRawHandle for OwnedHandle {
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        self.0 as std::os::windows::io::RawHandle
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

trait FileFromHandle {
    fn from_raw_handle_checked(h: HANDLE) -> File;
}

impl FileFromHandle for File {
    fn from_raw_handle_checked(h: HANDLE) -> File {
        use std::os::windows::io::FromRawHandle;
        unsafe { File::from_raw_handle(h as std::os::windows::io::RawHandle) }
    }
}

#[allow(dead_code)]
fn _unused(_: *const c_void, _: Arc<AtomicBool>, _: Option<OwnedHandle>) {}
