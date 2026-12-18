/* Strategy preset cards. */

import React from 'react';
import { api } from '../api';
import { toast } from '../toast';
import { t } from '../i18n';
import { useApp } from '../store';

const PRESETS: { id: 'ttft' | 'classic'; name: string }[] = [
  { id: 'ttft', name: 'TTFT 优先' },
  { id: 'classic', name: '经典顺序' },
];

export function StrategyView() {
  const { state, refresh } = useApp();
  const pool = state.data.pools.find(p => p.id === state.ui.activePool);
  const mode = pool?.mode || 'ttft';
  const choose = async (next: 'ttft' | 'classic') => {
    if (!pool || next === mode) return;
    try {
      await api('PUT', '/api/pools/' + encodeURIComponent(pool.id), { mode: next });
      await refresh();
      toast(t('已保存'));
    } catch (e) { toast(t('失败: ') + (e as Error).message); }
  };
  return (
    <>
      <div className="section">
        <div className="section-title">{t('策略预设')} · {pool?.name || ''}</div>
        <div className="preset-grid">
          {PRESETS.map(p => {
            const active = mode === p.id;
            return (
              <button key={p.id} type="button" className={'preset-card' + (active ? ' is-active' : '')} style={{ cursor: 'pointer', color: 'inherit', font: 'inherit' }} aria-pressed={active} onClick={() => choose(p.id)}>
                <span className="pname">{t(p.name)}{active ? ` · ${t('当前')}` : ''}</span>
              </button>
            );
          })}
        </div>
      </div>
    </>
  );
}
