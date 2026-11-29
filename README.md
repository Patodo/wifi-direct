# Wi-Fi 直连

一个 macOS Tauri 应用，为指定网站设置 Wi-Fi 直连。在 VPN 持续连接时，自动跟随 Wi-Fi 网关和域名 IPv4 的变化，更新 hosts 与静态路由。

## 使用

1. 添加域名，固定 IPv4 默认留空，由应用通过当前 Wi-Fi 查询。
2. 如果需要固定地址，可以手动填写 IPv4，应用优先使用填写的地址。
3. 点击「保存并应用」，按 macOS 提示完成管理员授权。
4. 删除一行并保存，会移除对应的 hosts 记录。如果该 IP 没有其他规则，应用也会移除它添加的静态路由。

后台服务每 10 秒检查 Wi-Fi 的 DHCP 网关和 DNS。自动规则的 DNS 查询绑定到 Wi-Fi 接口，使用该网络提供的 DNS 服务器，支持多个 IPv4、DNS 别名与备用 DNS，过滤 198.18.0.0/15 虚拟地址。路由更新后会核对系统选择的接口和网关，再写入 hosts。关闭窗口后后台服务继续运行。

## 开发与构建

仅支持 macOS。需要 Node.js、pnpm、Rust 和 Xcode Command Line Tools，安装方式见 [Tauri 构建依赖](https://v2.tauri.app/start/prerequisites/)。

```sh
pnpm install --frozen-lockfile
pnpm dev
```

检查、测试和打包：

```sh
pnpm check
pnpm test
pnpm build
```

应用输出到 `src-tauri/target/release/bundle/macos/WiFi Direct.app`。分发所需的 Apple 开发者签名与公证需自行配置。

若本机默认 SDK 与链接器不兼容，可在构建命令前设置 `SDKROOT`，指向本机已安装且兼容的 macOS SDK。

## GitHub Release

推送以 `v` 开头的版本 tag 后，GitHub Actions 自动检查、测试并打包支持 Apple Silicon 和 Intel 的 universal 应用，将 ZIP 和 SHA-256 校验文件发布到同名 Release。示例：

```sh
git tag v0.2.1
git push origin v0.2.1
```

构建中的应用版本取自 tag，无需提前手动修改三个版本文件。支持如 `v0.3.0-beta.1` 的预发布 tag，其 Release 会标为预发布。重复运行会覆盖同名附件。

Actions 页也可手动运行 `macOS release` 验证打包，手动运行只上传工作流产物。ZIP 内应用使用本地签名，尚未经过 Apple 开发者签名与公证，首次打开可能被 macOS 拦截。

## 代码目录

| 文件 | 用途 |
| --- | --- |
| `app/` | 规则编辑界面与状态显示 |
| `src-tauri/src/main.rs` | Tauri 命令与辅助程序入口 |
| `src-tauri/src/privileged.rs` | 管理员授权与辅助程序安装 |
| `src-tauri/src/network.rs` | 规则保存、网络检测、路由与 hosts 更新 |
| `src-tauri/src/dns.rs` | 绑定 Wi-Fi 接口的 DNS 查询 |

依赖锁文件随代码提交。本地工具链、生成的 Tauri schema、依赖目录及构建产物由 Git 忽略。

## 运行方式与边界

- 后台服务及配置位于 `/Library/Application Support/WiFiDirect`，launchd 定义位于 `/Library/LaunchDaemons/com.patodo.wifi-direct.plist`。
- 同一个 IP 上的其他 IPv4 流量也会直连。应用使用固定 IPv4 hosts 映射与系统路由，独立代理、自行解析地址或使用 IPv6 的客户端可能走其他路径。
- 自动解析失败时，界面显示错误，后台在下次检查时重试。断开 Wi-Fi 或解析失败后，自动规则可能恢复走 VPN。
- 手动指定的 IP 变化时，需要在界面更新。
- 已存在的同域名 hosts 记录或其他静态路由会提示冲突。
- 保留早期版本特定 hosts 标记的迁移兼容。保存对应规则时可以接管旧记录。

## 验证范围

自动检查覆盖旧静态路由识别、VPN 默认及缓存路由、旧配置读取、DHCP 多 DNS 和 DNS 别名及虚拟地址过滤。已有开发验证还覆盖应用启动、界面增删规则和 VPN 连接时的 Wi-Fi DNS 查询。

管理员授权后的系统写入、实际换 Wi-Fi 及长期后台运行仍需要在目标 Mac 验证。

## 移除后台服务

在应用里删除全部规则并保存，确认界面没有清理错误，然后执行：

```sh
sudo launchctl bootout system/com.patodo.wifi-direct
sudo rm /Library/LaunchDaemons/com.patodo.wifi-direct.plist
sudo rm -r '/Library/Application Support/WiFiDirect'
```
