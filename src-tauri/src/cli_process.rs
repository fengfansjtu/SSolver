//! Everything the local CLI backends share: finding the executable, handing over screenshots,
//! running it with timeouts, and turning its failures into readable errors.

use crate::capture::CapturedImage;
use crate::config::AppConfig;
use crate::i18n::tr;
use crate::llm::DeltaKind;
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::Serialize;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, Command};
use tokio::task::JoinSet;

/// Makes the path independent of the working directory. Links are kept as they are: the shims of
/// Volta and mise all point to one program, which goes by the name it is called with.
fn absolutize_file(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

#[cfg(target_os = "windows")]
fn is_windows_pe_binary(path: &Path) -> bool {
    use std::io::Read;
    if !path.is_file() {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    matches!(file.read_exact(&mut magic), Ok(())) && magic == *b"MZ"
}

fn resolve_candidate_path(path: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if path.extension().is_some() {
            return path.is_file().then(|| absolutize_file(path));
        }
        for ext in ["exe", "cmd", "bat", "com"] {
            let mut os = path.as_os_str().to_os_string();
            os.push(".");
            os.push(ext);
            let with_ext = PathBuf::from(os);
            if with_ext.is_file() {
                return Some(absolutize_file(&with_ext));
            }
        }
        is_windows_pe_binary(path).then(|| absolutize_file(path))
    }

    #[cfg(not(target_os = "windows"))]
    {
        path.is_file().then(|| absolutize_file(path))
    }
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    true
}

/// Like a shell, goes on searching when a file of that name cannot be executed.
fn find_executable(dirs: &[PathBuf], candidate: &str) -> Option<PathBuf> {
    dirs.iter()
        .filter_map(|dir| resolve_candidate_path(&dir.join(candidate)))
        .find(|path| is_executable(path))
}

/// Where CLIs are installed without being on the `PATH` of a program started from the desktop,
/// which does not read the startup files of the shell.
fn fallback_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "windows")]
    if let Some(app_data) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(app_data).join("npm"));
    }
    dirs.push(home.join(".local").join("bin"));
    #[cfg(unix)]
    {
        dirs.extend(
            [
                ".npm-global/bin",
                ".volta/bin",
                ".local/share/mise/shims",
                ".bun/bin",
                ".cargo/bin",
            ]
            .map(|dir| home.join(dir)),
        );
        dirs.extend(node_version_dirs(&home.join(".nvm/versions/node"), "bin"));
        dirs.extend(node_version_dirs(
            &home.join(".local/share/fnm/node-versions"),
            "installation/bin",
        ));
        dirs.push("/usr/local/bin".into());
    }
    dirs
}

/// The `bin` directory of every Node version (`v22.12.0`) below `root`, newest version first.
#[cfg(unix)]
fn node_version_dirs(root: &Path, bin: &str) -> Vec<PathBuf> {
    let mut versions: Vec<(Vec<u32>, PathBuf)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let numbers = name.to_str()?.strip_prefix('v')?.split('.');
            let version = numbers.map(|n| n.parse().ok()).collect::<Option<_>>()?;
            Some((version, entry.path().join(bin)))
        })
        .collect();
    versions.sort_by(|a, b| b.cmp(a));
    versions.into_iter().map(|(_, dir)| dir).collect()
}

/// Resolves a CLI executable path from user config, `PATH`, or common user-local install dirs,
/// always returning an absolute path when possible so `current_dir` overrides in child spawns still work.
pub(crate) fn resolve_cli_binary(configured: &str, default_name: &str) -> Option<PathBuf> {
    let raw = configured.trim();
    let candidate = if raw.is_empty() { default_name } else { raw };

    if candidate.contains('/') || candidate.contains('\\') {
        return resolve_candidate_path(Path::new(candidate));
    }

    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = dirs::home_dir() {
        dirs.extend(fallback_dirs(&home));
    }
    find_executable(&dirs, candidate)
}

