/* Settings view — globals + config import/export + Android keep-alive section.
   Port of renderSettings() / saveSettings() / importConfig() / importLegacyConfig(). */

import React, { useRef } from 'react';
import { api } from '../api';
import { t, tp } from '../i18n';
import { toast } from '../toast';
import { useApp } from '../store';

declare global {
  interface Window {
    SakuraAndroid?: {
      setBarsTheme(t: string): void;
      setLandscape(b: boolean): void;
      openBatterySettings(): void;
      openAutostartSettings(): void;
    };
  }
}

export function SettingsView() {
  const { state, refresh, setTheme } = useApp();
  const s = state.data.status || ({} as Record<string, any>);
  const { themes, themeId } = state.data;
  const cooldownRef = useRef<HTMLInputElement>(null);
  const holdRef = useRef<HTMLInputElement>(null);
  const invalidRef = useRef<HTMLInputElement>(null);
  const quotaRef = useRef<HTMLInputElement>(null);
  const rlCapRef = useRef<HTMLInputElement>(null);
  const rlFreeRef = useRef<HTMLInputElement>(null);
  const transportRef = useRef<HTMLInputElement>(null);
  const readTimeoutRef = useRef<HTMLInputElement>(null);
  const hedgeCapRef = useRef<HTMLInputElement>(null);
  const hedgeDlRef = useRef<HTMLInputElement>(null);
  const proxyModeRef = useRef<HTMLSelectElement>(null);
  const proxyUrlRef = useRef<HTMLInputElement>(null);
  const apiPortRef = useRef<HTMLInputElement>(null);
  const uiPortRef = useRef<HTMLInputElement>(null);
  const authRef = useRef<HTMLInputElement>(null);
  const authKeysRef = useRef<HTMLInputElement>(null);
  const importRef = useRef<HTMLInputElement>(null);
  const importLegacyRef = useRef<HTMLInputElement>(null);

  const save = async () => {
    try {
      await api('PUT', '/api/settings', {
        default_cooldown_secs: +(cooldownRef.current ? cooldownRef.current.value : 0) || 60,
        max_hold_secs: +(holdRef.current ? holdRef.current.value : 0),
        api_port: +(apiPortRef.current ? apiPortRef.current.value : 0) || 8000,
        ui_port: +(uiPortRef.current ? uiPortRef.current.value : 0) || 8001,
        auth: {
          enabled: !!(authRef.current && authRef.current.checked),
          keys: (authKeysRef.current ? authKeysRef.current.value : '').split(',').map(x => x.trim()).filter(Boolean),
        },
        auth_invalid_secs: +(invalidRef.current ? invalidRef.current.value : 0) || 3600,
        quota_cooldown_secs: +(quotaRef.current ? quotaRef.current.value : 0) || 18000,
        // 0 = no cap (keep the historical window-drain estimate).
        rate_limit_cooldown_secs: +(rlCapRef.current ? rlCapRef.current.value : 0),
        rate_limit_assume_free: !!(rlFreeRef.current && rlFreeRef.current.checked),
        transport_error_cooldown_secs: +(transportRef.current ? transportRef.current.value : 0) || 1,
        upstream_read_timeout_secs: +(readTimeoutRef.current ? readTimeoutRef.current.value : 0) || 300,
        hedge_pool_cap: +(hedgeCapRef.current ? hedgeCapRef.current.value : 0) || 10,
        hedge_header_deadline_secs: +(hedgeDlRef.current ? hedgeDlRef.current.value : 0) || 2,
        // Outbound proxy (auto = follow HTTP_PROXY/HTTPS_PROXY env vars; direct =
        // never; manual = the URL below overrides everything).
        proxy_mode: proxyModeRef.current ? proxyModeRef.current.value : 'auto',
        proxy_url: proxyUrlRef.current ? proxyUrlRef.current.value.trim() : '',
      });
      await refresh();
      toast(t('已保存'));
    } catch (e) { console.error('saveSettings', e); toast(t('失败: ') + (e as Error).message); }
  };

  const exportConfig = () => { window.open('/api/config/export', '_blank'); toast(t('已触发下载')); };

  const importConfig = async (ev: React.ChangeEvent<HTMLInputElement>) => {
    const file = ev.target.files && ev.target.files[0];
    ev.target.value = '';
    if (!file) return;
    if (!confirm(tp('导入 {n} 将整体替换当前配置（含端口与鉴权设置），确定继续？', { n: file.name }))) return;
    try {
      const content = await file.text();
      JSON.parse(content);
      await api('POST', '/api/config/import', { content });
      await refresh();
      toast(t('导入成功'));
    } catch (e) { console.error('importConfig', e); toast(t('导入失败: ') + (e as Error).message); }
  };

  const importLegacyConfig = async (ev: React.ChangeEvent<HTMLInputElement>) => {
    // Selective merge: adopt only the imported config's providers (which carry
    // keys + models). Keep the current global settings untouched.
    const file = ev.target.files && ev.target.files[0];
    ev.target.value = '';
    if (!file) return;
    if (!confirm(tp('导入旧版配置 {n}？仅采纳提供商/Key/模型/智能冷却，保留当前全局设置。', { n: file.name }))) return;
    try {
      const content = await file.text();
      JSON.parse(content);
      await api('POST', '/api/config/import-legacy', { content });
      await refresh();
      toast(t('导入成功'));
    } catch (e) { console.error('importLegacyConfig', e); toast(t('导入失败: ') + (e as Error).message); }
  };

  return (
    <>
      <h2 className="board-title">{t('设置')}</h2>
      <div className="board-note">{t('全局设置 · 端口修改后重启生效')}</div>
      <div className="section">
        <div className="section-title">{t('基本')}</div>
        <div className="card card-pad">
          <div className="form-grid">
            <label className="field"><span>{t('默认冷却时间（秒）')}</span><input ref={cooldownRef} type="number" defaultValue={s.default_cooldown_secs != null ? s.default_cooldown_secs : 60} /></label>
            <label className="field"><span>{t('全冷却最长等待（秒）')}</span><input ref={holdRef} type="number" defaultValue={s.max_hold_secs != null ? s.max_hold_secs : 120} /></label>
            <label className="field"><span>{t('401/403 异常时长（秒）')}</span><input ref={invalidRef} type="number" defaultValue={s.auth_invalid_secs != null ? s.auth_invalid_secs : 3600} /></label>
            <label className="field"><span>{t('配额耗尽冷却（秒）')}</span><input ref={quotaRef} type="number" defaultValue={s.quota_cooldown_secs != null ? s.quota_cooldown_secs : 18000} /></label>
            <label className="field"><span>{t('限流冷却上限（秒，0=不限）')}</span><input ref={rlCapRef} type="number" defaultValue={s.rate_limit_cooldown_secs != null ? s.rate_limit_cooldown_secs : 0} /></label>
            <label className="field"><span>{t('传输失败冷却（秒）')}</span><input ref={transportRef} type="number" defaultValue={s.transport_error_cooldown_secs != null ? s.transport_error_cooldown_secs : 1} /></label>
            <label className="field"><span>{t('上游读取超时（秒）')}</span><input ref={readTimeoutRef} type="number" defaultValue={s.upstream_read_timeout_secs != null ? s.upstream_read_timeout_secs : 300} /></label>
            <label className="field"><span>{t('竞速池容量')}</span><input ref={hedgeCapRef} type="number" defaultValue={s.hedge_pool_cap != null ? s.hedge_pool_cap : 10} /></label>
            <label className="field"><span>{t('指针响应头等待（秒，超时入池）')}</span><input ref={hedgeDlRef} type="number" defaultValue={s.hedge_header_deadline_secs != null ? s.hedge_header_deadline_secs : 2} /></label>
            <label className="field"><span>{t('网络代理')}</span>
              <select ref={proxyModeRef} aria-label={t('网络代理')} defaultValue={s.proxy_mode || 'auto'}>
                <option value="auto">{t('自动（跟随环境变量）')}</option>
                <option value="direct">{t('直连')}</option>
                <option value="manual">{t('手动')}</option>
              </select>
            </label>
            <label className="field"><span>{t('代理地址')}</span>
              <input
                ref={proxyUrlRef}
                aria-label={t('代理地址')}
                placeholder="http://127.0.0.1:7890 · socks5://…"
                defaultValue={s.proxy_url || ''}
              />
            </label>
            <label className="field"><span>{t('429 视为不消耗配额')}</span><input ref={rlFreeRef} type="checkbox" defaultChecked={!!s.rate_limit_assume_free} /></label>
            <label className="field"><span>{t('API 端口')}</span><input ref={apiPortRef} type="number" defaultValue={s.api_port || 8000} /></label>
            <label className="field"><span>{t('UI 端口')}</span><input ref={uiPortRef} type="number" defaultValue={s.ui_port || 8001} /></label>
          </div>
          <div className="row" style={{ marginTop: '0.875rem' }}>
            <label className="row" style={{ gap: '0.375rem' }}>
              <input type="checkbox" ref={authRef} defaultChecked={!!(s.auth && s.auth.enabled)} />
              {' '}<span className="muted" style={{ fontSize: '0.8125rem' }}>{t('启用本地 API 鉴权')}</span>
            </label>
            <input ref={authKeysRef} placeholder={t('鉴权 Key，逗号分隔')} defaultValue={(s.auth && s.auth.keys || []).join(',')} style={{ flex: 1, minWidth: '15rem' }} />
            <button className="primary" onClick={save}>{t('保存设置')}</button>
          </div>
        </div>
      </div>
      <div className="section">
        <div className="section-title">{t('主题')} <span className="note">{t('点击卡片即时切换 · 保存在网关配置')}</span></div>
        <div className="mc-grid">
          {themes.map(th => (
            <div
              key={th.id}
              className={'mc theme-card' + (th.id === themeId ? ' active' : '')}
              onClick={() => setTheme(th.id)}
            >
              {th.preview ? <img className="theme-preview" src={'/themes/' + encodeURIComponent(th.id) + '/' + th.preview} alt="" /> : null}
              <div className="mc-top">
                <div>
                  <div className="mc-name theme-name">{th.name}</div>
                  <div className="mc-prov">{th.author}{th.version ? ' · v' + th.version : ''}</div>
                </div>
                <span className="pill">{th.mode === 'light' ? t('浅色') : t('深色')}</span>
              </div>
              {th.description ? <div className="mc-prov">{th.description}</div> : null}
            </div>
          ))}
          {themes.length === 0 && <div className="empty">{t('暂无数据')}</div>}
        </div>
      </div>
      <div className="section">
        <div className="section-title">{t('配置文件')}</div>
        <div className="card card-pad">
          <div className="row">
            <button onClick={exportConfig}>{t('导出配置')}</button>
            <button onClick={() => importRef.current && importRef.current.click()}>{t('导入配置')}</button>
            <button onClick={() => importLegacyRef.current && importLegacyRef.current.click()}>{t('导入旧版配置')}</button>
            <input type="file" ref={importRef} accept=".json,application/json" style={{ display: 'none' }} onChange={importConfig} />
            <input type="file" ref={importLegacyRef} accept=".json,application/json" style={{ display: 'none' }} onChange={importLegacyConfig} />
          </div>
          <div className="faint" style={{ fontSize: '0.75rem', marginTop: '0.625rem' }}>{t('gateway.json · 导入即时热生效')}</div>
          <div className="faint" style={{ fontSize: '0.75rem' }}>{t('旧版导入：仅采纳提供商/Key/模型/智能冷却，保留当前全局设置')}</div>
        </div>
      </div>
      {window.SakuraAndroid ? (
        <div className="section">
          <div className="section-title">{t('安卓后台保活')}</div>
          <div className="card card-pad">
            <div className="faint" style={{ fontSize: '0.8125rem' }}>{t('为防止系统（尤其小米/澎湃）清理后台：① 免除电池优化；② 允许自启动；③ 在最近任务页把本应用加锁')}</div>
            <div className="row" style={{ marginTop: '0.875rem', gap: '0.625rem', flexWrap: 'wrap' }}>
              <button onClick={() => window.SakuraAndroid!.openBatterySettings()}>{t('免除电池优化')}</button>
              <button onClick={() => window.SakuraAndroid!.openAutostartSettings()}>{t('打开自启动设置')}</button>
            </div>
            <div className="faint" style={{ fontSize: '0.75rem', marginTop: '0.625rem' }}>{t('自启动权限只能由你手动开启（系统不允许应用代开）；另外建议在最近任务页长按本应用卡片选择「锁定」。开机后网关会自动启动。')}</div>
          </div>
        </div>
      ) : null}
    </>
  );
}
