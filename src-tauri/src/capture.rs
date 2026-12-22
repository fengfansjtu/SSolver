#[cfg(target_os = "linux")]
use crate::cli_process::PrivateTempDir;
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::DynamicImage;
#[cfg(any(target_os = "linux", test))]
use image::RgbImage;
use serde::{Deserialize, Serialize};
use std::io::Cursor;

const MAX_LONG_EDGE: u32 = 1920;
const JPEG_QUALITY: u8 = 85;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedImage {
    pub data_url: String,
    pub width: u32,
    pub height: u32,
    pub monitor_label: String,
}

/// Captures the active monitor (or all monitors) and encodes it as a JPEG data URL.
pub fn capture_screen(capture_mode: &str) -> Result<CapturedImage> {
    let (img, monitor_label) = capture_platform_image(capture_mode)?;
    encode_captured_image(img, monitor_label)
}

fn encode_captured_image(mut img: DynamicImage, monitor_label: String) -> Result<CapturedImage> {
    let (w, h) = (img.width(), img.height());
    let max_dim = w.max(h);
    if max_dim > MAX_LONG_EDGE {
        let scale = MAX_LONG_EDGE as f64 / max_dim as f64;
        let new_w = ((w as f64) * scale).round().max(1.0) as u32;
        let new_h = ((h as f64) * scale).round().max(1.0) as u32;
        img = img.resize_exact(new_w, new_h, FilterType::Triangle);
    }

    let rgb = img.to_rgb8();
    let final_w = rgb.width();
    let final_h = rgb.height();

    let mut jpeg_bytes = Vec::with_capacity((final_w * final_h / 4) as usize);
    {
        let mut cursor = Cursor::new(&mut jpeg_bytes);
        let mut encoder = JpegEncoder::new_with_quality(&mut cursor, JPEG_QUALITY);
        encoder
            .encode_image(&rgb)
            .context("Failed to encode screenshot as JPEG")?;
    }

    let encoded = BASE64.encode(&jpeg_bytes);
    Ok(CapturedImage {
        data_url: format!("data:image/jpeg;base64,{encoded}"),
        width: final_w,
        height: final_h,
        monitor_label,
    })
}

#[cfg(target_os = "linux")]
fn capture_platform_image(capture_mode: &str) -> Result<(DynamicImage, String)> {
    let session = crate::config::detect_session_type();
    if session == "wayland" {
        if let Ok(res) = capture_linux_wayland_cli(capture_mode) {
            return Ok(res);
        }
        // If XWayland DISPLAY is available, try X11 as last resort before failing
        if !std::env::var("DISPLAY").unwrap_or_default().is_empty() {
            if let Ok(res) = capture_linux_x11(capture_mode) {
                return Ok(res);
            }
        }
        return Err(anyhow!(
            "Wayland 截屏失败：请安装 grim（wlroots/Hyprland/Sway）、spectacle（KDE）或 gnome-screenshot（GNOME）"
        ));
    }

    match capture_linux_x11(capture_mode) {
        Ok(res) => Ok(res),
        Err(x11_err) => capture_linux_cli_fallback()
            .with_context(|| format!("X11 截屏失败 ({x11_err:#}) 且命令行兜底截屏也失败")),
    }
}

/// Extracts one colour channel of an X11 pixel as 8 bits. Screens with 10 bits per channel
/// (depth 30) need scaling: keeping only the low byte turns their colours into noise.
#[cfg(any(target_os = "linux", test))]
fn x11_channel(raw: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max = mask >> shift;
    let value = (raw & mask) >> shift;
    if max == 255 {
        value as u8
    } else {
        ((u64::from(value) * 255 + u64::from(max) / 2) / u64::from(max)) as u8
    }
}

