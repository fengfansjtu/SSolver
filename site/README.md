# SSolver 官网

静态网站，中文页是 `index.html`，英文页是 `en/index.html`，两页结构相同，改动时请一起改。右侧演示里的浮窗就是 `../src` 的真实界面：`overlay.ts` 代替 Tauri 后端，`answers.ts` 是预先写好的回答，`bridge.ts` 是网页与浮窗之间的接口。改动应用界面后重新构建，官网演示会随之更新。

```bash
npm run site:dev      # 本地预览
npm run site:build    # 类型检查并输出到 dist-site/，可部署到任意静态托管（根目录或子路径均可）
```

- 下载链接直达 GitHub 最新 Release 的文件，版本号和文件大小在浏览器里通过 GitHub API 读取。API 被限流时改问网站服务器的 `/latest-release`，它应返回 `https://github.com/fengfansjtu/SSolver/releases/latest` 跳转到的地址（纯文本）；两者都失败时，链接打开 Release 页面。安装包的文件名写在两个页面的 `data-asset` 里，改了命名要同步。
- 标题和键帽用的 `display.woff2` 只包含页面上出现的字。改了标题后运行 `python3 site/subset-font.py` 重新生成（需要 Noto Sans CJK、fonttools 和 brotli）。字体是 Noto Sans CJK SC Black，按 [SIL OFL 1.1](OFL.txt) 授权。
