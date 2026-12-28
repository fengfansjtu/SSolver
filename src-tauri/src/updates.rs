//! New versions: looked up in the latest GitHub release and installed when the user asks for it.
//! Packages are only accepted with a signature that matches the public key in `tauri.conf.json`.

use crate::cli_process::normalize_proxy_url;
use crate::i18n::tr;
use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use std::time::Duration;
use tauri::utils::{config::BundleType, platform::bundle_type};
use tauri::{AppHandle, Emitter, Url};
use tauri_plugin_updater::{Error, Update, UpdaterExt};

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub version: String,
    /// False if this copy did not come from one of our packages, so none can replace it.
    pub installable: bool,
}

/// Percentage of the package that is downloaded; None if its size is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct UpdateProgressPayload {
    percent: Option<u64>,
}

/// The newer version, if there is one. An empty `proxy` means the one of the system.
pub async fn check(app: &AppHandle, proxy: &str) -> Result<Option<UpdateInfo>> {
    Ok(find_update(app, proxy).await?.map(|update| UpdateInfo {
        version: update.version,
        installable: is_installable(),
    }))
}

/// Downloads the newer version and checks its signature.
pub async fn download(app: &AppHandle, proxy: &str) -> Result<(Update, Vec<u8>)> {
    // Without this, the updater would put an AppImage in the place of a program built from source.
    if !is_installable() {
        bail!(tr!(
            "当前程序不是通过安装包安装的，无法自动更新",
            "This copy was not installed from a package, so it cannot update itself"
        ));
    }
    let update = find_update(app, proxy).await?.ok_or_else(|| {
        anyhow!(tr!(
            "当前已是最新版本",
            "This is already the latest version"
        ))
    })?;

    let mut downloaded = 0;
    let mut reported = None;
    let package = update
        .download(
            |chunk, total| {
                downloaded += chunk as u64;
                let progress = UpdateProgressPayload {
                    percent: percentage(downloaded, total),
                };
                if reported != Some(progress) {
                    reported = Some(progress);
                    let _ = app.emit("update-progress", progress);
                }
            },
            || {},
        )
        .await
        .with_context(|| {
            tr!(
                "下载或校验安装包失败",
                "Could not download or verify the package"
            )
        })?;
    Ok((update, package))
}

/// Replaces this program. On Windows it ends here, and the installer starts the new version.
pub async fn install(update: Update, package: Vec<u8>) -> Result<()> {
    // Blocks for as long as the system asks for the password.
    tauri::async_runtime::spawn_blocking(move || update.install(package))
        .await?
        .with_context(|| tr!("安装失败", "Installation failed"))
}

async fn find_update(app: &AppHandle, proxy: &str) -> Result<Option<Update>> {
    // No limit on the whole request, which would also apply to the download.
    let mut builder = app.updater_builder().configure_client(|client| {
        client
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
    });
    if let Some(proxy) = normalize_proxy_url(proxy) {
        builder = builder.proxy(
            Url::parse(&proxy).with_context(|| tr!("代理地址无效", "Invalid proxy address"))?,
        );
    }
    match builder.build()?.check().await {
        Err(Error::ReleaseNotFound) => bail!(tr!(
            "没有找到已发布的版本信息",
            "No published version was found"
        )),
        found => found.with_context(|| {
            tr!(
                "读取最新版本信息失败",
                "Could not look up the latest version"
            )
        }),
    }
}

fn is_installable() -> bool {
    match bundle_type() {
        // Set by the AppImage itself; an unpacked one has no file to replace.
        Some(BundleType::AppImage) => std::env::var_os("APPIMAGE").is_some(),
        Some(BundleType::Deb | BundleType::Rpm | BundleType::Msi | BundleType::Nsis) => true,
        _ => false,
    }
}

fn percentage(downloaded: u64, total: Option<u64>) -> Option<u64> {
    total
        .filter(|total| *total > 0)
        .map(|total| (downloaded * 100 / total).min(100))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_needs_a_known_size() {
        assert_eq!(percentage(5, Some(200)), Some(2));
        assert_eq!(percentage(200, Some(200)), Some(100));
        assert_eq!(percentage(300, Some(200)), Some(100));
        assert_eq!(percentage(5, Some(0)), None);
        assert_eq!(percentage(5, None), None);
    }

    #[test]
    fn a_program_built_from_source_is_not_replaced() {
        assert!(!is_installable());
    }
}