/// Decodes a `data:image/...;base64,...` URL into raw bytes.
pub(crate) fn decode_data_url(data_url: &str) -> Result<Vec<u8>> {
    let b64 = match data_url.split_once(";base64,") {
        Some((_, payload)) => payload,
        None => data_url,
    };
    BASE64
        .decode(b64.trim())
        .context("Failed to decode screenshot base64 payload")
}

/// Normalizes an optional proxy setting (e.g. `127.0.0.1:7897` -> `http://127.0.0.1:7897`).
pub(crate) fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        Some(trimmed.to_string())
    } else {
        Some(format!("http://{trimmed}"))
    }
}

fn merged_no_proxy(existing: Option<&str>) -> String {
    let mut items: Vec<String> = existing
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    for host in ["localhost", "127.0.0.1", "::1"] {
        if !items
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(host))
        {
            items.push(host.to_string());
        }
    }
    items.join(",")
}

/// `PATH` for a CLI that is not itself on it: with its own directory in front, because that is where
/// a CLI installed by npm has the `node` it runs on. None if `PATH` can stay as it is.
fn path_for_cli(bin: &Path, path: &OsStr) -> Option<OsString> {
    let own_dir = bin.parent()?;
    let mut dirs: Vec<PathBuf> = std::env::split_paths(path).collect();
    if dirs.iter().any(|dir| dir == own_dir) {
        return None;
    }
    dirs.insert(0, own_dir.to_path_buf());
    std::env::join_paths(dirs).ok()
}

pub(crate) fn configure_command(bin: &Path, proxy: &str) -> Command {
    let mut cmd = Command::new(bin);
    if let Some(path) = std::env::var_os("PATH").and_then(|path| path_for_cli(bin, &path)) {
        cmd.env("PATH", path);
    }
    if let Some(proxy_url) = normalize_proxy_url(proxy) {
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env(key, &proxy_url);
        }
        let existing_no_proxy = std::env::var("NO_PROXY")
            .ok()
            .or_else(|| std::env::var("no_proxy").ok());
        let no_proxy = merged_no_proxy(existing_no_proxy.as_deref());
        cmd.env("NO_PROXY", &no_proxy).env("no_proxy", &no_proxy);
    }
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Text of one kind (answer or thinking) as it is forwarded to the UI. Agent CLIs often send
/// several messages per run ("let me read the screenshot", then the answer); without a blank line
/// between them the second one's leading `## ` would no longer start a line.
#[derive(Default)]
pub(crate) struct BlockStream {
    /// Newlines at the end of the forwarded text; None while nothing was forwarded.
    trailing_newlines: Option<usize>,
    at_boundary: bool,
}

impl BlockStream {
    pub(crate) fn started(&self) -> bool {
        self.trailing_newlines.is_some()
    }

    /// The next text belongs to a new message.
    pub(crate) fn start_block(&mut self) {
        self.at_boundary = self.started();
    }

    /// Returns `text` with the separator it needs in front.
    pub(crate) fn push(&mut self, text: &str) -> String {
        let before = self.trailing_newlines.unwrap_or(0);
        let mut out = String::new();
        if std::mem::take(&mut self.at_boundary) {
            out.push_str(&"\n".repeat(2usize.saturating_sub(before)));
        }
        out.push_str(text);
        let trailing = out.len() - out.trim_end_matches('\n').len();
        self.trailing_newlines = Some(if trailing == out.len() {
            before + trailing
        } else {
            trailing
        });
        out
    }
}

/// Decodes what a program printed, line by line: the CLIs write UTF-8, but on Windows `cmd.exe` and
/// system messages in between use the legacy code page (GBK on a Chinese system).
pub(crate) fn decode_output(bytes: &[u8]) -> String {
    bytes
        .split_inclusive(|&b| b == b'\n')
        .map(|line| match std::str::from_utf8(line) {
            Ok(text) => text.to_string(),
            Err(_) => decode_legacy(line),
        })
        .collect()
}

