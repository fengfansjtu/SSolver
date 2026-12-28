use crate::i18n::{tr, Lang};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub api_base_url: String,
    pub api_key: String,
    pub model: String,
    /// Optional proxy URL (e.g. `http://127.0.0.1:7897`) for the OpenAI-compatible API backend
    /// (empty = environment variables / system proxy).
    pub api_proxy: String,
    pub language: String,
    pub capture_mode: String,
    pub hotkey_solve: String,
    pub hotkey_append: String,
    pub hotkey_toggle: String,
    /// Toggles mouse click-through. While click-through is on the overlay cannot be clicked at
    /// all, so this hotkey (or `/click-through` on the HTTP API) is the way to turn it back off.
    pub hotkey_click_through: String,
    pub http_port: u16,
    pub extra_instruction: String,
    pub always_on_top: bool,
    pub window_opacity: f32,
    /// When true the overlay ignores all mouse input: clicks and scrolling go to the window below.
    pub click_through: bool,
    /// Shared secret required by the local HTTP control API (`?token=` or `X-SSolver-Token`).
    pub http_token: String,
    /// Model backend provider: `"openai"`, `"agy_cli"`, `"claude_cli"`, or `"codex_cli"`.
    pub provider: String,
    /// Path or command name for local Antigravity CLI (`agy`).
    pub agy_cli_path: String,
    /// Model ID passed to `agy --model`.
    pub agy_model: String,
    /// Optional proxy URL (e.g. `http://127.0.0.1:7897`) passed to local `agy` CLI subprocesses.
    pub agy_proxy: String,
    /// Path or command name for local Claude Code CLI (`claude`).
    pub claude_cli_path: String,
    /// Optional model ID or alias passed to `claude --model` (empty = CLI default).
    pub claude_model: String,
    /// Optional proxy URL (e.g. `http://127.0.0.1:7897`) passed to local `claude` CLI subprocesses.
    pub claude_proxy: String,
    /// Path or command name for local OpenAI Codex CLI (`codex`).
    pub codex_cli_path: String,
    /// Optional model ID passed to `codex exec --model` (empty = CLI default).
    pub codex_model: String,
    /// Optional proxy URL (e.g. `http://127.0.0.1:7897`) passed to local `codex` CLI subprocesses.
    pub codex_proxy: String,
    /// Longest a local CLI backend may take for one answer, in seconds. It is stopped earlier when
    /// it stays silent for half of this.
    pub cli_timeout_secs: u32,
    /// When true on Windows 10 (2004+) / 11, applies `WDA_EXCLUDEFROMCAPTURE` so screenshots and
    /// screen recordings ignore the overlay without needing to hide it.
    pub exclude_from_capture: bool,
    /// Look for a new version at startup and once a day.
    pub check_updates: bool,
    /// Language of the interface and of the answers: `"zh"`, `"en"` or `"auto"` (as the system).
    /// (`language` is the programming language.)
    #[serde(default = "ui_language_before_the_setting")]
    pub ui_language: String,
}

/// For the config files of releases that only spoke Chinese: whoever used those should not find
/// another language after an update because of the system's.
fn ui_language_before_the_setting() -> String {
    "zh".to_string()
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            api_base_url: "https://api.openai.com/v1".to_string(),
            api_key: String::new(),
            model: "gpt-4o".to_string(),
            api_proxy: String::new(),
            language: "C++".to_string(),
            capture_mode: "active_monitor".to_string(),
            hotkey_solve: "Alt+Shift+S".to_string(),
            hotkey_append: "Alt+Shift+A".to_string(),
            hotkey_toggle: "Alt+Shift+H".to_string(),
            hotkey_click_through: "Alt+Shift+T".to_string(),
            http_port: 18765,
            extra_instruction: String::new(),
            always_on_top: true,
            window_opacity: 0.85,
            click_through: false,
            http_token: String::new(),
            provider: "openai".to_string(),
            agy_cli_path: "agy".to_string(),
            agy_model: "gemini-4-hydrogen-medium".to_string(),
            agy_proxy: String::new(),
            claude_cli_path: "claude".to_string(),
            claude_model: String::new(),
            claude_proxy: String::new(),
            codex_cli_path: "codex".to_string(),
            codex_model: String::new(),
            codex_proxy: String::new(),
            cli_timeout_secs: 600,
            exclude_from_capture: true,
            check_updates: true,
            ui_language: "auto".to_string(),
        }
    }
}

