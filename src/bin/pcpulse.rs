//! PCPulse FPS - app de bandeja + overlay transparente (Rust, Win32/GDI+).
#![windows_subsystem = "windows"]

use pcpulse::config::Config;
use pcpulse::fps_client::{self, FpsState};
use pcpulse::gdi::{self, Canvas, FPS_RED, GRAPH_FILL, WHITE};
use pcpulse::hardware::{self, Info, Sensors};
use pcpulse::update;
use std::collections::VecDeque;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
unsafe extern "system" {
    fn SetProcessDPIAware() -> i32;
}
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, ShellExecuteW, NOTIFYICONDATAW, *};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const APP_NAME: &str = "PCPulse FPS";
const TRAY_CLASS: &str = "PCPulseTrayWnd";
const OVERLAY_CLASS: &str = "PCPulseOverlayWnd";
const WM_TRAY: u32 = WM_APP + 1;
const WM_UPDATE_GO: u32 = WM_APP + 2;
const WM_UPDATE_NONE: u32 = WM_APP + 3;
const WM_UPDATE_FAIL: u32 = WM_APP + 4;
const WM_UPDATE_AVAILABLE: u32 = WM_APP + 5;
const TIMER_RENDER: usize = 1;
const TIMER_HOVER: usize = 2;
const TIMER_INIT_UPDATE: usize = 3;
const TIMER_REPEAT_UPDATE: usize = 4;
const MENU_OVERLAY: u32 = 101;
const MENU_LOCK: u32 = 102;
const MENU_STARTUP: u32 = 103;
const MENU_UPDATE: u32 = 104;
const MENU_LOG: u32 = 105;
const MENU_EXIT: u32 = 106;
const MENU_UPDATE_NOW: u32 = 107;
const MENU_BORDERLESS_HINT: u32 = 108;

struct Ui {
    cfg: Config,
    hwnd_tray: HWND,
    hwnd_overlay: HWND,
    hicon: HICON,
    sensors: Arc<Mutex<Sensors>>,
    info: Info,
    fps: Arc<Mutex<FpsState>>,
    fps_smooth: f32,
    fps_hist: VecDeque<f32>,
    overlay_visible: bool,
    hover: bool,
    interactive: bool,
    mouse_down: bool,
    dragging: bool,
    drag_start_cursor: POINT,
    drag_start_loc: POINT,
    loc: Option<POINT>,
    width: i32,
    height: i32,
    close_rect: (i32, i32, i32, i32),
    update_version: String,
    pending_update: Option<update::Release>,
    update_checking: bool,
    update_installing: bool,
    last_update_balloon: Option<Instant>,
    last_update_error: String,
    fullscreen_hint_pending: bool,
    fullscreen_hint_shown: bool,
    /// Overlay visivel de verdade: liga/desliga sensores e PresentMon.
    active: Arc<AtomicBool>,
    /// Assinatura do ultimo desenho: igual = nao redesenha a toa.
    last_render_sig: String,
}

unsafe impl Send for Ui {}
static UI: OnceLock<Mutex<Ui>> = OnceLock::new();
fn ui() -> &'static Mutex<Ui> {
    UI.get().expect("UI")
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn copy_wide(dst: &mut [u16], s: &str) {
    for (i, c) in s.encode_utf16().take(dst.len().saturating_sub(1)).enumerate() {
        dst[i] = c;
    }
}

// ---------------------------------------------------------------- tray icon

fn make_nid(hwnd: HWND, hicon: HICON) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = hicon;
    nid
}

fn set_tray_tip(hwnd: HWND, hicon: HICON, visible: bool) {
    let mut nid = make_nid(hwnd, hicon);
    let tip = if visible {
        "PCPulse FPS - overlay ativo (botao direito: opcoes)"
    } else {
        "PCPulse FPS - overlay oculto (botao direito: mostrar)"
    };
    copy_wide(&mut nid.szTip, tip);
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn refresh_tray_tip(g: &Ui) {
    if let Some(rel) = &g.pending_update {
        let mut nid = make_nid(g.hwnd_tray, g.hicon);
        copy_wide(&mut nid.szTip, &format!("Chegou atualização do PCPulse {} - botão direito: Atualizar agora", rel.version));
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    } else {
        set_tray_tip(g.hwnd_tray, g.hicon, g.overlay_visible);
    }
}

fn tray_balloon(hwnd: HWND, hicon: HICON, title: &str, text: &str) {
    let mut nid = make_nid(hwnd, hicon);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    copy_wide(&mut nid.szInfoTitle, title);
    copy_wide(&mut nid.szInfo, text);
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

// ---------------------------------------------------------------- registro

fn startup_enabled() -> bool {
    let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = wide("PCPulseFPS");
    unsafe {
        let mut h: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut h) != 0 {
            return false;
        }
        let ok = RegQueryValueExW(h, name.as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), &mut 0) == 0;
        RegCloseKey(h);
        ok
    }
}

