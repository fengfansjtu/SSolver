# Contributing

[简体中文](CONTRIBUTING.md) | English

Issues and pull requests are welcome.

## Contribution terms

SSolver is released both under [PolyForm Noncommercial 1.0.0](LICENSE.md) and under commercial licenses, so contributors have to agree to the following terms before outside code can be merged. By opening a pull request and ticking its confirmation box, you agree that:

1. You created the contribution yourself, or you have the right to submit it under these terms. If your employer owns the copyright, you have obtained its permission.
2. Your contribution is licensed to everyone under the PolyForm Noncommercial License 1.0.0.
3. You additionally grant the project maintainer, [fengfansjtu](https://github.com/fengfansjtu), a perpetual, worldwide, non-exclusive, royalty-free, irrevocable license to use, copy, modify and distribute your contribution, and to sublicense it under other license terms, including commercial licenses. This includes the patent licenses necessary to practice the contribution.

You keep the copyright to your contribution and may use it anywhere else.

If your contribution contains third-party code, state its source and license in the pull request. Code under licenses such as the GPL or AGPL, which require derivative works to be released under the same license, and code that prohibits commercial use cannot be merged, because they conflict with the way this project is licensed.

These terms are provided in Chinese and English. If the two versions differ, the [Chinese version](CONTRIBUTING.md) prevails.

## Checks before submitting

```bash
npm ci
npm test
npm run build
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
```
