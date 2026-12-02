# 更新日志

## [v0.8.7-beta] — 2026-12-02

网络代理（全局三态 + 每提供商覆盖，保存即热生效）与配置文件选址改 exe 旁优先；策略页砍掉 dry-run。

### 新增

- **网络代理设置**（全局 + 每提供商两级）：
  - 全局三态 `proxy_mode`：`auto`（默认 = 精确现状，跟随 `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY` 环境变量）/ `direct`（显式永直连）/ `manual`（`proxy_url` 覆盖一切，环境变量出局）；设置页可改，**保存即热生效**。
  - 每提供商三态覆盖 `providers[].proxy_mode`：`inherit`（默认，跟随全局）/ `direct`（混合池国产直连）/ `manual`（自定义 URL，无视全局）；提供商详情可改，同样热生效。
  - 代理地址支持 `http(s)://[user:pass@]host:port` 与 `socks5://`/`socks5h://`（h = 域名由代理解析；reqwest `socks` feature 为空 feature，零新依赖），凭据可内嵌。
  - **环回硬规则**：base_url 为 localhost / 127.0.0.1 / ::1 的上游永远直连，任何模式任何覆盖都不例外（mock_upstream 与本机测试上游永不被代理误伤）。
  - 提供商详情「测试连接」按钮：按**表单草稿值**经生效代理 GET 该提供商 base_url，10s 超时；任何 HTTP 状态码（含 404/401）= 连通，传输错误/超时 = 不通；结果内联显示（含耗时）。
  - 作用范围：上游推理（含 ttft 每一发 fire）、count_tokens 透传、上游模型列表拉取、余额轮询走各提供商生效配置；GitHub 免费目录刷新走全局配置。
  - 校验：`manual` 必须带合法 URL、任何非空 URL 必须合法（保存/导入时 400 拒绝；启动加载宽松降级为 auto/inherit 并告警——绝不拒绝启动）。
  - 顺带修复：`upstream_read_timeout_secs` 原本改了不生效（客户端仅启动时构建一次）——随代理客户端重建机制一并真热生效。
- **配置文件选址改为 exe 旁优先**：exe 旁 → 用户数据目录（`%LOCALAPPDATA%\sakura-llmgateway`，在此找到的原样迁移到 exe 旁、旧文件保留不删）→ 一次性 cwd 救援（仅当两处主位置均无可用配置）→ 都没有则在 exe 旁创建；之后只读写 exe 旁这一份。每位置先本体后同目录 `.bak` 自愈再下探；全部损坏时报 UNREADABLE 且不覆写任何文件（维持既有内存默认行为）。`--config` 显式路径与 Android/start.bat 启动方式不受影响。

### 变更

- 策略页移除「演示 / dry-run」区与配套的 `POST /api/strategy/dry-run` 端点、`select_preview` 及相关类型/UI 状态（预设卡片保留，路由模式仍经 `gateway.json` 切换）——UI 移除后零调用即删（同 v0.8.6 移除手动策略编辑器与零调用函数的先例）。

### 升级说明

- 配置向后兼容，旧 `gateway.json` 可直接使用（代理字段缺省 = `auto`/`inherit`）。
- 依赖环境变量代理的用户：默认「自动」态行为不变。注意 Windows「系统设置」里的代理本就不被读取（reqwest 只认环境变量），需要请改用「手动」。
- 升级后首次启动：若 exe 旁无配置而用户数据目录（`%LOCALAPPDATA%`）有，会自动原样迁移到 exe 旁（含统计；旧文件保留）。此后配置、统计与日志都在 exe 旁。
- 外部调用 `/api/strategy/dry-run` 的脚本需注意：该端点已移除。

单元测试 123 项通过（新增 16 项：代理校验/环回判定/决策矩阵/配置往返/选址与迁移矩阵）。端到端冒烟：选址迁移横幅、假全局 manual 代理下环回提供商 200、测试端点 404=通、热重建后 200、双 400 校验。

## [v0.8.6-stable] — 2026-11-27

### 新增

- `strategy.mode` 路由模式（默认 `ttft` 对冲竞速，`classic` 保留原行为）。
- `hedge_pool_cap` / `hedge_header_deadline_secs` 竞速参数，设置页可改。
- K 排序键实测 TPM 余量因子（无 `tpm_limit` 时自动学习）。
- 内置主题 `github-dark` / `dracula` / `glass` / `anime`。
- 日志按大小轮转（16MB × 3 份）。
- 非流式请求与对冲胜者日志行。
- `doc/bug-ledger.md` 事故档案、`doc/长程开发TTFT基准.md` 测试规范。

