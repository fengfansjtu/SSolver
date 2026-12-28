# 更新日志 / Changelog

## v0.3.1

### 更新内容
- **数学公式渲染**：接入 KaTeX 离线渲染行内（`$...$`、`\(...\)`）与块级（`$$...$$`、`\[...\]`）LaTeX 公式，支持划选复制还原为源码。
- **修复松散列表显示异常**：修复列表项之间有空行时，粗体、行内代码、公式及任务列表被错误显示为 HTML 源码的问题。

### What's Changed
- **LaTeX math rendering**: Render inline (`$...$`, `\(...\)`) and display (`$$...$$`, `\[...\]`) formulas offline with KaTeX, preserving TeX source on text selection copy.
- **Fix spaced list rendering**: Fix bold text, inline code, formulas and task checkboxes rendering as raw HTML in lists with blank lines between items.

## v0.3.0

### 更新内容
- **新增英文界面与英文解答**：支持简体中文与英文，全新安装默认跟随系统语言，旧版升级默认保持中文，可在设置最上方切换。
- **官网与直链下载**：上线中英文官网与实时交互演示。

### What's Changed
- **English interface and answers**: Full English & Chinese UI, tray menu, messages and prompts. New installs follow the system language; upgrades from earlier versions stay in Chinese until changed in Settings.
- **Official website**: Added bilingual website with live interactive demo and direct release downloads.

## v0.2.0

### 更新内容
- **应用内自动更新**：支持启动时及每日检查新版本、签名校验与一键更新重启。
- **CLI 与体验优化**：增强本地 CLI 发现、进程树清理、窗口自动高度与快捷键稳定性。

### What's Changed
- **In-app updates**: Automatic update checks with signature verification and one-click update & restart.
- **CLI & UX improvements**: Improved local CLI discovery, process cleanup, auto-height and hotkey reliability.
