# SSolver 官网

静态网站，中文页是 `index.html`，英文页是 `en/index.html`，两页结构相同，改动时请一起改。右侧演示里的浮窗就是 `../src` 的真实界面：`overlay.ts` 代替 Tauri 后端，`answers.ts` 是预先写好的回答，`bridge.ts` 是网页与浮窗之间的接口。改动应用界面后重新构建，官网演示会随之更新。

```bash
npm run site:dev      # 本地预览
npm run site:build    # 类型检查并输出到 dist-site/，可部署到任意静态托管（根目录或子路径均可）
```

- 下载区的版本号、文件大小和直链在浏览器里读取 GitHub 最新 Release；读取失败时，链接指向 Release 页面。
- 标题和键帽用的 `display.woff2` 只包含页面上出现的字。改了标题后运行 `python3 site/subset-font.py` 重新生成（需要 Noto Sans CJK、fonttools 和 brotli）。字体是 Noto Sans CJK SC Black，按 [SIL OFL 1.1](OFL.txt) 授权。