impl AppConfig {
    pub fn ui_lang(&self) -> Lang {
        Lang::from_setting(&self.ui_language)
    }

    /// The proxy entered for the backend in use.
    pub fn active_proxy(&self) -> &str {
        match self.provider.as_str() {
            "agy_cli" => &self.agy_proxy,
            "claude_cli" => &self.claude_proxy,
            "codex_cli" => &self.codex_proxy,
            _ => &self.api_proxy,
        }
    }

    /// Fills in a random HTTP API token when none is configured. Returns true if one was generated.
    pub fn ensure_http_token(&mut self) -> bool {
        if self.http_token.trim().len() >= 16 {
            return false;
        }
        self.http_token = generate_token();
        true
    }

    /// Replaces port 0, with which the HTTP API would be at a different port after every start.
    pub fn ensure_http_port(&mut self) {
        if self.http_port == 0 {
            self.http_port = Self::default().http_port;
        }
    }

    pub fn clamped_opacity(&self) -> f32 {
        self.window_opacity.clamp(0.15, 1.0)
    }

    pub fn clamped_cli_timeout_secs(&self) -> u32 {
        self.cli_timeout_secs.clamp(60, 3600)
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
    /// What the hotkeys that work are for: `solve`, `append`, `toggle`, `click_through`.
    pub registered_hotkeys: Vec<String>,
    pub hotkey_warnings: Vec<String>,
    /// Port the local HTTP API listens on, which is not the configured one until a restart; None if
    /// it could not be opened.
    pub http_port: Option<u16>,
    pub config_path: String,
    pub has_env_api_key: bool,
    /// Set when the config file could not be read or parsed at startup.
    pub config_warning: Option<String>,
    pub agy_available: bool,
    pub agy_resolved_path: Option<String>,
    pub claude_available: bool,
    pub claude_resolved_path: Option<String>,
    pub codex_available: bool,
    pub codex_resolved_path: Option<String>,
    /// The language in use, `"zh"` or `"en"`: what the `ui_language` setting comes down to.
    pub ui_language: String,
}

/// 128-bit hex token. `RandomState` keys are seeded from the OS RNG, which is plenty for a
/// localhost CSRF guard and avoids pulling in an extra crate.
pub fn generate_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut out = String::with_capacity(32);
    for salt in 0u64..2 {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(nanos);
        h.write_u32(std::process::id());
        h.write_u64(salt);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

pub fn config_file_path() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("ssolver").join("config.json")
}

/// Config directories of earlier releases, newest first: v0.1.3 shipped under the misspelled name
/// "ssovler", and before that the app was "screen-solver-mvp".
const LEGACY_CONFIG_DIRS: [&str; 2] = ["ssovler", "screen-solver-mvp"];

/// The file to read at startup: the current one if it exists, else the newest legacy one that
/// does (saves always go to the current path, so the user's settings move over on first save).
fn startup_config_path(base: &Path) -> PathBuf {
    let current = base.join("ssolver").join("config.json");
    if current.exists() {
        return current;
    }
    LEGACY_CONFIG_DIRS
        .iter()
        .map(|dir| base.join(dir).join("config.json"))
        .find(|p| p.exists())
        .unwrap_or(current)
}

/// Result of reading the config file at startup.
#[derive(Debug)]
pub struct LoadedConfig {
    pub config: AppConfig,
    /// Shown to the user when the file was unreadable or partly invalid.
    pub warning: Option<String>,
    /// False when the file exists but could not be read (and so could not be backed up): automatic
    /// saves are then skipped so the original is never overwritten behind the user's back.
    pub persist: bool,
}

pub fn load_config() -> LoadedConfig {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    load_config_from(&startup_config_path(&base))
}

pub fn load_config_from(path: &Path) -> LoadedConfig {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        // First launch: defaults, and it is fine to create the file.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return LoadedConfig {
                config: AppConfig::default(),
                warning: None,
                persist: true,
            };
        }
        Err(e) => {
            let config = AppConfig::default();
            return LoadedConfig {
                warning: Some(tr!(
                    in config.ui_lang(),
                    "读取配置文件 {} 失败（{e}），本次以默认设置运行。在你手动「保存配置」之前不会写回该文件，以免覆盖原配置。",
                    "Could not read the config file {} ({e}), so SSolver is running with the default settings. The file will not be written until you click \"Save\" in the settings, so that it is not overwritten by accident.",
                    path.display()
                )),
                config,
                persist: false,
            };
        }
    };

    let text = String::from_utf8_lossy(&bytes);
    // Some Windows editors save UTF-8 with a byte order mark, which serde_json rejects.
    let text = text.trim_start_matches('\u{feff}');
    let parse_err = match serde_json::from_str::<AppConfig>(text) {
        Ok(cfg) => {
            return LoadedConfig {
                config: cfg,
                warning: None,
                persist: true,
            }
        }
        Err(e) => e,
    };

    // Parse failure: keep a byte-exact backup, then recover every field that is still valid.
    let backup = backup_path(path);
    let (config, dropped) = salvage_config(text);
    let lang = config.ui_lang();
    match write_private(&backup, &bytes) {
        Ok(()) => {
            // The original is safe in the backup, so write the repaired config back once: the next
            // launch then reads a valid file instead of backing up and warning all over again.
            let repaired = match save_config_to(path, &config) {
                Ok(()) => String::new(),
                Err(e) => tr!(
                    in lang,
                    "（写回修复后的配置失败：{e:#}，下次启动仍会提示）",
                    " (Could not write the repaired config back: {e:#}. This message will come up again at the next start.)"
                ),
            };
            let dropped = match dropped {
                Dropped::Everything => tr!(
                    in lang,
                    "全部（文件不是有效的 JSON 对象）",
                    "all of them (the file is not a valid JSON object)"
                ),
                Dropped::Fields(names) if names.is_empty() => lang.pick("无", "none").to_string(),
                Dropped::Fields(names) => names.join(lang.pick("、", ", ")),
            };
            LoadedConfig {
                config,
                warning: Some(tr!(
                    in lang,
                    "配置文件解析失败（{parse_err}）。原文件已备份到 {}；已保留可识别的设置，以下字段恢复为默认值：{dropped}{repaired}",
                    "Could not parse the config file ({parse_err}). The original was backed up to {}. All settings that could be read were kept; these were reset to their defaults: {dropped}{repaired}",
                    backup.display()
                )),
                persist: true,
            }
        }
        Err(e) => LoadedConfig {
            config,
            warning: Some(tr!(
                in lang,
                "配置文件解析失败（{parse_err}），且备份到 {} 失败（{e}）。本次不会自动写回配置文件。",
                "Could not parse the config file ({parse_err}) or back it up to {} ({e}). It will not be written automatically this time.",
                backup.display()
            )),
            persist: false,
        },
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "config.json".to_string());
    path.with_file_name(format!("{name}.broken-{secs}.bak"))
}