### 修复

- 中文流因 UTF-8 字符边界裁剪 panic 导致中途断连。
- Windows 反斜杠可绕过主题路径守卫读取任意文件。
- 翻译管道跨 chunk 解析丢弃部分 JSON 并损坏多字节字符。
- admin 面加 Origin 环回校验，阻断跨站 CSRF。
- 长上下文 prefill 被 120s 读超时误判为网络错误并换 Key 重发。
- 日志终端写入阻塞请求线程，改为有界 channel + 专职写线程。

### 变更

- 策略页移除排序键手动选择与过滤器开关，路由策略变更改经 `gateway.json`。
- 竞速胜负判定从「首字节」改为「首个生成 token」。
- 许可证移除署名附加条款。
- 移除不再使用的 `learned_cooldown` / `max_attempts` / `has_token_balance_api` 字段及八个零调用函数。

### 升级说明

- 配置向后兼容，旧 `gateway.json` 可直接使用。
- 默认路由变为 `ttft`（对冲竞速并发发给多把 Key）——付费上游请设 `"strategy": {"mode": "classic"}`。
- 单元测试 104 项通过。

## [v0.8.6-beta2] — 2026-11-11

控制台重写为 React 18 + TypeScript，并修复 token 记账、429/401 分级与配置持久化三类长期问题。构建在本地完成。

### 新增

- 控制台重构：六个视图全部移植，交互与旧版保持一致；构建产物嵌入单文件 exe，构建 exe 不再依赖 Node。
- 主题系统：`themes/<id>/` 下由 `theme.json`、css/js 与可选预览图组成；内置 sakura-dark / sakura-light，支持外部 `themes/` 覆盖与运行时切换，选择持久化到 `gateway.json`。
- 设置项：`auth_invalid_secs`（默认 1h）、`quota_cooldown_secs`（默认 5h）。
- 运行时日志 `sakura-gateway.log`：轮换、冷却、异常同时输出到终端与文件；每请求一行 `[req]`，含 ttfb、首字延迟、总时长、字节数、token 数及来源。
- 配置路径三级兜底：工作目录 → exe 所在目录 → `%LOCALAPPDATA%`，启动时打印实际使用的路径。

### 修复

- **token 记账**：修复流式 usage 缺失的四个成因——OpenAI 未请求 usage、Anthropic 将 usage 拆分在 `message_start` 与 `message_delta`、usage 事件跨 TCP chunk 被切分、客户端收到 `[DONE]` 即断开后回落为本地估算。上游不报 usage 时改用 BPE 分词计数，不再按字符数估算。
- **429/401 分级**：仅 401/403 判为异常（隔离 1h）；配额耗尽改按冷却 5h 处理，优先采用上游 `Retry-After`；限流信号优先于配额标记，避免正常限流被误判为配额耗尽而整池隔离。
- **配置持久化**：写入改为 `写临时文件 → fsync → rename`，保留 `gateway.json.bak`；全零或损坏的配置自动从备份还原；加载失败时区分"读不出来"与"写不下去"。
- **上游连接**：新增 120s 读超时（此前仅 600s 总超时，上游停顿时请求可能挂起十分钟以上）。
- **控制台**：修复预览空白、模型列表左偏、首屏加载失败无重试、提供商探测值不随轮询刷新。
- **启动**：配置不可写时不再静默退出（写 `startup-error.log` 并等待确认）；端口回退等待由约 17.5s 缩短至约 4s。

### 变更

- 策略排序键维持 A–K（开发期间临时新增的 L 已合并删除）。
- 文档：使用说明重写；开发指南改为 React 构建链，补充主题系统与完整性标签排障。

### 升级说明

- 配置向后兼容，旧 `gateway.json` 可直接使用。
- 首次保存后会在配置旁生成 `gateway.json.bak`，为正常的恢复副本。
- 若此前启动横幅显示 `NOT WRITABLE`，建议删除 `%LOCALAPPDATA%\sakura-llmgateway\gateway.json` 中的空配置后重新启动。
- 控制台版本串显示 `v0.8.6-beta2`。

### 已知问题

- 上游首字节耗时波动较大（0.7s–22s），偶发单请求总时长超过 100s。
- TPM 打满时单个请求会轮换多把 Key，属预期行为。
- 从受限环境复制的 exe 可能带 Low 完整性标签，需执行 `icacls /setintegritylevel Medium`。

实测：长上下文请求的记账结果与上游 usage 一致（556,886 token 量级）；单元测试 85 项通过。
