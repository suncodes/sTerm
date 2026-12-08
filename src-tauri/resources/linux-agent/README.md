# WSL 原生辅助程序

此目录的静态 musl 可执行文件由 `npm run wsl-agent:build` 生成，包含 x64 与 ARM64。二进制与生成清单不提交 Git；CI 在 Linux 构建后传给 Windows 打包任务。

开发构建需要 Rust 的 `x86_64-unknown-linux-musl` 与 `aarch64-unknown-linux-musl` 标准库目标，以及可用的 `rust-lld` 链接器。使用项目根目录的构建脚本生成资源后，Windows 构建只消费资源，不要求最终用户安装工具链。

```shell
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
npm run wsl-agent:build
npm run wsl-agent:check
```

构建脚本使用当前 Rust 工具链自带的 `rust-lld`，不要求额外的 C 交叉编译器。只有源码摘要与产物 SHA-256 均匹配时才复用已有资源；清单或对应架构文件缺失会阻止正式打包。CI 的 Linux job 运行原生测试、生成两种架构资源并上传 artifact，Windows job 下载后打包。

辅助程序只用于 WSL，协议版本为 2；最终用户无需 Python、Rust 或 GCC。源码与测试位于 `linux-agent/`。