/// The settings of a broken config file that could not be kept.
#[derive(Debug, PartialEq)]
pub enum Dropped {
    Everything,
    Fields(Vec<String>),
}

/// Starts from the defaults and applies each top-level field of `text` that still deserializes,
/// so one bad value (e.g. `"http_port": "abc"`) does not wipe the API key, model and language.
/// Returns the recovered config and the names of the fields that had to be dropped.
pub fn salvage_config(text: &str) -> (AppConfig, Dropped) {
    use serde_json::Value;
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(text) else {
        return (AppConfig::default(), Dropped::Everything);
    };
    let mut defaults = AppConfig::default();
    if !fields.contains_key("ui_language") {
        defaults.ui_language = ui_language_before_the_setting();
    }
    let mut merged = serde_json::to_value(defaults).unwrap_or(Value::Null);
    let mut dropped = Vec::new();
    for (key, value) in fields {
        let mut trial = merged.clone();
        if let Value::Object(map) = &mut trial {
            map.insert(key.clone(), value);
        }
        if serde_json::from_value::<AppConfig>(trial.clone()).is_ok() {
            merged = trial;
        } else {
            dropped.push(key);
        }
    }
    let config = serde_json::from_value(merged).unwrap_or_default();
    (config, Dropped::Fields(dropped))
}