#[cfg(target_os = "linux")]
fn capture_linux_x11(capture_mode: &str) -> Result<(DynamicImage, String)> {
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as RandrExt;
    use x11rb::protocol::xproto::{ConnectionExt as XprotoExt, ImageFormat, Visualtype};

    let (conn, screen_num) =
        x11rb::connect(None).context("Unable to connect to X11 display server")?;
    let setup = conn.setup();
    let screen = setup
        .roots
        .get(screen_num)
        .ok_or_else(|| anyhow!("Missing X11 screen #{screen_num}"))?;
    let root = screen.root;
    let screen_w = screen.width_in_pixels as i32;
    let screen_h = screen.height_in_pixels as i32;

    let mut target_x: i32 = 0;
    let mut target_y: i32 = 0;
    let mut target_w: i32 = screen_w;
    let mut target_h: i32 = screen_h;
    let mut monitor_label = format!("X11 Full ({screen_w}x{screen_h})");

    if capture_mode != "all_monitors" {
        if let (Ok(ptr_cookie), Ok(mon_cookie)) = (
            conn.query_pointer(root),
            conn.randr_get_monitors(root, true),
        ) {
            if let (Ok(ptr), Ok(monitors)) = (ptr_cookie.reply(), mon_cookie.reply()) {
                let cx = ptr.root_x as i32;
                let cy = ptr.root_y as i32;
                let chosen = monitors
                    .monitors
                    .iter()
                    .find(|m| {
                        let mx = m.x as i32;
                        let my = m.y as i32;
                        let mw = m.width as i32;
                        let mh = m.height as i32;
                        cx >= mx && cx < mx + mw && cy >= my && cy < my + mh
                    })
                    .or_else(|| monitors.monitors.iter().find(|m| m.primary))
                    .or_else(|| monitors.monitors.first());

                if let Some(mon) = chosen {
                    target_x = (mon.x as i32).clamp(0, screen_w.saturating_sub(1));
                    target_y = (mon.y as i32).clamp(0, screen_h.saturating_sub(1));
                    target_w = (mon.width as i32).min(screen_w - target_x).max(1);
                    target_h = (mon.height as i32).min(screen_h - target_y).max(1);

                    let atom_name = conn
                        .get_atom_name(mon.name)
                        .ok()
                        .and_then(|c| c.reply().ok())
                        .map(|r| String::from_utf8_lossy(&r.name).to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Monitor".to_string());
                    monitor_label = format!("{atom_name} ({target_w}x{target_h})");
                }
            }
        }
    }

    let img_reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            root,
            target_x as i16,
            target_y as i16,
            target_w as u16,
            target_h as u16,
            !0,
        )
        .context("X11 get_image request failed")?
        .reply()
        .context("X11 get_image reply failed")?;

    let visual: Option<&Visualtype> = screen
        .allowed_depths
        .iter()
        .find_map(|d| d.visuals.iter().find(|v| v.visual_id == screen.root_visual));

    let (r_mask, g_mask, b_mask) = visual
        .map(|v| (v.red_mask, v.green_mask, v.blue_mask))
        .unwrap_or((0x00FF_0000, 0x0000_FF00, 0x0000_00FF));

    let width = target_w as u32;
    let height = target_h as u32;
    let pixel_count = (width as usize) * (height as usize);
    let data = &img_reply.data;
    if pixel_count == 0 {
        return Err(anyhow!("Captured region has zero area"));
    }

    let bpp = data.len() / pixel_count;
    let mut rgb = RgbImage::new(width, height);
    let big_endian_image = setup.image_byte_order == x11rb::protocol::xproto::ImageOrder::MSB_FIRST;

    if bpp == 4 {
        for (i, pixel) in rgb.pixels_mut().enumerate() {
            let off = i * 4;
            let raw = if big_endian_image {
                u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
            } else {
                u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
            };
            *pixel = image::Rgb([
                x11_channel(raw, r_mask),
                x11_channel(raw, g_mask),
                x11_channel(raw, b_mask),
            ]);
        }
    } else if bpp == 3 {
        for (i, pixel) in rgb.pixels_mut().enumerate() {
            let off = i * 3;
            // Common 24-bit BGRX packed in little-endian X11
            *pixel = image::Rgb([data[off + 2], data[off + 1], data[off]]);
        }
    } else {
        return Err(anyhow!(
            "Unsupported X11 pixel stride: {bpp} bytes/pixel (depth {})",
            img_reply.depth
        ));
    }

    Ok((DynamicImage::ImageRgb8(rgb), monitor_label))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_focused_wayland_output(json: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(json).ok()?;
    let arr = val.as_array()?;
    arr.iter()
        .find(|item| item.get("focused").and_then(|v| v.as_bool()) == Some(true))
        .and_then(|item| item.get("name").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(target_os = "linux")]
fn detect_wayland_focused_output() -> Option<String> {
    for (cmd, args) in [
        ("hyprctl", &["monitors", "-j"][..]),
        ("swaymsg", &["-t", "get_outputs"][..]),
    ] {
        if let Ok(out) = std::process::Command::new(cmd).args(args).output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(name) = parse_focused_wayland_output(&text) {
                    return Some(name);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn capture_linux_wayland_cli(capture_mode: &str) -> Result<(DynamicImage, String)> {
    let tmp_dir = PrivateTempDir::create("wayland")?;
    let tmp_path = temp_png_path(&tmp_dir);
    let mut candidates: Vec<(&str, Vec<String>)> = Vec::new();

    if capture_mode != "all_monitors" {
        if let Some(output_name) = detect_wayland_focused_output() {
            candidates.push(("grim", vec!["-o".into(), output_name, tmp_path.clone()]));
        }
        candidates.push(("grim", vec![tmp_path.clone()]));
        candidates.push((
            "spectacle",
            vec![
                "-b".into(),
                "-n".into(),
                "-m".into(),
                "-o".into(),
                tmp_path.clone(),
            ],
        ));
        candidates.push(("gnome-screenshot", vec!["-f".into(), tmp_path.clone()]));
    } else {
        candidates.push(("grim", vec![tmp_path.clone()]));
        candidates.push((
            "spectacle",
            vec![
                "-b".into(),
                "-n".into(),
                "-f".into(),
                "-o".into(),
                tmp_path.clone(),
            ],
        ));
        candidates.push(("gnome-screenshot", vec!["-f".into(), tmp_path.clone()]));
    }

    run_cli_capture_candidates(&candidates, &tmp_path)
}

#[cfg(target_os = "linux")]
fn capture_linux_cli_fallback() -> Result<(DynamicImage, String)> {
    let tmp_dir = PrivateTempDir::create("x11_fallback")?;
    let tmp_path = temp_png_path(&tmp_dir);
    let candidates: [(&str, Vec<String>); 3] = [
        (
            "import",
            vec!["-window".into(), "root".into(), tmp_path.clone()],
        ),
        ("gnome-screenshot", vec!["-f".into(), tmp_path.clone()]),
        ("scrot", vec![tmp_path.clone()]),
    ];

    run_cli_capture_candidates(&candidates, &tmp_path)
}

#[cfg(target_os = "linux")]
fn temp_png_path(dir: &PrivateTempDir) -> String {
    dir.path().join("screen.png").to_string_lossy().to_string()
}

#[cfg(target_os = "linux")]
fn run_cli_capture_candidates(
    candidates: &[(&str, Vec<String>)],
    tmp_path: &str,
) -> Result<(DynamicImage, String)> {
    let mut errors = Vec::new();
    for (cmd, args) in candidates {
        let status = std::process::Command::new(cmd).args(args).output();
        match status {
            Ok(out) if out.status.success() => {
                let bytes = std::fs::read(tmp_path);
                let _ = std::fs::remove_file(tmp_path);
                if let Ok(data) = bytes {
                    let img = image::load_from_memory(&data)
                        .with_context(|| format!("Failed to decode PNG produced by {cmd}"))?;
                    let label = format!("{cmd} ({}x{})", img.width(), img.height());
                    return Ok((img, label));
                }
            }
            Ok(out) => {
                let _ = std::fs::remove_file(tmp_path);
                let stderr = String::from_utf8_lossy(&out.stderr);
                errors.push(format!(
                    "{cmd}: exit {:?} ({})",
                    out.status.code(),
                    stderr.trim()
                ));
            }
            Err(e) => {
                errors.push(format!("{cmd}: {e}"));
            }
        }
    }
    Err(anyhow!(
        "No screenshot CLI succeeded: {}",
        errors.join("; ")
    ))
}

#[cfg(target_os = "windows")]
fn capture_platform_image(capture_mode: &str) -> Result<(DynamicImage, String)> {
    use image::{imageops, RgbaImage};
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    use xcap::Monitor;

    /// xcap 0.8 returns `XCapResult` from every geometry getter; read them once up front so a
    /// monitor whose geometry cannot be queried is skipped instead of failing the whole capture.
    struct MonitorGeom {
        monitor: Monitor,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        primary: bool,
    }

    fn rgba_from_capture(cap: xcap::image::RgbaImage) -> Result<RgbaImage> {
        let (w, h) = (cap.width(), cap.height());
        RgbaImage::from_raw(w, h, cap.into_raw())
            .ok_or_else(|| anyhow!("Invalid RGBA buffer dimensions"))
    }

    let monitors: Vec<MonitorGeom> = Monitor::all()
        .context("Failed to enumerate Windows monitors")?
        .into_iter()
        .filter_map(|m| {
            Some(MonitorGeom {
                x: m.x().ok()?,
                y: m.y().ok()?,
                width: m.width().ok()?,
                height: m.height().ok()?,
                primary: m.is_primary().unwrap_or(false),
                monitor: m,
            })
        })
        .collect();
    if monitors.is_empty() {
        return Err(anyhow!("No monitors detected"));
    }

    if capture_mode == "all_monitors" && monitors.len() > 1 {
        let min_x = monitors.iter().map(|m| m.x).min().unwrap_or(0);
        let min_y = monitors.iter().map(|m| m.y).min().unwrap_or(0);
        let max_x = monitors
            .iter()
            .map(|m| m.x + m.width as i32)
            .max()
            .unwrap_or(0);
        let max_y = monitors
            .iter()
            .map(|m| m.y + m.height as i32)
            .max()
            .unwrap_or(0);
        let canvas_w = (max_x - min_x).max(1) as u32;
        let canvas_h = (max_y - min_y).max(1) as u32;
        let mut canvas = RgbaImage::new(canvas_w, canvas_h);

        for m in &monitors {
            let cap = m
                .monitor
                .capture_image()
                .context("Failed to capture monitor")?;
            let sub = rgba_from_capture(cap)?;
            imageops::overlay(
                &mut canvas,
                &sub,
                (m.x - min_x) as i64,
                (m.y - min_y) as i64,
            );
        }
        let label = format!("All Monitors ({canvas_w}x{canvas_h})");
        return Ok((DynamicImage::ImageRgba8(canvas), label));
    }

    let mut pt = POINT { x: 0, y: 0 };
    let has_cursor = unsafe { GetCursorPos(&mut pt) != 0 };
    let under_cursor = |m: &&MonitorGeom| {
        pt.x >= m.x && pt.x < m.x + m.width as i32 && pt.y >= m.y && pt.y < m.y + m.height as i32
    };

    let chosen = monitors
        .iter()
        .find(|m| has_cursor && under_cursor(m))
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first())
        .ok_or_else(|| anyhow!("No monitor available to capture"))?;

    let cap = chosen
        .monitor
        .capture_image()
        .context("Failed to capture target Windows monitor")?;
    let rgba = rgba_from_capture(cap)?;
    let (w, h) = (rgba.width(), rgba.height());
    let name = chosen
        .monitor
        .name()
        .unwrap_or_else(|_| "Monitor".to_string());
    let label = format!("{name} ({w}x{h})");
    Ok((DynamicImage::ImageRgba8(rgba), label))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn capture_platform_image(_capture_mode: &str) -> Result<(DynamicImage, String)> {
    Err(anyhow!("Unsupported OS for screen capture"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_captured_image_downscales_and_encodes_jpeg() {
        let large = DynamicImage::ImageRgb8(RgbImage::new(3840, 2160));
        let res = encode_captured_image(large, "TestMon".to_string()).expect("encode jpeg");
        assert!(res.data_url.starts_with("data:image/jpeg;base64,"));
        assert_eq!(res.width, 1920);
        assert_eq!(res.height, 1080);
        assert_eq!(res.monitor_label, "TestMon");
    }

    #[test]
    fn x11_channels_scale_to_eight_bits() {
        let rgb = |raw, masks: [u32; 3]| masks.map(|m| x11_channel(raw, m));

        let depth24 = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF];
        assert_eq!(rgb(0x0012_80FE, depth24), [0x12, 0x80, 0xFE]);

        let depth30 = [0x3FF0_0000, 0x000F_FC00, 0x0000_03FF];
        assert_eq!(rgb(0x3FFF_FFFF, depth30), [255, 255, 255]);
        assert_eq!(rgb(0, depth30), [0, 0, 0]);
        // Red at full, green at half, blue at a quarter of the 10-bit range.
        assert_eq!(
            rgb((1023 << 20) | (512 << 10) | 256, depth30),
            [255, 128, 64]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_linux_x11_capture_succeeds_when_display_present() {
        if std::env::var("DISPLAY").unwrap_or_default().is_empty() {
            return;
        }
        let res = capture_screen("active_monitor").expect("live x11 capture should succeed");
        assert!(res.data_url.starts_with("data:image/jpeg;base64,"));
        assert!(res.width > 0 && res.height > 0);
        assert!(!res.monitor_label.is_empty());
    }

    #[test]
    fn parse_focused_wayland_output_finds_hyprland_and_sway_monitor() {
        let hypr = r#"[
            {"name": "eDP-1", "focused": false},
            {"name": "DP-2", "focused": true}
        ]"#;
        assert_eq!(parse_focused_wayland_output(hypr), Some("DP-2".into()));

        let sway = r#"[
            {"name": "HDMI-A-1", "focused": true, "active": true},
            {"name": "eDP-1", "focused": false, "active": true}
        ]"#;
        assert_eq!(parse_focused_wayland_output(sway), Some("HDMI-A-1".into()));

        assert_eq!(parse_focused_wayland_output("invalid"), None);
    }
}