#[cfg(windows)]
fn decode_legacy(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
    let Ok(len) = i32::try_from(bytes.len()) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    // Never more UTF-16 units than bytes, so one call with a buffer of that size is enough.
    let mut wide = vec![0u16; bytes.len()];
    let written =
        unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), len) };
    match usize::try_from(written) {
        Ok(n) if n > 0 => String::from_utf16_lossy(&wide[..n]),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

#[cfg(not(windows))]
fn decode_legacy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// How much of a CLI's stderr is kept for the error message.
const MAX_STDERR: usize = 64 * 1024;

/// Reads stderr to its end but keeps only the beginning. It has to go on reading: a CLI blocks once
/// the pipe is full, and fails when the pipe is closed.
async fn collect_stderr(mut pipe: ChildStderr, kept: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0u8; 4096];
    while let Ok(n) = pipe.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        if let Ok(mut kept) = kept.lock() {
            let room = MAX_STDERR.saturating_sub(kept.len());
            kept.extend_from_slice(&chunk[..n.min(room)]);
        }
    }
}

/// How long a CLI may take to exit after it reported completion. The answer is already final by
/// then, so a CLI that lingers (or a helper that keeps its pipes open) must not hold it back.
const DONE_EXIT_GRACE: Duration = Duration::from_millis(1500);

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
        builder.create(&path).with_context(|| {
            tr!(
                "创建临时截图目录失败: {}",
                "Could not create the temporary screenshot directory {}",
                path.display()
            )
        })?;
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
            .with_context(|| {
                tr!(
                    "写入临时截图失败: {}",
                    "Could not write the temporary screenshot {}",
                    path.display()
                )
            })?;
        paths.push(path);
    }
    Ok((dir, paths))
}

pub(crate) enum LineAction {
    Continue,
    /// A problem the CLI may still recover from; only reported if the run then fails.
    Notice(String),
    Done,
    Error(String),
}

/// How long a CLI may take. Reasoning models can stay silent for minutes (Codex only reports
/// finished items), so the limits follow the user's setting instead of being fixed.
#[derive(Debug, Clone, Copy)]
pub struct CliTimeouts {
    /// Longest silence between two output lines.
    pub idle: Duration,
    pub total: Duration,
    /// How long the process may take to exit once its output ended.
    pub exit: Duration,
}

impl CliTimeouts {
    pub fn from_config(cfg: &AppConfig) -> Self {
        let total = Duration::from_secs(u64::from(cfg.clamped_cli_timeout_secs()));
        Self {
            idle: total / 2,
            total,
            exit: Duration::from_secs(10),
        }
    }
}

/// Turns the output lines of one CLI into answer and thinking text.
pub(crate) trait CliStream {
    fn handle_line(
        &mut self,
        line: &str,
        on_delta: &mut impl FnMut(DeltaKind, String),
    ) -> LineAction;

    /// Whether any answer text (not just thinking) has been forwarded.
    fn answered(&self) -> bool;
}

/// One CLI invocation, ready to be started.
pub(crate) struct CliRun<'a> {
    pub(crate) label: &'a str,
    pub(crate) login_hint: &'a str,
    pub(crate) bin: &'a Path,
    pub(crate) cmd: Command,
    /// Written to the CLI's stdin; None leaves stdin empty.
    pub(crate) stdin: Option<String>,
    pub(crate) request_id: u64,
    pub(crate) active_counter: &'a AtomicU64,
    pub(crate) timeouts: CliTimeouts,
}