/// Writes a file only the current user can read (on Unix; on Windows the user's profile already is),
/// even if one with wider permissions is already there.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    save_config_to(&config_file_path(), cfg)
}

/// Atomic save: write a sibling temp file, flush it, then rename over the target, so a crash or
/// a concurrent reader never sees a half-written config. The file holds the API key, so it is
/// created owner-only on Unix.
pub fn save_config_to(path: &Path, cfg: &AppConfig) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create config directory {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(cfg).context("Failed to serialize config")?;
    let tmp = path.with_extension("json.tmp");
    write_private(&tmp, json.as_bytes())
        .with_context(|| format!("Failed to write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("Failed to replace {}", path.display()))?;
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

    #[cfg(unix)]
    #[test]
    fn private_files_do_not_keep_wider_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("private");
        let path = dir.join("config.json.tmp");
        fs::write(&path, "left over from a crash").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"secret").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"secret");
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_config_uses_cpp_and_active_monitor() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.language, "C++");
        assert_eq!(cfg.capture_mode, "active_monitor");
        assert_eq!(cfg.http_port, 18765);
        assert_eq!(cfg.hotkey_solve, "Alt+Shift+S");
        assert!(cfg.always_on_top);
        assert!(!cfg.click_through);
        assert_eq!(cfg.hotkey_click_through, "Alt+Shift+T");
        assert!((cfg.window_opacity - 0.85).abs() < 1e-6);
        assert_eq!(cfg.provider, "openai");
        assert_eq!(cfg.agy_cli_path, "agy");
        assert_eq!(cfg.agy_model, "gemini-4-hydrogen-medium");
        assert!(cfg.agy_proxy.is_empty());
        assert_eq!(cfg.claude_cli_path, "claude");
        assert!(cfg.claude_model.is_empty());
        assert!(cfg.claude_proxy.is_empty());
        assert_eq!(cfg.codex_cli_path, "codex");
        assert!(cfg.codex_model.is_empty());
        assert!(cfg.codex_proxy.is_empty());
        assert_eq!(cfg.cli_timeout_secs, 600);
        assert!(cfg.exclude_from_capture);
        assert!(cfg.check_updates);
    }

    #[test]
    fn configs_from_before_the_language_setting_stay_chinese() {
        assert_eq!(AppConfig::default().ui_language, "auto");
        let load = |text: &str| {
            let dir = temp_dir("language");
            let path = dir.join("config.json");
            fs::write(&path, text).unwrap();
            let config = load_config_from(&path).config;
            let _ = fs::remove_dir_all(&dir);
            config.ui_language
        };
        assert_eq!(load(r#"{"model":"m"}"#), "zh");
        assert_eq!(load(r#"{"model":"m","ui_language":"auto"}"#), "auto");
        assert_eq!(load(r#"{"model":"m","ui_language":"en"}"#), "en");
        // The same if another field has to be repaired.
        assert_eq!(load(r#"{"http_port":"abc"}"#), "zh");
        assert_eq!(load(r#"{"http_port":"abc","ui_language":"en"}"#), "en");
        // Nothing to go by.
        assert_eq!(load(r#"{"ui_language":123}"#), "auto");
        assert_eq!(load("not json"), "auto");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ssolver-test-{tag}-{}-{}",
            std::process::id(),
            generate_token()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn salvage_keeps_valid_fields_when_one_is_bad() {
        let text = r#"{"language":"Python","model":"local","http_port":"oops","api_key":"sk-x"}"#;
        let (cfg, dropped) = salvage_config(text);
        assert_eq!(cfg.language, "Python");
        assert_eq!(cfg.model, "local");
        assert_eq!(cfg.api_key, "sk-x");
        assert_eq!(cfg.http_port, 18765);
        assert_eq!(dropped, Dropped::Fields(vec!["http_port".to_string()]));
    }

    #[test]
    fn corrupt_config_is_backed_up_and_salvaged() {
        let dir = temp_dir("corrupt");
        let path = dir.join("config.json");
        let original = r#"{"language":"Python","model":"local","http_port":"oops"}"#;
        fs::write(&path, original).unwrap();

        let loaded = load_config_from(&path);
        assert!(loaded.persist);
        assert_eq!(loaded.config.language, "Python");
        assert_eq!(loaded.config.model, "local");
        assert!(loaded.warning.as_deref().unwrap().contains("http_port"));

        let backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".broken-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(backups[0].path()).unwrap(), original);
        #[cfg(unix)]
        {
            // It holds the API key just like the config itself.
            use std::os::unix::fs::PermissionsExt;
            let mode = backups[0].metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn byte_order_mark_does_not_reset_the_config() {
        let dir = temp_dir("bom");
        let path = dir.join("config.json");
        fs::write(&path, "\u{feff}{\"api_key\":\"sk-x\",\"language\":\"Go\"}").unwrap();
        let loaded = load_config_from(&path);
        assert!(loaded.warning.is_none(), "{:?}", loaded.warning);
        assert_eq!(loaded.config.api_key, "sk-x");
        assert_eq!(loaded.config.language, "Go");

        // A bad field next to the mark must not cost the valid ones either.
        fs::write(
            &path,
            "\u{feff}{\"api_key\":\"sk-x\",\"http_port\":\"oops\"}",
        )
        .unwrap();
        let loaded = load_config_from(&path);
        assert!(loaded.warning.as_deref().unwrap().contains("http_port"));
        assert_eq!(loaded.config.api_key, "sk-x");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_prefers_current_config_then_newest_legacy_dir() {
        let base = temp_dir("legacy-dirs");
        let write = |dir: &str| {
            fs::create_dir_all(base.join(dir)).unwrap();
            fs::write(base.join(dir).join("config.json"), "{}").unwrap();
        };
        assert_eq!(
            startup_config_path(&base),
            base.join("ssolver").join("config.json")
        );
        write("screen-solver-mvp");
        assert!(startup_config_path(&base).starts_with(base.join("screen-solver-mvp")));
        write("ssovler");
        assert!(startup_config_path(&base).starts_with(base.join("ssovler")));
        write("ssolver");
        assert!(startup_config_path(&base).starts_with(base.join("ssolver")));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn repaired_config_is_written_back_so_the_next_launch_is_clean() {
        let dir = temp_dir("repair-once");
        let path = dir.join("config.json");
        let original = r#"{"language":"Python","http_token":"abc123","http_port":"oops"}"#;
        fs::write(&path, original).unwrap();

        let first = load_config_from(&path);
        assert!(first.warning.is_some());

        let second = load_config_from(&path);
        assert!(second.warning.is_none(), "{:?}", second.warning);
        assert_eq!(second.config.language, "Python");
        assert_eq!(second.config.http_token, "abc123");
        assert_eq!(second.config.http_port, AppConfig::default().http_port);

        let backups = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".broken-"))
            .count();
        assert_eq!(backups, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_config_is_first_launch() {
        let dir = temp_dir("missing");
        let loaded = load_config_from(&dir.join("config.json"));
        assert!(loaded.persist && loaded.warning.is_none());
        assert_eq!(loaded.config, AppConfig::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_save_round_trips_and_leaves_no_temp_file() {
        let dir = temp_dir("save");
        let path = dir.join("config.json");
        let cfg = AppConfig {
            language: "Go".into(),
            ..AppConfig::default()
        };
        save_config_to(&path, &cfg).unwrap();
        save_config_to(&path, &cfg).unwrap();
        let loaded = load_config_from(&path);
        assert_eq!(loaded.config, cfg);
        assert!(!path.with_extension("json.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_zero_is_replaced() {
        let port_after = |http_port| {
            let mut cfg = AppConfig {
                http_port,
                ..AppConfig::default()
            };
            cfg.ensure_http_port();
            cfg.http_port
        };
        assert_eq!(port_after(0), 18765);
        assert_eq!(port_after(20000), 20000);
    }

    #[test]
    fn ensure_http_token_generates_once() {
        let mut cfg = AppConfig::default();
        assert!(cfg.ensure_http_token());
        assert_eq!(cfg.http_token.len(), 32);
        assert!(cfg.http_token.chars().all(|c| c.is_ascii_hexdigit()));
        let first = cfg.http_token.clone();
        assert!(!cfg.ensure_http_token());
        assert_eq!(cfg.http_token, first);
        assert_ne!(generate_token(), generate_token());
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
