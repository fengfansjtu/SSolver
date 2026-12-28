#[cfg(target_os = "linux")]
use crate::cli_process::{PrivateTempDir, ProcessTree};
#[cfg(target_os = "linux")]
use crate::i18n::tr;
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, RgbImage};
use serde::Serialize;
use std::io::Cursor;
#[cfg(target_os = "linux")]
use std::time::Duration;

/// Screenshots are scaled down until they fit one of these edges: 1920 px wide for ordinary
/// monitors, 1080 px high for ultrawide ones and for several monitors in one picture, whose text
/// would become unreadable at a width of 1920.
const MAX_LONG_EDGE: u32 = 1920;
const MAX_SHORT_EDGE: u32 = 1080;
/// Absolute limit, whatever the shape.
const MAX_ANY_EDGE: u32 = 3840;
const JPEG_QUALITY: u8 = 85;

/// The UI shows screenshots at 44x28 CSS pixels; this still covers that on a 3x display.
const THUMB_WIDTH: u32 = 132;
const THUMB_HEIGHT: u32 = 84;
const THUMB_QUALITY: u8 = 75;

#[derive(Debug, Clone)]
pub struct CapturedImage {
    pub data_url: String,
    /// Small version for the UI, which would otherwise get megabytes with every update.
    pub thumbnail_url: String,
    pub width: u32,
    pub height: u32,
    pub monitor_label: String,
}

/// What the UI gets to know about a screenshot.
#[derive(Debug, Clone, Serialize)]
pub struct ShotPreview {
    pub thumbnail_url: String,
    pub width: u32,
    pub height: u32,
    pub monitor_label: String,
}