fn set_startup(on: bool) -> bool {
    let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = wide("PCPulseFPS");
    unsafe {
        let mut h: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_SET_VALUE, &mut h) != 0 {
            return false;
        }
        let ok = if on {
            let exe = std::env::current_exe().unwrap_or_default();
            let cmd = format!("\"{}\" --tray", exe.display());
            let w = wide(&cmd);
            RegSetValueExW(h, name.as_ptr(), 0, REG_SZ, w.as_ptr().cast(), (w.len() * 2) as u32) == 0
        } else {
            let rc = RegDeleteValueW(h, name.as_ptr());
            rc == 0 || rc == 2
        };
        RegCloseKey(h);
        ok
    }
}

// ---------------------------------------------------------------- overlay

fn foreground_exe() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        let hp = windows_sys::Win32::System::Threading::OpenProcess(0x1000, 0, pid);
        if hp.is_null() {
            return None;
        }
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = windows_sys::Win32::System::Threading::QueryFullProcessImageNameW(hp, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(hp);
        if ok == 0 {
            return None;
        }
        let p = pcpulse::win::from_wide(&buf[..len as usize]);
        p.rsplit(['\\', '/']).next().map(|s| s.to_string())
    }
}

fn display_refresh_hz() -> f32 {
    unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if dc.is_null() { return 60.0; }
        let hz = GetDeviceCaps(dc, 116);
        ReleaseDC(std::ptr::null_mut(), dc);
        if hz > 1 && hz < 1000 { hz as f32 } else { 60.0 }
    }
}

fn exclusive_fullscreen_active() -> bool {
    // Sinal oficial do Windows para jogo D3D em tela cheia exclusiva.
    // Nesse modo o DWM sai da composicao e nenhuma janela topmost comum
    // aparece por cima; desenhar dentro do jogo exigiria injecao/hook,
    // justamente o caminho que nao usamos com Vanguard/anticheat.
    unsafe {
        let mut state: QUERY_USER_NOTIFICATION_STATE = 0;
        SHQueryUserNotificationState(&mut state) >= 0
            && state == QUNS_RUNNING_D3D_FULL_SCREEN
    }
}

fn borderless_hint_text() -> &'static str {
    "Na partida: Esc > Video > Modo de janela > Sem borda. Tela cheia exclusiva esconde overlay sem injecao; no Sem borda o PCPulse fica por cima sem tocar no jogo."
}

fn fmt_temp(v: Option<f32>) -> String {
    match v {
        Some(t) if t > 0.0 => format!("{:.0}°C", t),
        _ => "--".to_string(),
    }
}

fn fmt_clock(v: Option<u32>) -> String {
    match v {
        Some(c) if c > 0 => format!("{} MHz", c),
        _ => "--".to_string(),
    }
}

fn fmt_opt(v: Option<f32>, suffix: &str) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.0}{}", x, suffix),
        _ => "--".to_string(),
    }
}

fn set_click_through(hwnd: HWND, through: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let bit = WS_EX_TRANSPARENT as isize;
        let want = if through { ex | bit } else { ex & !bit };
        if want == ex {
            return;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    }
}

fn clamp_loc(mut p: POINT, w: i32, h: i32) -> POINT {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        p.x = p.x.clamp(vx, (vx + vw - w).max(vx));
        p.y = p.y.clamp(vy, (vy + vh - h).max(vy));
    }
    p
}

fn default_loc(w: i32, h: i32) -> POINT {
    unsafe {
        let mut wa = RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) };
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut wa as *mut RECT).cast(), 0);
        let m = 24;
        POINT { x: wa.right - w - m, y: wa.bottom - h - m }
    }
}

