# 更新日志

## 多池设计

- 单进程支持多个 API 池；provider/model 配置共享，Key、运行时 cooldown 与 stats 按池隔离。每把 Key 只能归属一个池；转移 Key 时清除其运行态冷却与 metrics，历史统计留在原池。
- 每池使用独立 API 端口，仅绑定 `127.0.0.1`；控制台使用唯一管理端口并仅绑定 `127.0.0.1`。管理端无管理认证，现有 Origin 环回守卫保留；客户端 API 不再执行入站认证。
- `ttft` / `classic` 为每池独立模式；filter/sort 为全局共享。Provider RPM/TPM 上限跨池合计生效。
- 旧单池配置迁移为 `default` 池；旧客户端认证配置丢弃。新增池端口从现有最大端口 +1 起向后寻找可用端口并固定；端口冲突时该池启动失败，其他池仍可运行。
- 池增删和端口变更需重启；池启停与模式切换即时生效。禁用池保留 listener 并拒绝新请求，在途请求允许完成；删除池须无 Key、等待 inflight 清零，且至少保留一个池。
- 配置导入先整体校验，成功后整体替换；导出包含共享配置、所有池及统计。
- 新增 OpenAI Responses API `POST /v1/responses`，经统一池路由支持非流式、文本 SSE、非流式 function tools 和常用 JSON 格式；暂不支持流式工具调用及 `previous_response_id` 服务端会话续接。

## [v0.8.7-beta2] — 2026-12-07

### 新增

- 模型卡片「图片输入」开关（启用开关左侧，点击即生效）。
- 模型页搜索框：按模型 id / 别名子串过滤（不区分大小写），叠加提供商筛选。
- `[req]` 日志行新增 `tlast`（最后一个生成 token 时刻）：`total − tlast` 即流尾间隙，可区分「模型仍在出不可见 token（reasoning / 工具参数）」与「真挂起」。

### 变更

- 移除模型详情/编辑页及配套端点（`price-table` / `context-length` / `aliases` 增删），上下文长度、价格、别名经 `gateway.json` 编辑（同策略模式先例）；卡片保留只读显示。

## [v0.8.7-beta] — 2026-12-02

### 新增

- `proxy_mode` 全局网络代理三态（`auto` 默认跟随环境变量 / `direct` / `manual`），设置页可改，保存即热生效。
- 每提供商 `proxy_mode` 覆盖（`inherit` 默认 / `direct` / `manual` 自定义 `proxy_url`），提供商详情可改。
- 代理地址支持 `http(s)://`（凭据可内嵌）与 `socks5(h)://`。
- 环回上游（localhost / 127.0.0.1 / ::1）永远直连，不受任何代理设置影响。
- 提供商详情「测试连接」按钮：按表单草稿 GET 一次 base_url，任何状态码即连通。
- 配置文件选址改 exe 旁优先，用户数据目录找到的配置启动时原样迁移到 exe 旁（旧文件保留）。

### 修复

- `upstream_read_timeout_secs` 修改后不生效（客户端仅在启动时构建一次），改为随配置变化热生效。

### 变更

- 策略页移除「演示 / dry-run」区及 `/api/strategy/dry-run` 端点，预设卡片保留。

### 升级说明

- 配置向后兼容，旧 `gateway.json` 可直接使用（代理字段缺省 = `auto` / `inherit`）。
- 环境变量代理用户行为不变；Windows 系统设置里的代理本就不被读取。
- 外部调用 `/api/strategy/dry-run` 的脚本需改用配置文件或控制台。
- 单元测试 123 项通过。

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
