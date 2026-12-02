/* Strategy view — preset cards, display only.
   Manual strategy editing (filter toggles + sort-key selects) was removed:
   routing-strategy changes now go through gateway.json (or a config import).
   The preset grid is the future one-click apply surface; preset definitions
   are not open yet, so it renders placeholder cards until the definition
   mechanism lands. (The dry-run demo section was removed in v0.8.7, together
   with the /api/strategy/dry-run endpoint — zero callers, house rule.) */

import React from 'react';
import { t } from '../i18n';
import { useApp } from '../store';

/* Strategy presets — display only: the cards show the routing modes
   (`strategy.mode` in gateway.json); switching is a config edit by design
   (the UI no longer changes routing strategy). */
const PRESETS: { id: 'ttft' | 'classic'; name: string; desc: string }[] = [
  { id: 'ttft', name: 'TTFT 优先', desc: 'K 键排表 · 多路对冲竞速 · 首 token 先返回者胜' },
  { id: 'classic', name: '经典顺序', desc: '排序栈 · 游标轮转 · 逐把尝试' },
];

export function StrategyView() {
  const { state } = useApp();
  return (
    <>
      <h2 className="board-title">{t('策略管理')}</h2>
      <div className="section">
        <div className="section-title">{t('策略预设')} <span className="note">{t('路由模式 · 经 gateway.json 的 strategy.mode 切换')}</span></div>
        <div className="preset-grid">
          {PRESETS.map(p => {
            const active = (state.data.strategy?.mode ?? 'ttft') === p.id;
            return (
              <div key={p.id} className={'preset-card' + (active ? ' is-active' : '')} aria-disabled="true">
                <span className="pname">{t(p.name)}{active ? ` · ${t('当前')}` : ''}</span>
                <span className="faint" style={{ fontSize: '0.75rem' }}>{t(p.desc)}</span>
              </div>
            );
          })}
        </div>
      </div>
    </>
  );
}
