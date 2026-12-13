/* Strategy preset cards. */

import React from 'react';
import { t } from '../i18n';
import { useApp } from '../store';

const PRESETS: { id: 'ttft' | 'classic'; name: string }[] = [
  { id: 'ttft', name: 'TTFT 优先' },
  { id: 'classic', name: '经典顺序' },
];

export function StrategyView() {
  const { state } = useApp();
  return (
    <>
      <div className="section">
        <div className="section-title">{t('策略预设')}</div>
        <div className="preset-grid">
          {PRESETS.map(p => {
            const active = (state.data.strategy?.mode ?? 'ttft') === p.id;
            return (
              <div key={p.id} className={'preset-card' + (active ? ' is-active' : '')} aria-disabled="true">
                <span className="pname">{t(p.name)}{active ? ` · ${t('当前')}` : ''}</span>
              </div>
            );
          })}
        </div>
      </div>
    </>
  );
}