/// Runs the CLI and forwards its answer as it arrives. Returns quietly when the request was
/// superseded, and only reports success once the CLI said it was done and gave an answer.
pub(crate) async fn run_streaming_cli(
    run: CliRun<'_>,
    mut stream: impl CliStream,
    mut on_delta: impl FnMut(DeltaKind, String),
) -> Result<()> {
    let CliRun {
        label: cli_label,
        login_hint,
        bin,
        mut cmd,
        stdin,
        request_id,
        active_counter,
        timeouts,
    } = run;
    let total_timeout_error = || {
        anyhow!(tr!(
            "{cli_label} 执行超时（总耗时超过 {}s），可点「重生成」重试，或在设置中调大 CLI 超时",
            "{cli_label} timed out (it took more than {} s in total). Click \"Regenerate\" to try again, or raise the CLI timeout in the settings",
            timeouts.total.as_secs()
        ))
    };

    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    ProcessTree::prepare(&mut cmd);

    let mut child = cmd.spawn().with_context(|| {
        tr!(
            "启动本机 {cli_label} 失败: {}",
            "Could not start the local {cli_label}: {}",
            bin.display()
        )
    })?;
    // Declared after `child` so that it is dropped first when the task is aborted: the tree has to
    // be killed before its leader is reaped.
    let mut tree = ProcessTree::attach(&child);

    if let (Some(mut stdin_pipe), Some(text)) = (child.stdin.take(), stdin) {
        tokio::spawn(async move {
            let _ = stdin_pipe.write_all(text.as_bytes()).await;
            let _ = stdin_pipe.flush().await;
            drop(stdin_pipe);
        });
    }

    let stdout = child.stdout.take().ok_or_else(|| {
        anyhow!(tr!(
            "无法读取 {cli_label} 标准输出",
            "Could not read the output of {cli_label}"
        ))
    })?;
    // In a `JoinSet` so that the readers are aborted with this run, however it ends.
    let mut pipe_readers = JoinSet::new();
    let stderr_text = Arc::new(Mutex::new(Vec::new()));
    if let Some(pipe) = child.stderr.take() {
        pipe_readers.spawn(collect_stderr(pipe, stderr_text.clone()));
    }

    let mut stdout = BufReader::new(stdout);
    let mut line = Vec::new();
    let mut got_done = false;
    let mut last_notice: Option<String> = None;
    let deadline = tokio::time::Instant::now() + timeouts.total;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            terminate(&mut child, &mut tree).await;
            return Err(total_timeout_error());
        }

        let wait_limit = timeouts.idle.min(remaining);
        let hit_total = remaining <= timeouts.idle;
        line.clear();
        let read = stdout.read_until(b'\n', &mut line);
        let len = match tokio::time::timeout(wait_limit, read).await {
            Ok(res) => res.with_context(|| {
                tr!(
                    "读取 {cli_label} 输出流失败",
                    "Could not read the output of {cli_label}"
                )
            })?,
            Err(_) => {
                terminate(&mut child, &mut tree).await;
                if hit_total {
                    return Err(total_timeout_error());
                }
                return Err(anyhow!(tr!(
                    "{cli_label} 长时间无响应（超过 {}s 无输出），已终止进程；模型思考较久时可在设置中调大 CLI 超时",
                    "{cli_label} was stopped because it gave no output for more than {} s. If the model needs longer to think, raise the CLI timeout in the settings",
                    timeouts.idle.as_secs()
                )));
            }
        };

        if len == 0 {
            break;
        }

        if active_counter.load(Ordering::SeqCst) != request_id {
            terminate(&mut child, &mut tree).await;
            return Ok(());
        }

        match stream.handle_line(&decode_output(&line), &mut on_delta) {
            LineAction::Continue => {}
            LineAction::Notice(msg) => last_notice = Some(msg),
            LineAction::Done => {
                // The answer is final: do not wait for EOF, which a helper process that inherited
                // the pipe can hold back until the idle timeout turns it into an error.
                got_done = true;
                break;
            }
            LineAction::Error(err) => {
                terminate(&mut child, &mut tree).await;
                return Err(anyhow!(tr!(
                    "{cli_label} 执行失败：{err}",
                    "{cli_label} failed: {err}"
                )));
            }
        }
    }

    let exit_limit = if got_done {
        // Whatever else the CLI prints must not fill the pipe and keep it from exiting.
        pipe_readers.spawn(async move {
            let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
        });
        DONE_EXIT_GRACE.min(timeouts.exit)
    } else {
        timeouts.exit
    };
    let status = match tokio::time::timeout(exit_limit, child.wait()).await {
        Ok(res) => {
            tree.release();
            res.with_context(|| {
                tr!(
                    "等待 {cli_label} 退出失败",
                    "Could not wait for {cli_label} to exit"
                )
            })?
        }
        Err(_) => {
            terminate(&mut child, &mut tree).await;
            if got_done {
                return check_cli_answer(cli_label, login_hint, stream.answered(), true);
            }
            return Err(anyhow!(tr!(
                "{cli_label} 进程未在 {}s 内退出，已终止",
                "{cli_label} was stopped because it did not exit within {} s",
                timeouts.exit.as_secs()
            )));
        }
    };

    if active_counter.load(Ordering::SeqCst) != request_id {
        return Ok(());
    }
    if !got_done && !status.success() {
        // Bounded: a process the CLI left behind can keep stderr open indefinitely.
        let _ = tokio::time::timeout(Duration::from_secs(2), pipe_readers.join_next()).await;
        let stderr_text = stderr_text
            .lock()
            .map(|bytes| decode_output(&bytes))
            .unwrap_or_default();
        let detail = match last_notice {
            Some(notice) => format!("{notice}\n{stderr_text}"),
            None => stderr_text,
        };
        return Err(friendly_cli_error(
            cli_label,
            login_hint,
            &detail,
            status.code(),
        ));
    }
    if let Some(notice) = last_notice.filter(|_| !got_done) {
        return Err(anyhow!(tr!(
            "{cli_label} 执行失败：{notice}",
            "{cli_label} failed: {notice}"
        )));
    }

    check_cli_answer(cli_label, login_hint, stream.answered(), got_done)
}