impl Ui {
    fn push_layered(&self, hwnd: HWND, canvas: &Canvas, p: POINT) {
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let size = SIZE { cx: canvas.width, cy: canvas.height };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(hwnd, screen, &p, &size, canvas.dc, &src, 0, &blend, ULW_ALPHA);
            ReleaseDC(std::ptr::null_mut(), screen);
        }
    }

    fn render(&mut self) {
        if !self.overlay_visible {
            return;
        }
        if exclusive_fullscreen_active() {
            // Nao mostrar balao agora: notificacao pode forcar o Windows a
            // sair do fullscreen exclusivo e piscar a tela no meio da partida.
            self.fullscreen_hint_pending = true;
        } else if self.fullscreen_hint_pending && !self.fullscreen_hint_shown {
            self.fullscreen_hint_pending = false;
            self.fullscreen_hint_shown = true;
            tray_balloon(
                self.hwnd_tray,
                self.hicon,
                "Overlay sumiu na partida?",
                borderless_hint_text(),
            );
        }
        let snap = self.sensors.lock().map(|g| g.clone()).unwrap_or_default();
        let fg = foreground_exe();
        let (fps_raw, fps_low) = {
            let st = self.fps.lock().unwrap_or_else(|e| e.into_inner());
            match st.choose(fg.as_deref()) {
                Some(a) if a.fps >= 10.0 => (a.fps, Some(a.low)),
                // Desktop/navegador parado: taxa da tela, sem oscilar 0..poucos.
                _ => (display_refresh_hz(), None),
            }
        };
        if fps_raw > 0.0 {
            self.fps_smooth = if self.fps_smooth <= 0.0 { fps_raw } else { self.fps_smooth * 0.55 + fps_raw * 0.45 };
        } else {
            self.fps_smooth = 0.0;
        }
        self.fps_hist.push_back(fps_raw);
        while self.fps_hist.len() > 32 {
            self.fps_hist.pop_front();
        }

        let base = 17.0f32;
        let pad = (base * 0.55).max(6.0);
        let gap_col = base * 0.95;
        let gap_v = base * 0.5;
        let row_h = (base * 1.42).ceil();
        let graph_h = (base * 2.4).ceil();
        let min_graph_w = base * 7.0;
        let big_size = base * 2.3;
        let small_size = base * 0.62;
        let fps_text = format!("{:.0}", self.fps_smooth.max(0.0));
        let fr_label = "FRAMERATE";

        let gpu_name = if self.info.gpu_name.is_empty() { "GPU".to_string() } else { self.info.gpu_name.clone() };
        let cpu_name = if self.info.cpu_name.is_empty() { "CPU".to_string() } else { self.info.cpu_name.clone() };
        let ram_name = if self.info.ram_model.is_empty() { "RAM".to_string() } else { self.info.ram_model.clone() };
        let rows: [(String, String, String, String); 3] = [
            (gpu_name, fmt_opt(snap.gpu_util, "%"), fmt_opt(snap.gpu_vram_used_mb, " MB"), fmt_temp(snap.gpu_temp)),
            (cpu_name, fmt_opt(snap.cpu_util, "%"), fmt_clock(snap.cpu_clock), fmt_temp(snap.cpu_temp)),
            (ram_name, String::new(), fmt_opt(Some(snap.ram_used_mb), " MB"), fmt_opt(snap.ram_pct, "%")),
        ];

        // Nada mudou na tela (desktop parado, mesmos numeros): nao
        // redesenha o overlay inteiro no GDI+ 4x por segundo. So
        // reafirma o topo, para o jogo sem borda nao cobrir o overlay.
        let sig = format!(
            "{rows:?}|{fps_text}|{}|{:?}|{:?}",
            self.hover,
            self.loc.map(|p| (p.x, p.y)),
            self.fps_hist.iter().map(|v| v.round() as i32).collect::<Vec<_>>()
        );
        if sig == self.last_render_sig && self.width > 0 {
            self.reaffirm_topmost();
            return;
        }
        self.last_render_sig = sig;

        // Primeira passada: mede com um canvas de 1x1.
        let mut name_w = 0.0f32;
        let mut c1_w = 0.0f32;
        let mut c2_w = 0.0f32;
        let mut c3_w = 0.0f32;
        let mut row_line_h = base * 1.3;
        let mut big_h = big_size;
        let mut w_lbl = 0.0f32;
        let mut w_big = 0.0f32;
        if let Some(probe) = Canvas::new(1, 1) {
            row_line_h = probe.measure(base, "Hg").1;
            big_h = probe.measure(big_size, &fps_text).1;
            w_lbl = probe.measure(small_size, fr_label).0;
            w_big = probe.measure(big_size, &fps_text).0;
            for (n, a, b, c) in &rows {
                name_w = name_w.max(probe.measure(base, n).0);
                c1_w = c1_w.max(probe.measure(base, a).0);
                c2_w = c2_w.max(probe.measure(base, b).0);
                c3_w = c3_w.max(probe.measure(base, c).0);
            }
        }

        let x_name = pad;
        let col1_r = x_name + name_w + gap_col + c1_w;
        let col2_r = col1_r + gap_col + c2_w;
        let col3_r = col2_r + gap_col + c3_w;
        let rows_w = col3_r + pad;
        let rows_h = rows.len() as f32 * row_h;
        let bottom_h = graph_h.max(big_h.ceil());
        let min_w = pad + w_lbl + gap_col + min_graph_w + gap_col + w_big + pad;
        let total_w = rows_w.max(min_w);
        let total_h = pad + rows_h + gap_v + bottom_h + pad;
        let w = total_w.ceil().max(1.0) as i32;
        let h = total_h.ceil().max(1.0) as i32;

        let btn = (base * 0.95).max(13.0);
        self.close_rect = (w - btn as i32 - 2, 2, btn as i32, btn as i32);

        let Some(canvas) = Canvas::new(w, h) else {
            static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !ONCE.swap(true, std::sync::atomic::Ordering::Relaxed) {
                pcpulse::log::error("overlay canvas", &format!("Canvas::new falhou stage={} w={} h={}", gdi::fail_stage(), w, h));
            }
            return;
        };
        if self.hover {
            // Camada quase invisivel (alpha 1) para o mouse interagir em qualquer ponto.
            canvas.fill_rect(0.0, 0.0, w as f32, h as f32, 0x0100_0000);
        }

        let mut y = pad;
        for (name, c1, c2, c3) in &rows {
            let ty = y + (row_h - row_line_h) / 2.0;
            canvas.outlined_text(name, base, x_name, ty, WHITE);
            let (mw, _) = canvas.measure(base, c1);
            canvas.outlined_text(c1, base, col1_r - mw, ty, WHITE);
            let (mw, _) = canvas.measure(base, c2);
            canvas.outlined_text(c2, base, col2_r - mw, ty, WHITE);
            let (mw, _) = canvas.measure(base, c3);
            canvas.outlined_text(c3, base, col3_r - mw, ty, WHITE);
            y += row_h;
        }

        let by = y + gap_v;
        let big_w = canvas.measure(big_size, &fps_text).0;
        let big_x = w as f32 - pad - big_w;
        let big_y = by + (bottom_h - big_h) / 2.0;
        canvas.outlined_text(&fps_text, big_size, big_x, big_y, FPS_RED);

        let lbl_h = canvas.measure(small_size, fr_label).1;
        let lbl_y = by + (bottom_h - lbl_h) / 2.0;
        canvas.outlined_text(fr_label, small_size, pad, lbl_y, FPS_RED);

        let gx = pad + w_lbl + gap_col;
        let gr = big_x - gap_col;
        if gr - gx > 8.0 && self.fps_hist.len() >= 2 {
            let gw = gr - gx;
            let gh = graph_h.min(bottom_h);
            let gy = by + (bottom_h - gh) / 2.0;
            let samples: Vec<f32> = self.fps_hist.iter().copied().collect();
            let max_raw = samples.iter().cloned().fold(60.0f32, f32::max);
            let max_v = ((max_raw / 30.0).ceil() * 30.0).max(60.0);
            let n = samples.len();
            let step_x = gw / (n - 1) as f32;
            let mut pts: Vec<windows_sys::Win32::Graphics::GdiPlus::PointF> = Vec::with_capacity(n);
            for (i, v) in samples.iter().enumerate() {
                let vv = v.clamp(0.0, max_v);
                pts.push(windows_sys::Win32::Graphics::GdiPlus::PointF {
                    X: gx + i as f32 * step_x,
                    Y: gy + gh - (vv / max_v) * gh,
                });
            }
            let mut poly = pts.clone();
            poly.push(windows_sys::Win32::Graphics::GdiPlus::PointF { X: gr, Y: gy + gh });
            poly.push(windows_sys::Win32::Graphics::GdiPlus::PointF { X: gx, Y: gy + gh });
            canvas.fill_polygon(&poly, GRAPH_FILL);
            canvas.polyline(&pts, (base * 0.12).max(1.7), FPS_RED);
            // 1% low discreto no canto do grafico, sem poluir.
            let _ = fps_low;
        }

        if self.hover {
            let (bx, byy, bw, _) = self.close_rect;
            let d = bw as f32;
            let fx = bx as f32 + d / 2.0;
            let fy = byy as f32 + d / 2.0;
            canvas.fill_circle(bx as f32, byy as f32, d, 0xAF121216);
            canvas.circle_outline(bx as f32 + 1.0, byy as f32 + 1.0, d - 2.0, (d * 0.085).max(1.3), 0xDCFFFFFF);
            let m = d * 0.30;
            let lw = (d * 0.13).max(1.8);
            canvas.line(fx - m, fy - m, fx + m, fy + m, lw, WHITE);
            canvas.line(fx + m, fy - m, fx - m, fy + m, lw, WHITE);
        }
        canvas.flush();

        let loc = match self.loc {
            Some(p) => clamp_loc(p, w, h),
            None => {
                let p = if let (Some(x), Some(y)) = (self.cfg.x, self.cfg.y) { POINT { x, y } } else { default_loc(w, h) };
                clamp_loc(p, w, h)
            }
        };
        self.loc = Some(loc);
        self.width = w;
        self.height = h;
        self.push_layered(self.hwnd_overlay, &canvas, loc);
        self.reaffirm_topmost();
    }

    fn reaffirm_topmost(&self) {
        // Jogo em tela cheia (janela sem borda / fullscreen otimizado do
        // Windows) entra por cima de janela topmost criada antes dele.
        // Reafirmar o topo a cada ciclo (250 ms, leve) traz o overlay de
        // volta para frente sem injetar nada no jogo nem burlar anticheat.
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd_overlay, GWL_EXSTYLE);
            let topmost = WS_EX_TOPMOST as isize;
            if ex & topmost == 0 {
                SetWindowLongPtrW(self.hwnd_overlay, GWL_EXSTYLE, ex | topmost);
            }
            SetWindowPos(
                self.hwnd_overlay,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn hide_overlay(&mut self, save: bool) {
        self.overlay_visible = false;
        // Bandeja de verdade leve: sem timer de desenho/mouse, sem
        // coleta de sensores e sem PresentMon/ETW rodando escondido.
        self.active.store(false, Ordering::SeqCst);
        self.last_render_sig.clear();
        unsafe {
            KillTimer(self.hwnd_overlay, TIMER_RENDER);
            KillTimer(self.hwnd_overlay, TIMER_HOVER);
        }
        self.cfg.overlay_enabled = false;
        self.hover = false;
        self.interactive = false;
        if save {
            self.cfg.save();
        }
        unsafe {
            ShowWindow(self.hwnd_overlay, SW_HIDE);
        }
        set_click_through(self.hwnd_overlay, true);
        refresh_tray_tip(self);
    }

    fn show_overlay(&mut self) {
        self.cfg.overlay_enabled = true;
        self.cfg.save();
        self.overlay_visible = true;
        self.active.store(true, Ordering::SeqCst);
        self.last_render_sig.clear();
        unsafe {
            SetTimer(self.hwnd_overlay, TIMER_RENDER, 250, None);
            SetTimer(self.hwnd_overlay, TIMER_HOVER, 100, None);
        }
        self.hover = false;
        if self.cfg.locked {
            set_click_through(self.hwnd_overlay, true);
        }
        unsafe {
            ShowWindow(self.hwnd_overlay, SW_SHOWNA);
        }
        self.render();
        refresh_tray_tip(self);
    }

    fn toggle_overlay(&mut self) {
        if self.overlay_visible {
            self.hide_overlay(true);
        } else {
            self.show_overlay();
        }
    }

    fn check_hover(&mut self) {
        if !self.overlay_visible {
            return;
        }
        let Some(loc) = self.loc else { return };
        let mut p = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut p) };
        let inside = p.x >= loc.x && p.x < loc.x + self.width && p.y >= loc.y && p.y < loc.y + self.height;
        let want_hover = inside && !self.cfg.locked;
        if want_hover != self.hover && !self.dragging {
            self.hover = want_hover;
            self.interactive = want_hover;
            if !self.cfg.locked {
                set_click_through(self.hwnd_overlay, !want_hover);
            }
            self.render();
        }
        if self.cfg.locked {
            if self.hover {
                self.hover = false;
                self.render();
            }
            return;
        }
        let down = unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 };
        if want_hover && down && !self.mouse_down {
            self.mouse_down = true;
            let (bx, by, bw, bh) = self.close_rect;
            let on_close = p.x >= loc.x + bx && p.x < loc.x + bx + bw && p.y >= loc.y + by && p.y < loc.y + by + bh;
            if on_close {
                self.hide_overlay(true);
                return;
            }
            self.dragging = true;
            self.drag_start_cursor = p;
            self.drag_start_loc = loc;
        } else if self.dragging && down {
            let nx = self.drag_start_loc.x + (p.x - self.drag_start_cursor.x);
            let ny = self.drag_start_loc.y + (p.y - self.drag_start_cursor.y);
            let np = clamp_loc(POINT { x: nx, y: ny }, self.width, self.height);
            if self.loc.map(|l| l.x != np.x || l.y != np.y).unwrap_or(true) {
                self.loc = Some(np);
                unsafe {
                    SetWindowPos(self.hwnd_overlay, HWND_TOPMOST, np.x, np.y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
        }
        if !down {
            if self.dragging {
                self.dragging = false;
                if let Some(l) = self.loc {
                    self.cfg.x = Some(l.x);
                    self.cfg.y = Some(l.y);
                    self.cfg.save();
                }
            }
            self.mouse_down = false;
        }
    }

    fn toggle_lock(&mut self) {
        self.cfg.locked = !self.cfg.locked;
        self.cfg.save();
        if self.cfg.locked {
            self.dragging = false;
            self.mouse_down = false;
            self.hover = false;
            self.interactive = false;
            set_click_through(self.hwnd_overlay, true);
            self.render();
        } else if self.overlay_visible {
            set_click_through(self.hwnd_overlay, true);
            self.render();
        }
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let id = wparam;
            let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
            if id == TIMER_RENDER {
                g.render();
            } else if id == TIMER_HOVER {
                g.check_hover();
            }
            0
        }
        WM_DESTROY => {
            unsafe { KillTimer(hwnd, TIMER_RENDER) };
            unsafe { KillTimer(hwnd, TIMER_HOVER) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ---------------------------------------------------------------- menu / tray window

fn show_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let (visible, locked, pending_version) = {
            let g = ui().lock().unwrap_or_else(|e| e.into_inner());
            (g.overlay_visible, g.cfg.locked, g.pending_update.as_ref().map(|r| r.version.clone()))
        };
        let add = |id: u32, text: &str, checked: bool| {
            let w = wide(text);
            let flags = MF_STRING | if checked { MF_CHECKED } else { 0 };
            AppendMenuW(menu, flags, id as usize, w.as_ptr());
        };
        if let Some(version) = &pending_version {
            add(MENU_UPDATE_NOW, &format!("Atualizar agora para {version}"), false);
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        }
        add(MENU_OVERLAY, "Mostrar overlay", visible);
        add(MENU_LOCK, "Travar posicao (clique sempre atravessa)", locked);
        add(MENU_BORDERLESS_HINT, "Overlay no jogo: usar Sem borda", false);
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        add(MENU_STARTUP, "Iniciar com o Windows", startup_enabled());
        add(MENU_UPDATE, "Verificar atualizacao", false);
        add(MENU_LOG, "Abrir pasta do log", false);
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        add(MENU_EXIT, "Sair", false);
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        match cmd as u32 {
            MENU_OVERLAY => {
                let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
                g.toggle_overlay();
            }
            MENU_LOCK => {
                let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
                g.toggle_lock();
            }
            MENU_BORDERLESS_HINT => {
                let (hwnd_tray, hicon) = {
                    let g = ui().lock().unwrap_or_else(|e| e.into_inner());
                    (g.hwnd_tray, g.hicon)
                };
                tray_balloon(hwnd_tray, hicon, "Overlay dentro do jogo", borderless_hint_text());
            }
            MENU_STARTUP => {
                let on = startup_enabled();
                if !set_startup(!on) {
                    pcpulse::log::error("startup", "falha ao alterar HKCU Run");
                }
            }
            MENU_UPDATE => {
                spawn_update_check(true);
            }
            MENU_UPDATE_NOW => {
                start_pending_update();
            }
            MENU_LOG => {
                let dir = pcpulse::win::data_dir();
                let _ = std::fs::create_dir_all(&dir);
                let path = dir.join("log.txt");
                let target = if path.exists() { path } else { dir };
                let w = wide(&target.to_string_lossy());
                let verb = wide("open");
                ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), w.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
            }
            MENU_EXIT => {
                unsafe {
                    DestroyWindow(ui().lock().unwrap_or_else(|e| e.into_inner()).hwnd_overlay);
                    DestroyWindow(hwnd);
                }
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lparam as u32) & 0xFFFF;
            if ev == NIN_BALLOONUSERCLICK {
                start_pending_update();
            } else if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                show_menu(hwnd);
            } else if ev == WM_LBUTTONDBLCLK {
                let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
                g.toggle_overlay();
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_INIT_UPDATE {
                unsafe { KillTimer(hwnd, TIMER_INIT_UPDATE) };
                spawn_update_check(false);
            } else if wparam == TIMER_REPEAT_UPDATE {
                spawn_update_check(false);
            }
            0
        }
        WM_UPDATE_AVAILABLE => {
            let (version, hicon, show_balloon) = {
                let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
                let version = g.pending_update.as_ref().map(|r| r.version.clone()).unwrap_or_default();
                let show = g.last_update_balloon.map(|t| t.elapsed() >= Duration::from_secs(3600)).unwrap_or(true);
                if show {
                    g.last_update_balloon = Some(Instant::now());
                }
                refresh_tray_tip(&g);
                (version, g.hicon, show)
            };
            if show_balloon && !version.is_empty() {
                tray_balloon(hwnd, hicon, "Chegou atualização do PCPulse", &format!("Versão {version} pronta. Clique neste aviso para atualizar agora; o programa baixa, instala e reabre sozinho."));
            }
            0
        }
        WM_UPDATE_GO => {
            let (version, hicon) = {
                let g = ui().lock().unwrap_or_else(|e| e.into_inner());
                (g.update_version.clone(), g.hicon)
            };
            tray_balloon(hwnd, hicon, "Atualizando o PCPulse FPS", &format!("Instalando a versão {} em segundo plano. O app reabre sozinho.", version));
            let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
            g.show_update_exit();
            0
        }
        WM_UPDATE_NONE => {
            let hicon = ui().lock().unwrap_or_else(|e| e.into_inner()).hicon;
            tray_balloon(hwnd, hicon, APP_NAME, &format!("Voce esta na versao mais recente ({}).", update::CURRENT));
            0
        }
        WM_UPDATE_FAIL => {
            let hicon = ui().lock().unwrap_or_else(|e| e.into_inner()).hicon;
            tray_balloon(hwnd, hicon, APP_NAME, "Não foi possível atualizar agora. O aviso continua na bandeja: botão direito > Atualizar agora para tentar de novo.");
            0
        }
        WM_DESTROY => {
            unsafe {
                let hicon = ui().lock().unwrap_or_else(|e| e.into_inner()).hicon;
                let mut nid = make_nid(hwnd, hicon);
                nid.uFlags = 0;
                Shell_NotifyIconW(NIM_DELETE, &nid);
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl Ui {
    fn show_update_exit(&mut self) {
        unsafe {
            let mut nid = make_nid(self.hwnd_tray, self.hicon);
            nid.uFlags = 0;
            Shell_NotifyIconW(NIM_DELETE, &nid);
            DestroyWindow(self.hwnd_overlay);
            DestroyWindow(self.hwnd_tray);
        }
    }
}

// ---------------------------------------------------------------- atualizacao

fn request_service_update(version: &str) -> Result<(), String> {
    // Espera o pipe liberar e tenta de novo: instancia ocupada nao pode
    // virar "servico nao respondeu" na primeira tentativa.
    let mut last_err = String::new();
    for _ in 0..20 {
        let name = wide(r"\\.\pipe\pcpulsefps_ctrl");
        unsafe {
            let h = windows_sys::Win32::Storage::FileSystem::CreateFileW(
                name.as_ptr(),
                0x4000_0000, // GENERIC_WRITE
                0x0000_0001 | 0x0000_0002, // FILE_SHARE_READ | FILE_SHARE_WRITE
                std::ptr::null(),
                windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                let code = GetLastError();
                last_err = format!("pipe de controle erro Win32 {code}");
                // 231 = todas as instancias ocupadas: espera liberar.
                if code == 231 {
                    windows_sys::Win32::System::Pipes::WaitNamedPipeW(name.as_ptr(), 500);
                } else {
                    std::thread::sleep(Duration::from_millis(250));
                }
                continue;
            }
            let msg = format!("UPDATE {version}\n");
            let msg = msg.as_bytes();
            let mut written = 0u32;
            let ok = windows_sys::Win32::Storage::FileSystem::WriteFile(h, msg.as_ptr(), msg.len() as u32, &mut written, std::ptr::null_mut());
            let code = GetLastError();
            CloseHandle(h);
            if ok != 0 && written as usize == msg.len() {
                return Ok(());
            }
            return Err(format!("escrever no pipe de controle erro Win32 {code}"));
        }
    }
    Err(format!("servico PCPulseFpsSvc nao respondeu ({last_err})"))
}

fn prepare_update(rel: &update::Release) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = update::update_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Nome unico por tentativa: ajudante antigo ainda esperando nao trava
    // a copia nem a segunda tentativa.
    let helper = dir.join(format!("PCPulseHelper-{}.exe", std::process::id()));
    std::fs::copy(&exe, &helper).map_err(|e| format!("copiar helper: {e}"))?;
    let mut child = std::process::Command::new(&helper)
        .arg("--relaunch")
        .arg(&rel.version)
        .arg(&exe)
        .spawn()
        .map_err(|e| format!("iniciar helper: {e}"))?;
    if let Err(e) = request_service_update(&rel.version) {
        let _ = child.kill();
        let _ = std::fs::remove_file(&helper);
        return Err(e);
    }
    Ok(())
}

fn spawn_update_check(manual: bool) {
    {
        let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
        if g.update_checking || g.update_installing {
            return;
        }
        g.update_checking = true;
    }
    let _ = std::thread::Builder::new().name("pcpulse-update-check".into()).spawn(move || update_check_thread(manual));
}

fn start_pending_update() {
    let rel = {
        let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
        if g.update_installing {
            return;
        }
        let Some(rel) = g.pending_update.clone() else { return };
        g.update_installing = true;
        g.update_version = rel.version.clone();
        rel
    };
    let hwnd = ui().lock().unwrap_or_else(|e| e.into_inner()).hwnd_tray as usize;
    let _ = std::thread::Builder::new().name("pcpulse-update-install".into()).spawn(move || {
        let hwnd = hwnd as HWND;
        match prepare_update(&rel) {
            Ok(()) => { unsafe { PostMessageW(hwnd, WM_UPDATE_GO, 0, 0) }; }
            Err(e) => {
                pcpulse::log::error("atualizacao", &e);
                {
                    let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
                    g.update_installing = false;
                }
                unsafe { PostMessageW(hwnd, WM_UPDATE_FAIL, 0, 0) };
            }
        }
    });
}

fn update_check_thread(manual: bool) {
    let hwnd = ui().lock().unwrap_or_else(|e| e.into_inner()).hwnd_tray;
    let finish = |msg: Option<u32>| {
        {
            let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
            g.update_checking = false;
        }
        if let Some(msg) = msg {
            unsafe { PostMessageW(hwnd, msg, 0, 0) };
        }
    };
    if std::env::var_os("PCPULSE_NO_UPDATE").is_some() {
        finish(if manual { Some(WM_UPDATE_NONE) } else { None });
        return;
    }
    match update::check_latest() {
        Ok(Some(rel)) => {
            {
                let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
                let is_new_pending = g.pending_update.as_ref().map(|r| r.version != rel.version).unwrap_or(true);
                if is_new_pending {
                    g.last_update_balloon = None;
                }
                g.last_update_error.clear();
                g.pending_update = Some(rel);
            }
            finish(Some(WM_UPDATE_AVAILABLE));
        }
        Ok(None) => {
            {
                let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
                g.pending_update = None;
                refresh_tray_tip(&g);
            }
            finish(if manual { Some(WM_UPDATE_NONE) } else { None });
        }
        Err(e) => {
            // Falha de rede nao apaga aviso ja conhecido. Com ciclo de 30 s,
            // registra uma vez por erro diferente, sem encher o log.
            {
                let mut g = ui().lock().unwrap_or_else(|e| e.into_inner());
                if manual || g.last_update_error != e {
                    g.last_update_error = e.clone();
                    drop(g);
                    pcpulse::log::error("atualizacao check", &e);
                }
            }
            finish(if manual { Some(WM_UPDATE_FAIL) } else { None });
        }
    }
}

fn run_relaunch_helper(version: &str, exe_path: &str) {
    let arg = match update::wait_outcome(version, Duration::from_secs(300)) {
        update::UpdateOutcome::Updated(_) => "--updated",
        update::UpdateOutcome::Failed(_) | update::UpdateOutcome::Timeout => "--update-failed",
    };
    std::thread::sleep(Duration::from_millis(900));
    let _ = std::process::Command::new(exe_path).arg(arg).spawn();
}

fn cleanup_temp_update() {
    let dir = update::update_dir();
    let _ = std::fs::remove_file(dir.join("PCPulseHelper.exe"));
    let _ = std::fs::remove_dir(dir);
}

// ---------------------------------------------------------------- main

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(|a| a.eq_ignore_ascii_case("--relaunch")).unwrap_or(false) {
        let version = args.get(1).cloned().unwrap_or_default();
        let path = args.get(2).cloned().unwrap_or_else(|| pcpulse::win::exe_dir().join("PCPulse.exe").to_string_lossy().into_owned());
        run_relaunch_helper(&version, &path);
        return;
    }
    cleanup_temp_update();

    // Instancia unica.
    let mutex_name = wide("Local\\PCPulseFps.Rust.SingleInstance");
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 1, mutex_name.as_ptr()) };
    if mutex.is_null() || unsafe { GetLastError() } == 183 {
        if !mutex.is_null() {
            unsafe { CloseHandle(mutex) };
        }
        return;
    }

    unsafe {
        SetProcessDPIAware();
    }
    if !gdi::init() {
        pcpulse::log::error("gdi+", "falha ao iniciar GDI+");
        return;
    }

    let info = hardware::detect_info();
    let cfg = Config::load();
    let active = Arc::new(AtomicBool::new(cfg.overlay_enabled));
    let sensors = hardware::start_collector(active.clone());
    let fps = fps_client::start_client(active.clone());

    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        // Icone oficial embutido no proprio executavel (build.rs/Assets/app.ico).
        // Nao depende de app.ico solto ao lado do exe, que o instalador pequeno
        // nao entrega; sem isso a bandeja caia no icone generico do Windows.
        let exe_path = std::env::current_exe().unwrap_or_else(|_| pcpulse::win::exe_dir().join("PCPulse.exe"));
        let exe_w = wide(&exe_path.to_string_lossy());
        let mut hicon_large: HICON = std::ptr::null_mut();
        let mut hicon_small: HICON = std::ptr::null_mut();
        let extracted = ExtractIconExW(exe_w.as_ptr(), 0, &mut hicon_large, &mut hicon_small, 1);
        let mut hicon = if extracted > 0 && !hicon_small.is_null() {
            hicon_small
        } else if extracted > 0 && !hicon_large.is_null() {
            hicon_large
        } else {
            std::ptr::null_mut()
        };
        if !hicon_large.is_null() && hicon_large != hicon {
            DestroyIcon(hicon_large);
        }
        if hicon.is_null() {
            pcpulse::log::error("icone", "falha ao carregar o icone embutido do executavel");
            hicon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        }

        // Janela oculta da bandeja.
        let tray_cls = wide(TRAY_CLASS);
        let wc_tray = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(tray_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: hicon,
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: tray_cls.as_ptr(),
            hIconSm: hicon,
        };
        RegisterClassExW(&wc_tray);
        let tray_name = wide(APP_NAME);
        let hwnd_tray = CreateWindowExW(0, tray_cls.as_ptr(), tray_name.as_ptr(), WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());

        // Overlay em camada.
        let ov_cls = wide(OVERLAY_CLASS);
        let wc_ov = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(overlay_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: hicon,
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: ov_cls.as_ptr(),
            hIconSm: hicon,
        };
        RegisterClassExW(&wc_ov);
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
        let hwnd_overlay = CreateWindowExW(
            ex,
            ov_cls.as_ptr(),
            tray_name.as_ptr(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );

        let state = Ui {
            cfg,
            hwnd_tray,
            hwnd_overlay,
            hicon,
            sensors,
            info,
            fps,
            fps_smooth: 0.0,
            fps_hist: VecDeque::new(),
            overlay_visible: false,
            hover: false,
            interactive: false,
            mouse_down: false,
            dragging: false,
            drag_start_cursor: POINT { x: 0, y: 0 },
            drag_start_loc: POINT { x: 0, y: 0 },
            loc: None,
            width: 0,
            height: 0,
            close_rect: (0, 0, 0, 0),
            update_version: String::new(),
            pending_update: None,
            update_checking: false,
            update_installing: false,
            last_update_balloon: None,
            last_update_error: String::new(),
            fullscreen_hint_pending: false,
            fullscreen_hint_shown: false,
            active,
            last_render_sig: String::new(),
        };
        let _ = UI.set(Mutex::new(state));
        let start_visible = ui().lock().unwrap().cfg.overlay_enabled;
        let needs_balloon = ui().lock().unwrap().cfg.first_run;
        {
            let mut g = ui().lock().unwrap();
            if start_visible {
                g.show_overlay();
            } else {
                set_tray_tip(hwnd_tray, hicon, false);
            }
            g.cfg.first_run = false;
            g.cfg.save();
        }
        let mut nid = make_nid(hwnd_tray, hicon);
        copy_wide(&mut nid.szTip, if start_visible { "PCPulse FPS - overlay ativo" } else { "PCPulse FPS - overlay oculto" });
        Shell_NotifyIconW(NIM_ADD, &nid);
        set_tray_tip(hwnd_tray, hicon, start_visible);
        if args.iter().any(|a| a == "--updated") {
            tray_balloon(hwnd_tray, hicon, "PCPulse FPS atualizado", &format!("Você está na versão {}.", update::CURRENT));
        } else if args.iter().any(|a| a == "--update-failed") {
            tray_balloon(hwnd_tray, hicon, "Atualização do PCPulse não concluiu", "O programa antigo continua funcionando. Botão direito no ícone > Atualizar agora para tentar de novo.");
        } else if needs_balloon {
            tray_balloon(hwnd_tray, hicon, "PCPulse FPS esta rodando", "Overlay por cima em janela e Sem borda. Tela cheia exclusiva esconde overlay sem injecao. Botao direito no icone abre as opcoes.");
        }
        // Reconhece atualizacao sozinho ao abrir e com o programa ja aberto.
        // Havendo versao nova, avisa na bandeja e espera o clique em atualizar.
        SetTimer(hwnd_tray, TIMER_INIT_UPDATE, 2000, None);
        // PC fica na energia: confere a cada 30 s, leve, aviso quase na hora.
        SetTimer(hwnd_tray, TIMER_REPEAT_UPDATE, 30 * 1000, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = CloseHandle(mutex);
    }
}
