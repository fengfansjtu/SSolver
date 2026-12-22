//! Child-process and temp-file handling shared by the local CLI backends.

use crate::agy::decode_data_url;
use crate::capture::CapturedImage;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::{Child, Command};

/// How long a CLI may take to exit after it reported completion. The answer is already final by
/// then, so a CLI that lingers (or a helper that keeps its pipes open) must not hold it back.
pub(crate) const DONE_EXIT_GRACE: Duration = Duration::from_millis(1500);

/// A CLI process together with everything it started. npm installs put a node or `.cmd` launcher
/// in front of the real program, so killing only the direct child leaves the request running.
///
/// Dropping it kills the whole tree, which is what makes aborting a solve task stop the CLI.
pub(crate) struct ProcessTree {
    #[cfg(unix)]
    pgid: Option<i32>,
    /// Job object handle, stored as an integer so the guard stays `Send`.
    #[cfg(windows)]
    job: Option<isize>,
}

impl ProcessTree {
    /// Must be called on the command before it is spawned.
    pub(crate) fn prepare(cmd: &mut Command) {
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(not(unix))]
        let _ = cmd;
    }

    #[cfg(unix)]
    pub(crate) fn attach(child: &Child) -> Self {
        Self {
            pgid: child.id().and_then(|id| i32::try_from(id).ok()),
        }
    }

    #[cfg(windows)]
    pub(crate) fn attach(child: &Child) -> Self {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        let Some(process) = child.raw_handle() else {
            return Self { job: None };
        };
        // Processes started by a member of a job join that job automatically.
        let job = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                None
            } else if AssignProcessToJobObject(job, process as _) == 0 {
                CloseHandle(job);
                None
            } else {
                Some(job as isize)
            }
        };
        Self { job }
    }

    /// Kills every process in the tree. Does nothing after `release` or an earlier `kill`.
    pub(crate) fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            unsafe {
                TerminateJobObject(job as _, 1);
                CloseHandle(job as _);
            }
        }
    }

    /// The CLI exited on its own: leave alone whatever it deliberately left running.
    pub(crate) fn release(&mut self) {
        #[cfg(unix)]
        {
            self.pgid = None;
        }
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(job as _);
            }
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A temp directory only the current user can open, removed again on drop.
pub(crate) struct PrivateTempDir(PathBuf);

impl PrivateTempDir {
    pub(crate) fn create(tag: &str) -> Result<Self> {
        let path =
            std::env::temp_dir().join(format!("ssolver_{tag}_{}", crate::config::generate_token()));
        #[allow(unused_mut)]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        // Not recursive: a path somebody else already created is an error, never reused.
        builder
            .create(&path)
            .with_context(|| format!("创建临时截图目录失败: {}", path.display()))?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes the screenshots into a fresh private directory, in order.
pub(crate) fn write_temp_screenshots(
    tag: &str,
    screenshots: &[CapturedImage],
) -> Result<(PrivateTempDir, Vec<PathBuf>)> {
    use std::io::Write;
    let dir = PrivateTempDir::create(tag)?;
    let mut paths = Vec::with_capacity(screenshots.len());
    for (idx, shot) in screenshots.iter().enumerate() {
        let bytes = decode_data_url(&shot.data_url)?;
        let path = dir.path().join(format!("screen_{}.jpg", idx + 1));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&path)
            .and_then(|mut file| file.write_all(&bytes))
            .with_context(|| format!("写入临时截图失败: {}", path.display()))?;
        paths.push(path);
    }
    Ok((dir, paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_screenshots_are_private_and_removed_on_drop() {
        let shot = CapturedImage {
            data_url: "data:image/jpeg;base64,SGVsbG8=".into(),
            width: 1,
            height: 1,
            monitor_label: "m".into(),
        };
        let (dir, paths) = write_temp_screenshots("test", &[shot.clone(), shot]).unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"Hello");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(dir.path()), 0o700);
            assert_eq!(mode(&paths[0]), 0o600);
        }
        let root = dir.path().to_path_buf();
        drop(dir);
        assert!(!root.exists());
    }
}