/// A model the user can pick for a CLI backend; `id` is what its `--model` option takes.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CliModelInfo {
    pub id: String,
    pub label: String,
}

/// How long a CLI may take to answer a question about itself, such as which models it offers.
const QUERY_TIMEOUT: Duration = Duration::from_secs(20);

/// Runs a short CLI command to its end and returns what it printed. Like a solve, it runs in an
/// empty private directory, so no project settings from the current directory apply.
pub(crate) async fn run_cli_query(
    cli_label: &str,
    login_hint: &str,
    bin: &Path,
    mut cmd: Command,
    stdin: Option<&str>,
) -> Result<String> {
    let dir = PrivateTempDir::create("query")?;
    cmd.current_dir(dir.path())
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    ProcessTree::prepare(&mut cmd);

    let mut child = cmd.spawn().with_context(|| {
        tr!(
            "启动本机 {cli_label} 失败: {}",
            "Could not start the local {cli_label}: {}",
            bin.display()
        )
    })?;
    let mut tree = ProcessTree::attach(&child);

    // Queries are far smaller than a pipe buffer, so this cannot block on a CLI that never reads.
    if let (Some(mut pipe), Some(text)) = (child.stdin.take(), stdin) {
        let _ = pipe.write_all(text.as_bytes()).await;
    }

    let finished = child.wait_with_output();
    tokio::pin!(finished);
    let Ok(output) = tokio::time::timeout(QUERY_TIMEOUT, &mut finished).await else {
        tree.kill();
        return Err(anyhow!(tr!(
            "{cli_label} 在 {}s 内没有响应，请检查网络或代理设置",
            "{cli_label} did not respond within {} s. Check your network and proxy settings",
            QUERY_TIMEOUT.as_secs()
        )));
    };
    tree.release();
    let output = output.with_context(|| {
        tr!(
            "读取 {cli_label} 输出失败",
            "Could not read the output of {cli_label}"
        )
    })?;

    let stdout = decode_output(&output.stdout);
    if !output.status.success() {
        let stderr = decode_output(&output.stderr);
        let raw = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(friendly_cli_error(
            cli_label,
            login_hint,
            raw,
            output.status.code(),
        ));
    }
    Ok(stdout)
}

