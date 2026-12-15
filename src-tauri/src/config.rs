use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub api_base_url: String,
    pub api_key: String,
    pub model: String,
    pub language: String,
    pub capture_mode: String,
    pub hotkey_solve: String,
    pub hotkey_append: String,
    pub hotkey_toggle: String,
    pub http_port: u16,
    pub extra_instruction: String,
    pub always_on_top: bool,
    pub window_opacity: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            api_base_url: "https://api.openai.com/v1".to_string(),
            api_key: String::new(),
            model: "gpt-4o".to_string(),
            language: "C++".to_string(),
            capture_mode: "active_monitor".to_string(),
            hotkey_solve: "Alt+Shift+S".to_string(),
            hotkey_append: "Alt+Shift+A".to_string(),
            hotkey_toggle: "Alt+Shift+H".to_string(),
            http_port: 18765,
            extra_instruction: String::new(),
            always_on_top: true,
            window_opacity: 0.85,
        }
    }
}

impl AppConfig {
    pub fn clamped_opacity(&self) -> f32 {
        self.window_opacity.clamp(0.15, 1.0)
    }

    /// Returns the user-configured API key, falling back to `OPENAI_API_KEY` from environment.
    pub fn resolved_api_key(&self) -> String {
        let trimmed = self.api_key.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        std::env::var("OPENAI_API_KEY")
            .unwrap_or_default()
            .trim()
            .to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub os: String,
    pub session_type: String,
    pub desktop: String,
    pub global_shortcut_supported: bool,
    pub registered_hotkeys: Vec<String>,
    pub hotkey_warnings: Vec<String>,
    pub http_port: u16,
    pub config_path: String,
    pub has_env_api_key: bool,
}

pub fn config_file_path() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("screen-solver-mvp").join("config.json")
}

pub fn load_config() -> AppConfig {
    let path = config_file_path();
    let Ok(content) = fs::read_to_string(&path) else {
        return AppConfig::default();
    };
    serde_json::from_str::<AppConfig>(&content).unwrap_or_default()
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create config directory {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(cfg).context("Failed to serialize config")?;
    fs::write(&path, json).with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(())
}

pub fn detect_session_type() -> String {
    #[cfg(target_os = "windows")]
    {
        "windows".to_string()
    }
    #[cfg(target_os = "macos")]
    {
        "macos".to_string()
    }
    #[cfg(target_os = "linux")]
    {
        let xdg = std::env::var("XDG_SESSION_TYPE")
            .unwrap_or_default()
            .to_lowercase();
        if xdg == "wayland" || xdg == "x11" {
            return xdg;
        }
        if !std::env::var("WAYLAND_DISPLAY")
            .unwrap_or_default()
            .is_empty()
        {
            return "wayland".to_string();
        }
        if !std::env::var("DISPLAY").unwrap_or_default().is_empty() {
            return "x11".to_string();
        }
        "unknown".to_string()
    }
}

pub fn detect_desktop_env() -> String {
    std::env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| std::env::var("DESKTOP_SESSION"))
        .unwrap_or_else(|_| std::env::consts::OS.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_uses_cpp_and_active_monitor() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.language, "C++");
        assert_eq!(cfg.capture_mode, "active_monitor");
        assert_eq!(cfg.http_port, 18765);
        assert_eq!(cfg.hotkey_solve, "Alt+Shift+S");
        assert!(cfg.always_on_top);
        assert!((cfg.window_opacity - 0.85).abs() < 1e-6);
    }

    #[test]
    fn partial_json_round_trip_preserves_defaults() {
        let partial = r#"{"language": "Python", "model": "gpt-4.1"}"#;
        let parsed: AppConfig = serde_json::from_str(partial).expect("parse partial json");
        assert_eq!(parsed.language, "Python");
        assert_eq!(parsed.model, "gpt-4.1");
        assert_eq!(parsed.api_base_url, "https://api.openai.com/v1");
        assert_eq!(parsed.hotkey_solve, "Alt+Shift+S");

        let serialized = serde_json::to_string(&parsed).expect("serialize");
        let reparsed: AppConfig = serde_json::from_str(&serialized).expect("reparse");
        assert_eq!(parsed, reparsed);
    }
}
