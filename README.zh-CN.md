# Sakura LLM Gateway

高速、便携、智能、本地运行的大模型网关。

[English](README.md) | [简体中文](README.zh-CN.md) · 使用说明：[中文](doc/使用说明.md) | [English](doc/USAGE.md)

反馈 Bug 和功能建议进 QQ 群 348900172

## 功能亮点

+ 强大的免费额度限流适应能力，支持多指标排序的灵活轮询策略。
+ 支持 25 家免费额度上游提供商，内置教程。
+ 同时支持 Windows 和 Android 使用，单文件 0 依赖。
+ 支持多提供商和 API Key 的便捷管理。
+ 支持 Anthropic Messages 和 OpenAI Compatible 双协议接入和互相翻译。
+ 支持查看全方位（总览/按Key/按模型/按提供商）多维统计指标，支持查看过去 24 小时用量/请求情况。

## 实测数据

真实开发环境中（接入 33 个 Sensenova API Key ）实测 Kimi K3 短上下文平均首字延迟 ~4s，700K 超长上下文 ~15s，请求成功率 100%（首字延迟取决于上游模型本身，网关本身附加开销为毫秒级）

## 快速开始

在 [Release](https://github.com/sloxphrite73/sakura-llmgateway/releases) 页下载符合自身系统版本的二进制文件即可。

关于项目本身如何使用请参阅[使用说明](doc/使用说明.md)。

| 服务 | 地址 |
|------|------|
| OpenAI 兼容 API | `http://127.0.0.1:<池端口>/v1`（每池独立端口） |
| Anthropic API | `http://127.0.0.1:<池端口>/v1/messages` |
| Web 控制台 | `http://127.0.0.1:<管理端口>/`（单一管理端口） |

旧版默认 API `8000`、控制台 `8001` 仅供旧配置迁移参考；升级后旧单池配置自动迁移为 `default` 池，端口按配置保留。API 与管理服务仅监听 `127.0.0.1`。客户端 API 无入站认证；控制台无管理认证，但保留 Origin 环回守卫。请勿将服务暴露到非环回网络。

单进程可运行多个池：provider/model 与 filter/sort 全局共享，Key、运行态 cooldown、metrics 和统计按池隔离；每把 Key 仅属于一个池。各池可独立选择 `ttft` / `classic`，provider RPM/TPM 限额按跨池总量执行。池增删和端口变更需重启，启停与模式即时生效。配置导入整体校验后整体替换，导出包括共享配置、池及统计。详情见[使用说明](doc/使用说明.md)。

## 技术栈

- **Rust**（edition 2021）
- **axum + tokio + hyper**
- **reqwest (rustls)** 
- **rust-embed** 
- **serde / serde_json** 

## 开发

有意加入共同开发者请联系作者。

联系方式：

+ QQ：2183298801
+ 邮箱：sloxphrite73@gmail.com
+ 微信：altourant_
+ B站：Altourant

本项目不接受在与作者沟通交流之前的 Pull Request。

使用或基于本项目进行进一步开发请参阅 [开发指南](doc/开发指南.md)。

## 许可证

[PolyForm Noncommercial 1.0.0](LICENSE) 


本项目不接受商用和非开源使用。

注：v0.8.5-stable 及更早版本以 GPL-3.0 发布，已发布的副本仍按 GPL-3.0 授权；之后的版本适用 PolyForm Noncommercial 1.0.0。
注：v0.8.6-beta 与 v0.8.6-beta2 发布时附带署名附加条款，仍对已发布副本有效；该条款现已移除。