async fn terminate(child: &mut Child, tree: &mut ProcessTree) {
    tree.kill();
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

/// A run only counts as finished when the CLI said so and an actual answer arrived.
fn check_cli_answer(
    cli_label: &str,
    login_hint: &str,
    received_answer: bool,
    got_done: bool,
) -> Result<()> {
    match (received_answer, got_done) {
        (true, true) => Ok(()),
        (true, false) => Err(anyhow!(tr!(
            "{cli_label} 响应中断：未收到完成事件，上面的答案可能不完整，可点「重生成」重试",
            "The response of {cli_label} was cut off before it was complete, so the answer above may be incomplete. Click \"Regenerate\" to try again"
        ))),
        (false, true) => Err(anyhow!(tr!(
            "{cli_label} 没有给出最终答案，可点「重生成」重试或更换模型",
            "{cli_label} did not give a final answer. Click \"Regenerate\" to try again, or choose another model"
        ))),
        (false, false) => Err(anyhow!(tr!(
            "{cli_label} 未返回任何内容（{login_hint}，或检查网络代理设置）",
            "{cli_label} did not return anything ({login_hint}, or check your network and proxy settings)"
        ))),
    }
}

pub(crate) fn format_cli_missing_error(display_name: &str, configured_path: &str) -> anyhow::Error {
    if configured_path.trim().is_empty() {
        anyhow!(tr!(
            "未找到本机 {display_name}（请确认已安装并在 PATH 中，或在设置中指定路径）",
            "Local {display_name} not found (make sure it is installed and in PATH, or enter its path in the settings)"
        ))
    } else {
        anyhow!(tr!(
            "未找到本机 {display_name}（当前路径配置：{}），请先安装或在设置中指定正确路径",
            "Local {display_name} not found (configured path: {}). Install it, or enter the correct path in the settings",
            configured_path.trim()
        ))
    }
}

pub(crate) fn friendly_cli_error(
    cli_label: &str,
    login_hint: &str,
    raw: &str,
    exit_code: Option<i32>,
) -> anyhow::Error {
    let lower = raw.to_lowercase();
    if lower.contains("unknown option")
        || lower.contains("unexpected argument")
        || lower.contains("unrecognized subcommand")
        || lower.contains("provided but not defined")
    {
        return anyhow!(tr!(
            "{cli_label} 版本过旧，不支持所需参数，请升级后重试（{}）",
            "This version of {cli_label} is too old for the options SSolver needs. Upgrade it and try again ({})",
            raw.trim().chars().take(180).collect::<String>()
        ));
    }
    if lower.contains("not logged in")
        || lower.contains("authentication")
        || lower.contains("unauthorized")
        || lower.contains("api key")
        || lower.contains("login")
    {
        return anyhow!(tr!(
            "{cli_label} 认证失败，{login_hint}（{}）",
            "{cli_label} could not authenticate: {login_hint} ({})",
            raw.chars().take(180).collect::<String>()
        ));
    }
    if raw.trim().is_empty() {
        anyhow!(tr!(
            "{cli_label} 执行失败（exit {exit_code:?}）",
            "{cli_label} failed (exit {exit_code:?})"
        ))
    } else {
        anyhow!(tr!(
            "{cli_label} 执行失败（exit {exit_code:?}）: {}",
            "{cli_label} failed (exit {exit_code:?}): {}",
            raw.trim().chars().take(260).collect::<String>()
        ))
    }
}

/// Stand-ins for the real CLIs, shared by the tests of every backend.
#[cfg(all(test, unix))]
pub(crate) mod mock {
    use super::*;

    pub(crate) struct ScriptDir(pub(crate) PathBuf);
    impl Drop for ScriptDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn make_mock_script(name: &str, body: &str) -> (ScriptDir, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "ssolver_mock_{name}_{}",
            crate::config::generate_token()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mock_cli.sh");
        install_script(&script, &format!("#!/usr/bin/env bash\n{body}\n"));
        (ScriptDir(dir), script)
    }

    pub(crate) fn install_script(script: &Path, text: &str) {
        let source = script.with_extension("source.txt");
        std::fs::write(&source, text).unwrap();
        // Let another process write the executable: a write handle opened here can leak into a
        // child that a parallel test forks, and running the script then fails with ETXTBSY.
        let installed = std::process::Command::new("install")
            .args(["-m", "755"])
            .args([source.as_path(), script])
            .status()
            .unwrap();
        assert!(installed.success());
    }

    pub(crate) fn sample_shots() -> Vec<CapturedImage> {
        vec![CapturedImage::for_test("Test")]
    }

    pub(crate) fn timeouts(idle: Duration) -> CliTimeouts {
        CliTimeouts {
            idle,
            total: Duration::from_secs(20),
            exit: Duration::from_secs(5),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_screenshots_are_private_and_removed_on_drop() {
        let shot = CapturedImage::for_test("m");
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

    #[test]
    fn decode_data_url_decodes_base64_payload() {
        let url = "data:image/jpeg;base64,SGVsbG8=";
        let bytes = decode_data_url(url).expect("decode base64");
        assert_eq!(bytes, b"Hello");
    }

    #[test]
    fn block_stream_only_adds_the_missing_newlines() {
        let mut block = BlockStream::default();
        block.start_block();
        assert_eq!(block.push("a\n"), "a\n");
        block.start_block();
        assert_eq!(block.push("b"), "\nb");
        assert_eq!(block.push("\n"), "\n");
        assert_eq!(block.push("\n"), "\n");
        block.start_block();
        assert_eq!(block.push("c"), "c");
    }

    #[test]
    fn undecodable_lines_do_not_affect_the_others() {
        // "不是" in GBK, as `cmd.exe` prints it on a Chinese Windows, between UTF-8 lines.
        let text = decode_output(b"first\nagy \xb2\xbb\xca\xc7\n\xe7\xad\x94\xe6\xa1\x88");
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "first");
        assert!(lines[1].starts_with("agy ") && lines[1].len() > 4);
        assert_eq!(lines[2], "答案");
    }

    #[test]
    fn outdated_cli_gets_an_upgrade_hint() {
        for raw in [
            "error: unknown option '--tools'",
            "error: unexpected argument '--ephemeral' found",
            "flags provided but not defined: -no-server",
        ] {
            let msg = friendly_cli_error("X", "请登录", raw, Some(1)).to_string();
            assert!(msg.contains("版本过旧"), "{msg}");
        }
    }

    #[test]
    fn timeouts_follow_the_setting_within_bounds() {
        let secs = |cli_timeout_secs| {
            let t = CliTimeouts::from_config(&AppConfig {
                cli_timeout_secs,
                ..AppConfig::default()
            });
            (t.idle.as_secs(), t.total.as_secs())
        };
        assert_eq!(secs(AppConfig::default().cli_timeout_secs), (300, 600));
        assert_eq!(secs(1200), (600, 1200));
        assert_eq!(secs(0), (30, 60));
        assert_eq!(secs(u32::MAX), (1800, 3600));
    }

    #[cfg(unix)]
    #[test]
    fn files_that_cannot_be_executed_are_skipped() {
        let (dir, script) = mock::make_mock_script("skip", "exit 0");
        let [first, second] = ["first", "second"].map(|name| dir.0.join(name));
        for d in [&first, &second] {
            std::fs::create_dir(d).unwrap();
        }
        std::fs::write(first.join("codex"), "a text file").unwrap();
        assert_eq!(find_executable(std::slice::from_ref(&first), "codex"), None);
        std::fs::copy(&script, second.join("codex")).unwrap();
        let found = find_executable(&[first, second.clone()], "codex");
        assert_eq!(found, Some(second.join("codex")));
    }

    /// A CLI installed by npm under nvm, for an app started from the desktop: neither the CLI nor
    /// the `node` it runs on is on `PATH`, and the CLI is a link.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_outside_path_is_found_and_runs() {
        let (home, _) = mock::make_mock_script("nvm", "");
        let versions = home.0.join(".nvm/versions/node");
        for version in ["v9.11.2", "v22.12.0", "v24.0.0"] {
            let bin = versions.join(version).join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            if version == "v24.0.0" {
                continue; // The CLI was not installed for this one.
            }
            // Prints the version it belongs to and the name the CLI was called with.
            mock::install_script(
                &bin.join("ssolver-mock-node"),
                &format!("#!/bin/sh\necho {version} \"${{1##*/}}\"\n"),
            );
            mock::install_script(&bin.join("cli.js"), "#!/usr/bin/env ssolver-mock-node\n");
            std::os::unix::fs::symlink("cli.js", bin.join("codex")).unwrap();
        }

        let found = find_executable(&fallback_dirs(&home.0), "codex").unwrap();
        assert_eq!(found, versions.join("v22.12.0/bin/codex"));
        let output = configure_command(&found, "").output().await.unwrap();
        assert_eq!(decode_output(&output.stdout), "v22.12.0 codex\n");
    }

    #[test]
    fn path_is_only_changed_for_a_cli_outside_it() {
        let [a, b, c] = ["a", "b", "c"].map(|name| std::env::temp_dir().join(name));
        let path = std::env::join_paths([&a, &b]).unwrap();
        assert_eq!(path_for_cli(&b.join("tool"), &path), None);
        assert_eq!(
            path_for_cli(&c.join("tool"), &path),
            Some(std::env::join_paths([&c, &a, &b]).unwrap())
        );
    }

    #[cfg(target_os = "windows")]
    mod windows_cli_tests {
        use super::*;

        struct TempWinDir(PathBuf);
        impl Drop for TempWinDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn make_temp_dir(tag: &str) -> TempWinDir {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "ssolver_win_cli_{}_{}_{}",
                tag,
                std::process::id(),
                nanos
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempWinDir(dir)
        }

        #[test]
        fn resolve_cli_binary_skips_posix_shim_and_strips_verbatim_prefix() {
            let dir = make_temp_dir("shim");
            let posix_shim = dir.0.join("codex");
            std::fs::write(&posix_shim, "#!/bin/sh\necho posix\n").unwrap();

            // A lone extensionless POSIX shell script is not a valid Win32 binary.
            assert_eq!(resolve_candidate_path(&posix_shim), None);

            // When `<name>.cmd` sits next to the POSIX shim (standard npm layout), pick `.cmd`
            // without a `\\?\` verbatim prefix.
            let cmd_shim = dir.0.join("codex.cmd");
            std::fs::write(&cmd_shim, "@echo off\necho 1.0\n").unwrap();
            let resolved = resolve_candidate_path(&posix_shim).expect("resolves .cmd");
            assert_eq!(resolved.extension().and_then(|e| e.to_str()), Some("cmd"));
            assert!(
                !resolved.to_string_lossy().starts_with(r"\\?\"),
                "unexpected verbatim prefix in {}",
                resolved.display()
            );

            // `.exe` takes precedence over `.cmd` when both exist.
            let exe_bin = dir.0.join("codex.exe");
            std::fs::write(&exe_bin, b"MZfake-exe").unwrap();
            let resolved_exe = resolve_candidate_path(&posix_shim).expect("resolves .exe");
            assert_eq!(
                resolved_exe.extension().and_then(|e| e.to_str()),
                Some("exe")
            );
        }

        #[tokio::test]
        async fn configure_command_executes_resolved_cmd_shim() {
            let dir = make_temp_dir("exec_cmd");
            std::fs::write(dir.0.join("tool"), "#!/bin/sh\necho bad\n").unwrap();
            std::fs::write(dir.0.join("tool.cmd"), "@echo off\necho mock-cli 1.0.0\n").unwrap();

            let direct_target = dir.0.join("tool");
            let resolved =
                resolve_cli_binary(&direct_target.to_string_lossy(), "tool").expect("cmd shim");
            let output = configure_command(&resolved, "")
                .arg("--version")
                .output()
                .await
                .expect("execute .cmd shim");
            assert!(output.status.success());
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains("mock-cli 1.0.0"),
                "unexpected stdout: {stdout}"
            );
        }
    }

    #[test]
    fn normalize_proxy_url_handles_empty_bare_host_and_schemes() {
        assert_eq!(normalize_proxy_url("  "), None);
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7897"),
            Some("http://127.0.0.1:7897".to_string())
        );
        assert_eq!(
            normalize_proxy_url("socks5://127.0.0.1:7891"),
            Some("socks5://127.0.0.1:7891".to_string())
        );
    }

    #[test]
    fn merged_no_proxy_ensures_loopback_entries_without_duplicates() {
        assert_eq!(
            merged_no_proxy(Some("localhost,example.com")),
            "localhost,example.com,127.0.0.1,::1"
        );
        assert_eq!(merged_no_proxy(None), "localhost,127.0.0.1,::1");
    }
}
