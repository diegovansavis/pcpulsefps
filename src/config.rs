//! Configuracao local do app (sem dados pessoais).

use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub overlay_enabled: bool,
    /// Quando true, o overlay nunca captura o mouse (clique sempre atravessa).
    pub locked: bool,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub first_run: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            overlay_enabled: true,
            locked: false,
            x: None,
            y: None,
            first_run: true,
        }
    }
}

fn path() -> PathBuf {
    crate::win::data_dir().join("settings.ini")
}

impl Config {
    pub fn load() -> Self {
        let mut c = Config::default();
        let p = path();
        let Ok(text) = fs::read_to_string(&p) else {
            return c;
        };
        c.first_run = false;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let k = k.trim();
            let v = v.trim();
            match k {
                "overlay_enabled" => c.overlay_enabled = v != "0",
                "locked" => c.locked = v == "1",
                "x" => c.x = v.parse().ok(),
                "y" => c.y = v.parse().ok(),
                _ => {}
            }
        }
        c
    }

    pub fn save(&self) {
        let dir = crate::win::data_dir();
        let _ = fs::create_dir_all(&dir);
        let text = format!(
            "overlay_enabled={}\r\nlocked={}\r\nx={}\r\ny={}\r\n",
            if self.overlay_enabled { 1 } else { 0 },
            if self.locked { 1 } else { 0 },
            self.x.map(|v| v.to_string()).unwrap_or_default(),
            self.y.map(|v| v.to_string()).unwrap_or_default(),
        );
        let _ = fs::write(path(), text);
    }
}
