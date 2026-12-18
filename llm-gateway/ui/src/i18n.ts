/* i18n (zh identity / en lookup).
   t() returns its arg unchanged in zh; in en it looks up EN.
   Parametrized strings use {param} placeholders, replaced by the caller. */

export type Lang = 'zh' | 'en';

let current: Lang = 'zh';
export function setLang(l: Lang): void {
  current = l;
  try { localStorage.setItem('lang', l); } catch (_) { /* ignore */ }
}
export function getLang(): Lang { return current; }
export function initLang(): Lang {
  try { current = localStorage.getItem('lang') === 'en' ? 'en' : 'zh'; } catch (_) { current = 'zh'; }
  return current;
}

const EN: Record<string, string> = {
  '控制台':'Console', '运行中':'Running',
  '导航':'Navigate', 'Key 池':'Key pool',
  '当前池':'Active pool', '网关池':'Gateway pools', '池名称':'Pool name', '池状态':'Pool status',
  'API 端口（留空自动分配）':'API port (blank = auto-assign)', '新建池':'Create pool',
  '池已创建，重启后监听':'Pool created; listener starts after restart', '监听端口':'Bound port',
  '尚未监听':'Not listening', 'Key 数':'Keys', '在途请求':'In-flight requests',
  '池端口或池列表有待重启生效的变更':'Pool/listener changes require a restart',
  '重启后生效':'Takes effect after restart', '删除池 {name}？在途请求：{n}':'Delete pool {name}? In-flight requests: {n}',
  '将 Key 转移到池 {name}？冷却状态将重置。':'Transfer key to pool {name}? Cooldown state will reset.',
  'Key 已转移':'Key transferred', '转移到池':'Move to pool', '转移':'Transfer',
  '请填写池名称':'Enter a pool name', '每个池使用独立的本机 API 端口；池增删和端口修改需重启，启停即时生效。':'Each pool has its own localhost API port. Adding/removing pools or changing ports requires a restart; enable/disable takes effect immediately.',
  'API 无客户端鉴权，仅监听本机，请勿对外暴露。':'The API has no client authentication and listens only on localhost; do not expose it publicly.',
  '当前池已停用，新请求将被拒绝':'This pool is disabled; new requests will be rejected.',
  '统计':'Stats', '提供商':'Providers', '模型':'Models', '策略':'Strategy', 'API Key':'API Keys', '设置':'Settings',
  '可用':'Ready', '冷却':'Cooling', '冷却中':'Cooling', '异常':'Invalid',
  '概览':'Overview', '网关全局快照':'Gateway global snapshot',
  '可用 Key':'Available keys', '异常 Key':'Invalid keys', '模型条目':'Model entries', '模型组':'Model groups',
  '提供商概览':'Provider overview', '点行进详情':'Click row for detail',
  '协议':'Protocol', 'token 余额':'Token balance', '账单余额':'Bill balance', 'RPM':'RPM', 'TPM':'TPM', 'Key':'Key',
  '不限':'Unlimited',
  '+ 添加':'+ Add',
  '基本信息':'Basic info', '名称':'Name', 'Base URL':'Base URL',
  '配额与速率':'Quota & rate',
  '配额重置时间':'Quota reset time', '重置配额（token）':'Reset quota (tokens)', '重置配额':'Reset quota', '采用自动检测结果':'Use auto-detection',
  '保存':'Save', '删除提供商':'Delete provider',
  '冷却 · 剩 {cd}s':'Cooling · {cd}s left', '智能冷却时长':'Smart cooldown',
  '模型信息':'Model info', '模型组管理':'Model groups',
  '从上游获取模型（演示）':'Fetch models from upstream (demo)',
  '上下文':'Context', '输入':'Input', '输出':'Output', '启用':'Enabled', '禁用':'Disabled', '无':'None',
  '图片输入':'Image input', '支持图片':'Supports images', '模型设置':'Model settings', '搜索模型 / 别名':'Search models / aliases',
  '← 返回':'← Back',
  'tokens':'tokens', '¥/1M tok':'¥/1M tok', '是':'Yes', '否':'No', '添加':'Add', '取消':'Cancel',
  '组名':'Group', '成员 (provider · model)':'Members (provider · model)', '成员数':'Count', '编辑':'Edit',
  '+ 新建模型组':'+ New group',
  '暂无可用模型':'No models available', '选择模型':'Select model', '已编组':'Grouped',
  '策略预设':'Strategy presets',
  'TTFT 优先':'TTFT first', '经典顺序':'Classic sequential', '当前':'current',
  '成功率':'Success rate',
  '精确 (provider,model) 轮换 Key - 当前行为，零惊喜':'Exact (provider,model) key rotation - current behavior, zero surprise',
  '模型优先 - 跨提供商同模型':'Model priority - cross-provider same model', '提供商优先 - 换模型':'Provider priority - switch model', '可用优先 - 所有候选':'Availability priority - all candidates',
  '已回收 {n} 把':'{n} recycled',
  '全部':'All', '粘贴 API Key，多个每行一个可批量添加':'Paste API key; multi-line for batch add', '批量添加':'Batch add',
  '删除所有无效 Key':'Delete all invalid keys',
  '状态':'Status', '请求数':'Requests', '最近错误':'Last error', '操作':'Actions', '账单':'Bill',
  '显示':'Show', '复制':'Copy', '删除':'Delete', '从剪贴板粘贴':'Paste from clipboard', '已复制':'Copied',
  '总览':'Overview', '过去 24 小时请求':'Past 24h requests', '过去 24 小时 Token 用量':'Past 24h token usage',
  '按提供商':'By provider', '按模型':'By model', '按 API Key':'By API key',
  '成功请求':'Successful requests', '失败请求':'Failed requests', '换 Key 次数':'Key rotations', 'Token 总消耗':'Total tokens',
  '成功':'Success', '失败':'Fail', 'Token 消耗':'Tokens',
  '{h}:00 · 成功 {ok} / 失败 {fail}':'{h}:00 · {ok} ok / {fail} fail', '{h}:00 · {n} tok':'{h}:00 · {n} tok',
  '基本':'Basic',
  '默认冷却时间（秒）':'Default cooldown (s)', 'API 端口':'API port', 'UI 端口':'UI port',
  '保存设置':'Save settings',
  '全冷却最长等待（秒）':'Max hold when all cooling (s)',
  '竞速池容量':'Racing pool cap', '指针响应头等待（秒，超时入池）':'Pointer header wait (s, then pool)',
  '401/403 异常时长（秒）':'401/403 bench time (s)', '配额耗尽冷却（秒）':'Quota-exhausted cooldown (s)',
  '配置文件':'Config file', '导出配置':'Export config', '导入配置':'Import config', '导入旧版配置':'Import legacy config',
  '添加提供商':'Add provider',
  '自定义提供商':'Custom provider', '已有的提供商':'Existing providers', '免费目录':'Free catalog', '添加：':'Add: ',
  '托管模型':'Managed models', '添加模型 id':'Add model id', '删除模型':'Delete model', '粘贴 API Key':'Paste API key',
  '切换语言 / switch language':'切换语言 / switch language',
  '从上游获取模型':'Fetch models from upstream', '启用/禁用':'Enable/Disable', '上游':'Upstream',
  '策略管理':'Strategy management',
  '隐藏':'Hide', '每小时一柱':'One bar per hour', '请求':'Requests', '从免费目录选择':'Pick from free catalog',
  '利用率':'Utilization', '实测容量':'Measured capacity',
  /* feedback strings for the wired (real-API) mutations — no new UI elements */
  '删除该提供商及其所有 Key？':'Delete this provider and all its keys?',
  '删除该 Key？':'Delete this key?',
  '导入 {n}？':'Import {n}?',
  '暂无数据':'No data yet', '暂无提供商，点击「+ 添加」创建':'No providers yet — click "+ Add" to create one',
  /* toast feedback strings for wired (real-API) mutations */
  '已保存':'Saved', '已删除':'Deleted', '添加成功':'Added', '添加失败: ':'Add failed: ',
  '导入成功':'Imported', '导入失败: ':'Import failed: ', '已触发下载':'Download started',
  '安卓后台保活':'Android background keep-alive',
  '免除电池优化':'Exempt battery optimization', '打开自启动设置':'Open autostart settings',
  '未找到该 Key':'Key not found', '失败: ':'Failed: ',
  /* api-key metric seed editor (spec §2.2 手动 seed) */
  'Seed':'Seed', '预置':'Seed', '指标预置':'Metric seed',
  '名字':'Name', '编辑Key信息':'Edit key info', '留空 = 显示掩码 Key':'Empty = show masked key',
  '粘贴 API Key，多个每行一个；可在 Key 前加名字，空格分隔':'Paste API keys, one per line; optionally prefix each with a display name separated by a space',
  '无实测史时的预置初值，有实测后自动覆盖；留空 = 清除':'Preset initial values used before any live measurement; auto-overridden once measured; empty = clear',
  /* upstream-fetch auto-import + model-group editor + readonly hints */
  '请先选择提供商':'Pick a provider first', '拉取中…':'Fetching…', '拉取失败: ':'Fetch failed: ',
  '上游未返回任何模型':'Upstream returned no models', '新添加 {n} 个模型':'Added {n} models',
  '无后端':'No backend',
  '添加成员':'Add member', 'provider':'provider', 'upstream model':'upstream model',
  '删除该模型组？':'Delete this model group?', 'K':'K',
  /* theme picker */
  '主题':'Themes', '点击卡片即时切换 · 保存在网关配置':'Click a card to apply instantly · saved in gateway config',
  '浅色':'Light', '深色':'Dark',
  /* network proxy (proxy-settings consensus) */
  '网络代理':'Network proxy', '自动（跟随环境变量）':'Auto (follow env vars)', '直连':'Direct', '手动':'Manual',
  '代理地址':'Proxy URL', '代理模式':'Proxy mode', '跟随全局':'Follow global', '自定义代理':'Custom proxy',
  '覆盖全局代理设置 · 环回地址永远直连':'Overrides the global proxy · loopback is always direct',
  '连通性':'Connectivity', '测试连接':'Test connection', '测试中…':'Testing…',
  '连通 · HTTP {code} · {ms}ms':'Reachable · HTTP {code} · {ms}ms',
  '不通 · {ms}ms · {err}':'Unreachable · {ms}ms · {err}',
};

export function t(k: string): string {
  return current === 'en' ? (EN[k] != null ? EN[k] : k) : k;
}

/** t() + {param} substitution, e.g. tp('已回收 {n} 把', { n: 3 }) */
export function tp(k: string, params: Record<string, string | number>): string {
  let s = t(k);
  for (const [key, v] of Object.entries(params)) s = s.replace('{' + key + '}', String(v));
  return s;
}