impl CapturedImage {
    pub fn preview(&self) -> ShotPreview {
        ShotPreview {
            thumbnail_url: self.thumbnail_url.clone(),
            width: self.width,
            height: self.height,
            monitor_label: self.monitor_label.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(label: &str) -> Self {
        Self {
            data_url: "data:image/jpeg;base64,SGVsbG8=".into(),
            thumbnail_url: "data:image/jpeg;base64,dGh1bWI=".into(),
            width: 100,
            height: 100,
            monitor_label: label.into(),
        }
    }
}

/// A raw screenshot and the name of what it shows.
type Grab = (DynamicImage, String);

/// Captures the active monitor, or every monitor as a picture of its own (left to right), and
/// encodes the result as JPEG data URLs.
pub fn capture_screen(capture_mode: &str) -> Result<Vec<CapturedImage>> {
    capture_platform_image(capture_mode)?
        .into_iter()
        .map(|(img, label)| encode_captured_image(img, label))
        .collect()
}

fn fitted_size(w: u32, h: u32) -> (u32, u32) {
    let (long, short) = (f64::from(w.max(h)), f64::from(w.min(h)));
    let scale = (f64::from(MAX_LONG_EDGE) / long)
        .max(f64::from(MAX_SHORT_EDGE) / short)
        .min(f64::from(MAX_ANY_EDGE) / long)
        .min(1.0);
    let fit = |edge: u32| (f64::from(edge) * scale).round().max(1.0) as u32;
    (fit(w), fit(h))
}

fn jpeg_data_url(img: &RgbImage, quality: u8) -> Result<String> {
    let mut bytes = Vec::with_capacity((img.width() * img.height() / 4) as usize);
    JpegEncoder::new_with_quality(&mut Cursor::new(&mut bytes), quality)
        .encode_image(img)
        .context("Failed to encode screenshot as JPEG")?;
    Ok(format!("data:image/jpeg;base64,{}", BASE64.encode(&bytes)))
}

fn encode_captured_image(mut img: DynamicImage, monitor_label: String) -> Result<CapturedImage> {
    let (width, height) = fitted_size(img.width(), img.height());
    if (width, height) != (img.width(), img.height()) {
        img = img.resize_exact(width, height, FilterType::Triangle);
    }
    let rgb = img.into_rgb8();

    // Large enough to fill the thumbnail box in both directions; the UI crops the rest.
    let scale = (f64::from(THUMB_WIDTH) / f64::from(width))
        .max(f64::from(THUMB_HEIGHT) / f64::from(height))
        .min(1.0);
    let thumb = imageops::thumbnail(
        &rgb,
        (f64::from(width) * scale).ceil() as u32,
        (f64::from(height) * scale).ceil() as u32,
    );

    Ok(CapturedImage {
        data_url: jpeg_data_url(&rgb, JPEG_QUALITY)?,
        thumbnail_url: jpeg_data_url(&thumb, THUMB_QUALITY)?,
        width,
        height,
        monitor_label,
    })
}

#[cfg(target_os = "linux")]
fn capture_platform_image(capture_mode: &str) -> Result<Vec<Grab>> {
    let session = crate::config::detect_session_type();
    if session == "wayland" {
        let cli_err = match capture_linux_wayland_cli(capture_mode) {
            Ok(res) => return Ok(res),
            Err(e) => e,
        };
        // If XWayland DISPLAY is available, try X11 as last resort before failing
        if !std::env::var("DISPLAY").unwrap_or_default().is_empty() {
            if let Ok(res) = capture_linux_x11(capture_mode) {
                return Ok(res);
            }
        }
        return Err(anyhow!(tr!(
            "Wayland 截屏失败：请确认已安装 grim（wlroots/Hyprland/Sway）、spectacle（KDE）或 gnome-screenshot（GNOME）。{cli_err:#}",
            "Could not capture the screen on Wayland. Make sure grim (wlroots/Hyprland/Sway), spectacle (KDE) or gnome-screenshot (GNOME) is installed. {cli_err:#}"
        )));
    }

    match capture_linux_x11(capture_mode) {
        Ok(res) => Ok(res),
        Err(x11_err) => capture_linux_cli_fallback()
            .map(|grab| vec![grab])
            .with_context(|| {
                tr!(
                    "X11 截屏失败 ({x11_err:#}) 且命令行兜底截屏也失败",
                    "Capturing through X11 failed ({x11_err:#}), and so did the command-line tools"
                )
            }),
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

/// Part of the X11 root window, cut to what is actually on screen.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Region {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[cfg(target_os = "linux")]
impl Region {
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn clipped(self, screen_w: i32, screen_h: i32) -> Self {
        let x = self.x.clamp(0, screen_w.saturating_sub(1));
        let y = self.y.clamp(0, screen_h.saturating_sub(1));
        Self {
            x,
            y,
            w: self.w.min(screen_w - x).max(1),
            h: self.h.min(screen_h - y).max(1),
        }
    }
}

#[cfg(target_os = "linux")]
fn capture_linux_x11(capture_mode: &str) -> Result<Vec<Grab>> {
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as RandrExt;
    use x11rb::protocol::xproto::ConnectionExt as XprotoExt;

    let (conn, screen_num) =
        x11rb::connect(None).context("Unable to connect to X11 display server")?;
    let setup = conn.setup();
    let screen = setup
        .roots
        .get(screen_num)
        .ok_or_else(|| anyhow!("Missing X11 screen #{screen_num}"))?;
    let screen_w = i32::from(screen.width_in_pixels);
    let screen_h = i32::from(screen.height_in_pixels);

    // Region, name atom and whether it is the primary monitor, from left to right.
    let mut monitors: Vec<(Region, u32, bool)> = conn
        .randr_get_monitors(screen.root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.monitors)
        .unwrap_or_default()
        .iter()
        .map(|m| {
            let region = Region {
                x: i32::from(m.x),
                y: i32::from(m.y),
                w: i32::from(m.width),
                h: i32::from(m.height),
            };
            (region, m.name, m.primary)
        })
        .collect();
    monitors.sort_by_key(|(r, _, _)| (r.x, r.y));
    // Mirrored monitors show the same thing.
    monitors.dedup_by_key(|(r, _, _)| *r);

    if capture_mode != "all_monitors" {
        let pointer = conn
            .query_pointer(screen.root)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|p| (i32::from(p.root_x), i32::from(p.root_y)));
        let chosen = monitors
            .iter()
            .find(|(r, _, _)| pointer.is_some_and(|(x, y)| r.contains(x, y)))
            .or_else(|| monitors.iter().find(|(_, _, primary)| *primary))
            .or_else(|| monitors.first())
            .copied();
        monitors = chosen.into_iter().collect();
    }

    if monitors.is_empty() {
        let full = Region {
            x: 0,
            y: 0,
            w: screen_w,
            h: screen_h,
        };
        let img = grab_x11_region(&conn, screen, full)?;
        return Ok(vec![(img, format!("X11 Full ({screen_w}x{screen_h})"))]);
    }

    monitors
        .into_iter()
        .map(|(region, name, _)| {
            let region = region.clipped(screen_w, screen_h);
            let name = conn
                .get_atom_name(name)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| String::from_utf8_lossy(&r.name).to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Monitor".to_string());
            let img = grab_x11_region(&conn, screen, region)?;
            Ok((img, format!("{name} ({}x{})", region.w, region.h)))
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn grab_x11_region(
    conn: &impl x11rb::connection::Connection,
    screen: &x11rb::protocol::xproto::Screen,
    region: Region,
) -> Result<DynamicImage> {
    use x11rb::protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder};

    let img_reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            screen.root,
            region.x as i16,
            region.y as i16,
            region.w as u16,
            region.h as u16,
            !0,
        )
        .context("X11 get_image request failed")?
        .reply()
        .context("X11 get_image reply failed")?;

    let (r_mask, g_mask, b_mask) = screen
        .allowed_depths
        .iter()
        .find_map(|d| d.visuals.iter().find(|v| v.visual_id == screen.root_visual))
        .map(|v| (v.red_mask, v.green_mask, v.blue_mask))
        .unwrap_or((0x00FF_0000, 0x0000_FF00, 0x0000_00FF));

    let width = region.w as u32;
    let height = region.h as u32;
    let pixel_count = (width as usize) * (height as usize);
    let data = &img_reply.data;
    if pixel_count == 0 {
        return Err(anyhow!("Captured region has zero area"));
    }

    let bpp = data.len() / pixel_count;
    let mut rgb = RgbImage::new(width, height);
    let big_endian_image = conn.setup().image_byte_order == ImageOrder::MSB_FIRST;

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

    Ok(DynamicImage::ImageRgb8(rgb))
}

/// One output from `hyprctl monitors -j` or `swaymsg -t get_outputs`.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
struct WaylandOutput {
    name: String,
    focused: bool,
}

/// Lists the outputs that are switched on, from left to right.
#[cfg(any(target_os = "linux", test))]
fn parse_wayland_outputs(json: &str) -> Vec<WaylandOutput> {
    let parsed: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let flag = |item: &serde_json::Value, key: &str| item.get(key).and_then(|v| v.as_bool());
    let mut outputs: Vec<((i64, i64), WaylandOutput)> = parsed
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| flag(item, "active") != Some(false) && flag(item, "disabled") != Some(true))
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.trim();
            // Hyprland has the position at the top level, Sway inside `rect`.
            let place = item.get("rect").unwrap_or(item);
            let edge = |key: &str| place.get(key).and_then(|v| v.as_i64()).unwrap_or(0);
            (!name.is_empty()).then(|| {
                let output = WaylandOutput {
                    name: name.to_string(),
                    focused: flag(item, "focused") == Some(true),
                };
                ((edge("x"), edge("y")), output)
            })
        })
        .collect();
    outputs.sort_by_key(|(place, _)| *place);
    outputs.into_iter().map(|(_, output)| output).collect()
}

/// How long a screenshot tool may take. The overlay is hidden and its hotkeys do nothing until the
/// capture is over, so a tool that waits for a dialog or for D-Bus must not hold it up for good.
#[cfg(target_os = "linux")]
const TOOL_TIMEOUT: Duration = Duration::from_secs(10);
/// Asking the compositor for its outputs is instant when it works at all.
#[cfg(target_os = "linux")]
const OUTPUTS_TIMEOUT: Duration = Duration::from_secs(2);

/// Runs a helper program to its end, or kills it and everything it started after `limit`.
/// Must not be called on an async worker thread.
#[cfg(target_os = "linux")]
fn run_tool<S: AsRef<std::ffi::OsStr>>(
    program: &str,
    args: &[S],
    limit: Duration,
) -> Result<std::process::Output> {
    use std::process::Stdio;
    tauri::async_runtime::block_on(async {
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        ProcessTree::prepare(&mut cmd);
        let child = cmd.spawn()?;
        let mut tree = ProcessTree::attach(&child);
        // Pinned so that the child outlives the timeout: the tree is killed before its leader.
        let finished = child.wait_with_output();
        tokio::pin!(finished);
        let Ok(output) = tokio::time::timeout(limit, &mut finished).await else {
            tree.kill();
            return Err(anyhow!(tr!(
                "{} 秒内没有完成，已终止",
                "stopped because it did not finish within {} s",
                limit.as_secs_f32()
            )));
        };
        tree.release();
        Ok(output?)
    })
}

#[cfg(target_os = "linux")]
fn detect_wayland_outputs() -> Vec<WaylandOutput> {
    for (cmd, args) in [
        ("hyprctl", &["monitors", "-j"][..]),
        ("swaymsg", &["-t", "get_outputs"][..]),
    ] {
        if let Ok(out) = run_tool(cmd, args, OUTPUTS_TIMEOUT) {
            if out.status.success() {
                let outputs = parse_wayland_outputs(&String::from_utf8_lossy(&out.stdout));
                if !outputs.is_empty() {
                    return outputs;
                }
            }
        }
    }
    Vec::new()
}

#[cfg(target_os = "linux")]
fn capture_linux_wayland_cli(capture_mode: &str) -> Result<Vec<Grab>> {
    let tmp_dir = PrivateTempDir::create("wayland")?;
    let tmp_path = temp_png_path(&tmp_dir);
    let all_monitors = capture_mode == "all_monitors";
    let outputs = detect_wayland_outputs();
    let grim_output = |name: &str| ("grim", vec!["-o".into(), name.into(), tmp_path.clone()]);

    if all_monitors && outputs.len() > 1 {
        let grabs: Result<Vec<Grab>> = outputs
            .iter()
            .map(|output| {
                let (img, _) = run_cli_capture_candidates(
                    &[grim_output(&output.name)],
                    &tmp_path,
                    TOOL_TIMEOUT,
                )?;
                let label = format!("{} ({}x{})", output.name, img.width(), img.height());
                Ok((img, label))
            })
            .collect();
        if grabs.is_ok() {
            return grabs;
        }
    }

    // One picture of everything is all the remaining tools can give for several monitors.
    let mut candidates: Vec<(&str, Vec<String>)> = Vec::new();
    if let Some(output) = outputs.iter().find(|o| o.focused && !all_monitors) {
        candidates.push(grim_output(&output.name));
    }
    candidates.push(("grim", vec![tmp_path.clone()]));
    let spectacle_area = if all_monitors { "-f" } else { "-m" };
    candidates.push((
        "spectacle",
        vec![
            "-b".into(),
            "-n".into(),
            spectacle_area.into(),
            "-o".into(),
            tmp_path.clone(),
        ],
    ));
    candidates.push(("gnome-screenshot", vec!["-f".into(), tmp_path.clone()]));

    run_cli_capture_candidates(&candidates, &tmp_path, TOOL_TIMEOUT).map(|grab| vec![grab])
}

#[cfg(target_os = "linux")]
fn capture_linux_cli_fallback() -> Result<Grab> {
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

    run_cli_capture_candidates(&candidates, &tmp_path, TOOL_TIMEOUT)
}

#[cfg(target_os = "linux")]
fn temp_png_path(dir: &PrivateTempDir) -> String {
    dir.path().join("screen.png").to_string_lossy().to_string()
}

/// Tries the tools in order until one has written a usable picture to `tmp_path`.
#[cfg(target_os = "linux")]
fn run_cli_capture_candidates(
    candidates: &[(&str, Vec<String>)],
    tmp_path: &str,
    limit: Duration,
) -> Result<Grab> {
    let mut errors = Vec::new();
    for (cmd, args) in candidates {
        let grabbed = run_tool(cmd, args, limit).and_then(|out| {
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(anyhow!("exit {:?} ({})", out.status.code(), stderr.trim()));
            }
            let data = std::fs::read(tmp_path)
                .with_context(|| tr!("没有生成截图文件", "no screenshot file was created"))?;
            image::load_from_memory(&data)
                .with_context(|| tr!("生成的截图无法解码", "the screenshot could not be decoded"))
        });
        // A leftover must not pass for the picture of the next tool.
        let _ = std::fs::remove_file(tmp_path);
        match grabbed {
            Ok(img) => {
                let label = format!("{cmd} ({}x{})", img.width(), img.height());
                return Ok((img, label));
            }
            Err(e) => errors.push(format!("{cmd}: {e:#}")),
        }
    }
    Err(anyhow!(
        "No screenshot CLI succeeded: {}",
        errors.join("; ")
    ))
}

