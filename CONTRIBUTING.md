# 参与贡献

简体中文 | [English](CONTRIBUTING.en.md)

欢迎提交 Issue 和 Pull Request。

## 贡献授权条款

SSolver 同时以 [PolyForm Noncommercial 1.0.0](LICENSE.md) 和商业授权两种方式发布，因此合并外部代码前需要贡献者同意以下条款。提交 Pull Request 并勾选其中的确认项，即表示你同意：

1. 贡献的内容由你本人创作，或你有权按本条款提交；如果版权属于你的雇主，你已取得其许可。
2. 你的贡献以 PolyForm Noncommercial License 1.0.0 授权给所有人。
3. 你另外授予项目维护者 [fengfansjtu](https://github.com/fengfansjtu) 一项永久、全球、非独占、免费、不可撤销的许可，可以使用、复制、修改、分发你的贡献，并以其他许可协议（包括商业授权）再授权，其中包括实施该贡献所必需的专利许可。

你仍然保留自己贡献的版权，可以把它用在任何其他地方。

贡献中如果包含第三方代码，请在 Pull Request 里写明来源和许可协议。GPL、AGPL 等要求衍生作品以相同协议发布的代码，以及禁止商用的代码，都无法合并，因为它们与本项目的授权方式冲突。

本条款提供中文和[英文](CONTRIBUTING.en.md)两个版本，内容不一致时以中文版为准。

## 提交前检查

```bash
npm ci
npm test
npm run build
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
```
