/* Settings view — globals + config import/export + Android keep-alive section.
   Port of renderSettings() / saveSettings() / importConfig() / importLegacyConfig(). */

import React, { useRef, useState } from 'react';
import { api } from '../api';
import { t, tp } from '../i18n';
import { toast } from '../toast';
import { useApp } from '../store';
import type { PoolInfo } from '../types';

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

function PoolCard({ pool, onRefresh }: { pool: PoolInfo; onRefresh: () => Promise<void> }) {
  const { state, setActivePool } = useApp();
  const [name, setName] = useState(pool.name);
  const [port, setPort] = useState(String(pool.api_port));
  const [enabled, setEnabled] = useState(pool.enabled);
  React.useEffect(() => { setName(pool.name); setPort(String(pool.api_port)); setEnabled(pool.enabled); }, [pool.id, pool.name, pool.api_port, pool.enabled]);
  const toggleEnabled = async (value: boolean) => {
    setEnabled(value);
    try { await api('PUT', '/api/pools/' + encodeURIComponent(pool.id), { enabled: value }); await onRefresh(); }
    catch (e) { setEnabled(!value); toast(t('失败: ') + (e as Error).message); }
  };
  const save = async () => {
    try {
      await api('PUT', '/api/pools/' + encodeURIComponent(pool.id), { name: name.trim(), api_port: Number(port) });
      await onRefresh();
      toast(t('已保存') + (pool.api_port !== Number(port) ? ' · ' + t('重启后生效') : ''));
    } catch (e) { toast(t('失败: ') + (e as Error).message); }
  };
  const remove = async () => {
    if (!confirm(tp('删除池 {name}？在途请求：{n}', { name: pool.name, n: pool.in_flight || 0 }))) return;
    try {
      await api('DELETE', '/api/pools/' + encodeURIComponent(pool.id));
      const nextPool = state.data.pools.find(p => p.id !== pool.id);
      if (state.ui.activePool === pool.id && nextPool) setActivePool(nextPool.id);
      else await onRefresh();
      toast(t('已删除'));
    }
    catch (e) { toast(t('失败: ') + (e as Error).message); }
  };
  return <div className="card card-pad">
    <div className="row" style={{ justifyContent: 'space-between', marginBottom: '.75rem' }}>
      <b>{pool.name}</b><span className="pill">{t(pool.mode === 'classic' ? '经典顺序' : 'TTFT 优先')}</span><span className={'pill' + (enabled ? '' : ' muted')}>{enabled ? t('启用') : t('已停用')}</span>
    </div>
    <div className="form-grid">
      <label className="field"><span>{t('池名称')}</span><input value={name} onChange={e => setName(e.target.value)} /></label>
      <label className="field"><span>{t('API 端口')}</span><input type="number" min="1" max="65535" value={port} onChange={e => setPort(e.target.value)} /></label>
      <label className="field"><span>{t('池状态')}</span><input type="checkbox" checked={enabled} onChange={e => { void toggleEnabled(e.target.checked); }} /></label>
    </div>
    <div className="mc-prov" style={{ marginTop: '.5rem' }}>{t('监听端口')}: {pool.bound_port || t('尚未监听')} · {t('Key 数')}: {pool.key_count}{pool.in_flight ? ` · ${t('在途请求')}: ${pool.in_flight}` : ''}</div>
    {pool.error ? <div className="mc-prov" style={{ color: 'var(--color-feedback-error-text)' }}>{pool.error}</div> : null}
    <div className="row" style={{ marginTop: '.75rem', flexWrap: 'wrap' }}>
      <button className="small" onClick={save}>{t('保存')}</button>
      <button className="small" onClick={remove} style={{ color: 'var(--color-feedback-error-text)' }}>{t('删除')}</button>
    </div>
  </div>;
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
  const uiPortRef = useRef<HTMLInputElement>(null);
  const importRef = useRef<HTMLInputElement>(null);
  const importLegacyRef = useRef<HTMLInputElement>(null);

  const save = async () => {
    try {
      await api('PUT', '/api/settings', {
        default_cooldown_secs: +(cooldownRef.current ? cooldownRef.current.value : 0) || 60,
        max_hold_secs: +(holdRef.current ? holdRef.current.value : 0),
        ui_port: +(uiPortRef.current ? uiPortRef.current.value : 0) || 8001,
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
    if (!confirm(tp('导入 {n}？', { n: file.name }))) return;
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
    if (!confirm(tp('导入 {n}？', { n: file.name }))) return;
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
                placeholder={t('代理地址')}
                defaultValue={s.proxy_url || ''}
              />
            </label>
            <label className="field"><span>{t('429 视为不消耗配额')}</span><input ref={rlFreeRef} type="checkbox" defaultChecked={!!s.rate_limit_assume_free} /></label>
            <label className="field"><span>{t('UI 端口')}</span><input ref={uiPortRef} type="number" defaultValue={s.ui_port || 8001} /></label>
          </div>
          <div className="row" style={{ marginTop: '0.875rem' }}>
            <button className="primary" onClick={save}>{t('保存设置')}</button>
          </div>
        </div>
      </div>
      <div className="section">
        <div className="section-title">{t('网关池')}</div>
        <div className="muted" style={{ marginBottom: '.75rem' }}>{t('每个池使用独立的本机 API 端口；池增删和端口修改需重启，启停即时生效。')} {t('API 无客户端鉴权，仅监听本机，请勿对外暴露。')}</div>
        <div className="row" style={{ marginBottom: '.75rem', flexWrap: 'wrap' }}>
          <input id="new-pool-name" aria-label={t('池名称')} placeholder={t('池名称')} />
          <input id="new-pool-port" aria-label={t('API 端口（留空自动分配）')} placeholder={t('API 端口（留空自动分配）')} type="number" min="1" />
          <button className="primary small" onClick={async () => {
            const nameEl = document.getElementById('new-pool-name') as HTMLInputElement | null;
            const portEl = document.getElementById('new-pool-port') as HTMLInputElement | null;
            const name = nameEl?.value.trim() || '';
            if (!name) { toast(t('请填写池名称')); return; }
            try {
              const port = portEl?.value.trim();
              await api('POST', '/api/pools', { name, ...(port ? { api_port: Number(port) } : {}), mode: 'ttft' });
              if (nameEl) nameEl.value = '';
              if (portEl) portEl.value = '';
              await refresh();
              toast(t('池已创建，重启后监听'));
            } catch (e) { toast(t('失败: ') + (e as Error).message); }
          }}>{t('新建池')}</button>
        </div>
        <div className="mc-grid">
          {state.data.pools.map(pool => <PoolCard key={pool.id} pool={pool} onRefresh={refresh} />)}
          {state.data.pools.length === 0 && <div className="empty">{t('暂无数据')}</div>}
        </div>
        {state.data.poolsRestartRequired && <div className="card card-pad" style={{ marginTop: '.75rem', color: 'var(--color-feedback-warning-text)' }}>{t('池端口或池列表有待重启生效的变更')}</div>}
      </div>
      <div className="section">
        <div className="section-title">{t('主题')}</div>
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
        </div>
      </div>
      {window.SakuraAndroid ? (
        <div className="section">
          <div className="section-title">{t('安卓后台保活')}</div>
          <div className="card card-pad">
            <div className="row" style={{ gap: '0.625rem', flexWrap: 'wrap' }}>
              <button onClick={() => window.SakuraAndroid!.openBatterySettings()}>{t('免除电池优化')}</button>
              <button onClick={() => window.SakuraAndroid!.openAutostartSettings()}>{t('打开自启动设置')}</button>
            </div>
          </div>
        </div>
      ) : null}
    </>
  );
}