#[cfg(target_os = "windows")]
fn capture_platform_image(capture_mode: &str) -> Result<Vec<Grab>> {
    use image::RgbaImage;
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

    fn grab(m: &MonitorGeom) -> Result<Grab> {
        let cap = m
            .monitor
            .capture_image()
            .context("Failed to capture Windows monitor")?;
        let (w, h) = (cap.width(), cap.height());
        let rgba = RgbaImage::from_raw(w, h, cap.into_raw())
            .ok_or_else(|| anyhow!("Invalid RGBA buffer dimensions"))?;
        let name = m.monitor.name().unwrap_or_else(|_| "Monitor".to_string());
        Ok((DynamicImage::ImageRgba8(rgba), format!("{name} ({w}x{h})")))
    }

    let mut monitors: Vec<MonitorGeom> = Monitor::all()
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

    if capture_mode == "all_monitors" {
        monitors.sort_by_key(|m| (m.x, m.y));
        return monitors.iter().map(grab).collect();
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

    Ok(vec![grab(chosen)?])
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn capture_platform_image(_capture_mode: &str) -> Result<Vec<Grab>> {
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

        let bytes = BASE64
            .decode(res.thumbnail_url.split_once(',').unwrap().1)
            .unwrap();
        let thumb = image::load_from_memory(&bytes).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (150, 84));
    }

    #[test]
    fn wide_pictures_keep_readable_text() {
        assert_eq!(fitted_size(1920, 1080), (1920, 1080));
        assert_eq!(fitted_size(2560, 1600), (1920, 1200));
        assert_eq!(fitted_size(1080, 1920), (1080, 1920));
        // Ultrawide, and two or four monitors in one picture.
        assert_eq!(fitted_size(5120, 1440), (3840, 1080));
        assert_eq!(fitted_size(3840, 1080), (3840, 1080));
        assert_eq!(fitted_size(7680, 1080), (3840, 540));
        assert_eq!(fitted_size(1, 4000), (1, 3840));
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
        let active = capture_screen("active_monitor").expect("live x11 capture should succeed");
        assert_eq!(active.len(), 1);
        let all = capture_screen("all_monitors").expect("live x11 capture should succeed");
        assert!(all
            .iter()
            .any(|s| s.monitor_label == active[0].monitor_label));
        for shot in active.iter().chain(&all) {
            assert!(shot.data_url.starts_with("data:image/jpeg;base64,"));
            assert!(shot.thumbnail_url.len() < 20_000);
            assert!(shot.width > 0 && shot.height > 0);
            assert!(!shot.monitor_label.is_empty());
        }
    }

    /// Runs the scripts as screenshot tools, from a blocking thread like the real capture.
    #[cfg(target_os = "linux")]
    fn grab_with(scripts: &[&str]) -> Result<Grab> {
        use crate::cli_process::mock::make_mock_script;
        let dir = PrivateTempDir::create("tools").unwrap();
        let tmp_path = temp_png_path(&dir);
        let tools: Vec<_> = scripts
            .iter()
            .map(|body| make_mock_script("shot", body))
            .collect();
        let candidates: Vec<(String, Vec<String>)> = tools
            .iter()
            .map(|(_, script)| (script.display().to_string(), vec![tmp_path.clone()]))
            .collect();
        tauri::async_runtime::block_on(tauri::async_runtime::spawn_blocking(move || {
            let candidates: Vec<_> = candidates
                .iter()
                .map(|(cmd, args)| (cmd.as_str(), args.clone()))
                .collect();
            run_cli_capture_candidates(&candidates, &tmp_path, Duration::from_millis(500))
        }))
        .unwrap()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_failing_screenshot_tool_does_not_stop_the_next_one() {
        let mut png = Cursor::new(Vec::new());
        RgbImage::new(4, 3)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let works = format!("echo {} | base64 -d > \"$1\"", BASE64.encode(png.get_ref()));

        // Hangs (in a child of its own), writes garbage, writes nothing, fails.
        let broken = ["sleep 30", "echo garbage > \"$1\"", "exit 0", "exit 3"];
        for script in broken {
            let (img, _) = grab_with(&[script, &works]).expect(script);
            assert_eq!((img.width(), img.height()), (4, 3), "{script}");
        }

        let started = std::time::Instant::now();
        let err = grab_with(&broken).unwrap_err().to_string();
        assert!(started.elapsed() < Duration::from_secs(10));
        for reason in ["已终止", "无法解码", "没有生成截图文件", "exit Some(3)"] {
            assert!(err.contains(reason), "{reason}: {err}");
        }
    }

    #[test]
    fn parse_wayland_outputs_reads_hyprland_and_sway() {
        let output = |name: &str, focused| WaylandOutput {
            name: name.into(),
            focused,
        };
        let hypr = r#"[
            {"name": "DP-2", "focused": true, "x": 1920, "y": 0, "disabled": false},
            {"name": "eDP-1", "focused": false, "x": 0, "y": 0}
        ]"#;
        assert_eq!(
            parse_wayland_outputs(hypr),
            vec![output("eDP-1", false), output("DP-2", true)]
        );

        let sway = r#"[
            {"name": "HDMI-A-1", "focused": true, "active": true, "rect": {"x": 2560, "y": 0}},
            {"name": "eDP-1", "focused": false, "active": true, "rect": {"x": 0, "y": 0}},
            {"name": "DP-9", "focused": false, "active": false}
        ]"#;
        assert_eq!(
            parse_wayland_outputs(sway),
            vec![output("eDP-1", false), output("HDMI-A-1", true)]
        );

        assert!(parse_wayland_outputs("invalid").is_empty());
    }
}
