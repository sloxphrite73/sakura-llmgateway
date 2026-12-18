/* Global state: one useReducer store + a controller with the async actions.
   Replaces the single-file console's global S + PROVIDERS/MODELS/KEYS/GROUPS +
   STATUS/STATS/STRATEGY/MODEL_GROUPS/DRY/RES. */

import React, {
  createContext, useCallback, useContext, useEffect, useMemo,
  useReducer, useRef,
} from 'react';
import { api, apiText, getActivePool as getApiActivePool, setActivePool as setApiActivePool } from './api';
import { adaptAll, type Adapted } from './adapt';
import { setLang as setI18nLang, initLang, type Lang } from './i18n';
import { applyTheme, DEFAULT_THEME_ID, type ThemeMeta } from './theme';
import { toast } from './toast';
import { t } from './i18n';
import type {
  CatalogEntry, ModelGroup, PoolInfo, PoolsResponse, Stats, Status, Strategy,
} from './types';

export type TabId = 'stats' | 'providers' | 'models' | 'strategy' | 'apikeys' | 'settings';
export type AddState = null | 'choose' | 'catalog' | 'form';
export interface AddDraft {
  name: string; base_url: string; protocol: string;
  models: string[]; key: string; source: 'custom' | 'catalog';
}
export interface GroupEditEntry { pid: string; model: string; }
export interface GroupEdit {
  isNew: boolean; id: string; index: number; entries: GroupEditEntry[];
}
export interface HistSel { chart: 'req' | 'tok'; i: number; }

export interface UiState {
  tab: TabId;
  lang: Lang;
  collapsed: boolean;
  localProv: string | null;
  modelTab: 'info' | 'groups';
  modelFilter: string;
  /** models-page search box: substring over model id + alias (case-insensitive) */
  modelSearch: string;
  groupEdit: GroupEdit | null;
  keyFilter: string;
  addState: AddState;
  addDraft: AddDraft | null;
  akEdit: string | null;
  akEditKey: string | null;
  recycled: number;
  histSel: HistSel | null;
  activePool: string;
}

export interface DataState {
  status: Status | null;
  stats: Stats | null;
  catalog: CatalogEntry[];
  strategy: Strategy | null;
  modelGroups: ModelGroup[];
  /** available themes from /api/themes + the selected theme id */
  themes: ThemeMeta[];
  themeId: string;
  /** effective server now (ms), ticked 1/s locally off the /api/status clock */
  now: number;
  pools: PoolInfo[];
  poolsRestartRequired: boolean;
}

export interface AppState { ui: UiState; data: DataState; }

type Action =
  | { type: 'ui'; patch: Partial<UiState> }
  | { type: 'data'; patch: Partial<DataState> };

function reducer(s: AppState, a: Action): AppState {
  if (a.type === 'ui') return { ...s, ui: { ...s.ui, ...a.patch } };
  return { ...s, data: { ...s.data, ...a.patch } };
}

/* ============ UI state persistence (survive Android rotation reloads) ============ */
const UI_STATE_KEYS = [
  'tab', 'addState', 'groupEdit', 'keyFilter',
  'modelFilter', 'modelTab', 'modelSearch',
] as const;

function saveUiState(ui: UiState): void {
  try {
    const o: Record<string, unknown> = {};
    for (const k of UI_STATE_KEYS) o[k] = ui[k as keyof UiState];
    if (ui.addDraft) o.addDraft = ui.addDraft;
    if (ui.groupEdit) o.groupEdit = ui.groupEdit;
    localStorage.setItem('uiState', JSON.stringify(o));
  } catch (_) { /* ignore */ }
}

function restoreUiState(): Partial<UiState> {
  try {
    const o = JSON.parse(localStorage.getItem('uiState') || 'null');
    if (!o) return {};
    const out: Record<string, unknown> = {};
    for (const k of UI_STATE_KEYS) if (o[k] !== undefined && o[k] !== null) out[k] = o[k];
    if (o.addDraft) out.addDraft = o.addDraft;
    if (o.groupEdit) out.groupEdit = o.groupEdit;
    return out as Partial<UiState>;
  } catch (_) { return {}; }
}

function initialState(): AppState {
  const lang = initLang();
  return {
    ui: {
      tab: 'stats',
      lang,
      collapsed: false,
      localProv: null,
      modelTab: 'info',
      modelFilter: 'all',
      modelSearch: '',
      groupEdit: null,
      keyFilter: 'all',
      addState: null,
      addDraft: null,
      akEdit: null,
      akEditKey: null,
      recycled: 0,
      histSel: null,
      activePool: getApiActivePool(),
      ...restoreUiState(),
    },
    data: {
      status: null, stats: null, catalog: [], strategy: null,
      modelGroups: [], themes: [], themeId: DEFAULT_THEME_ID, now: Date.now(),
      pools: [], poolsRestartRequired: false,
    },
  };
}

export interface Controller {
  state: AppState;
  derived: Adapted;
  dispatch: React.Dispatch<Action>;
  ui: (patch: Partial<UiState>) => void;
  setData: (patch: Partial<DataState>) => void;
  setTab: (id: TabId) => void;
  setLocalProv: (id: string) => void;
  setModelTab: (mt: 'info' | 'groups') => void;
  setActivePool: (id: string) => void;
  setLang: (l: Lang) => void;
  pname: (id: string) => string;
  refresh: () => Promise<void>;
  refreshAkStatus: () => Promise<void>;
  findRealKey: (keyId: string) => Promise<string | null>;
  refreshModelGroups: () => Promise<void>;
  /** Switch console theme: persist to gateway settings + apply immediately. */
  setTheme: (id: string) => Promise<void>;
}

const Ctx = createContext<Controller | null>(null);
export function useApp(): Controller {
  const c = useContext(Ctx);
  if (!c) throw new Error('useApp outside provider');
  return c;
}

export function AppProvider({ children }: { children: React.ReactNode }) {
  const [state, dispatch] = useReducer(reducer, undefined, initialState);
  const stateRef = useRef(state);
  stateRef.current = state;
  // server clock offset: effectiveNow = Date.now() + offset (same machine in
  // practice — desktop exe or on-device Android — so this is ≈0, but keeps the
  // countdown math anchored to the server's now_ms like the original).
  const offsetRef = useRef(0);
  const akSyncingRef = useRef(false);
  const expiredRef = useRef<Set<string>>(new Set());
  const lastStatsJsonRef = useRef('');
  const poolRequestSeqRef = useRef(0);

  const ui = useCallback((patch: Partial<UiState>) => dispatch({ type: 'ui', patch }), []);
  const setData = useCallback((patch: Partial<DataState>) => dispatch({ type: 'data', patch }), []);

  const derived = useMemo(
    () => adaptAll(state.data.status, state.data.stats, state.data.modelGroups),
    [state.data.status, state.data.stats, state.data.modelGroups],
  );
  const derivedRef = useRef(derived);
  derivedRef.current = derived;

  const pname = useCallback(
    (id: string) => (derivedRef.current.providers.find(p => p.id === id) || {}).name || id,
    [],
  );

  /* ---------- full refresh ---------- */
  const refresh = useCallback(async () => {
    const seq = ++poolRequestSeqRef.current;
    try {
      const poolReply = await api<PoolsResponse>('GET', '/api/pools');
      if (seq !== poolRequestSeqRef.current) return;
      const pools = poolReply.pools || [];
      const preferred = getApiActivePool() || stateRef.current.ui.activePool;
      const activePool = pools.some(p => p.id === preferred) ? preferred : (pools[0]?.id || '');
      setApiActivePool(activePool);
      if (stateRef.current.ui.activePool !== activePool) {
        dispatch({ type: 'ui', patch: { activePool, localProv: null, groupEdit: null, akEdit: null, akEditKey: null, addDraft: null, addState: null } });
      }
      const [status, stats, cat, strategy, modelGroups, themeReply] = await Promise.all([
        api<Status>('GET', '/api/status'),
        api<Stats>('GET', '/api/stats'),
        api<{ providers?: CatalogEntry[] }>('GET', '/api/free-catalog'),
        api<Strategy>('GET', '/api/strategy'),
        api<ModelGroup[]>('GET', '/api/model-groups'),
        api<{ current?: string; themes?: ThemeMeta[] }>('GET', '/api/themes').catch(() => ({} as { current?: string; themes?: ThemeMeta[] })),
      ]);
      if (seq !== poolRequestSeqRef.current || activePool !== getApiActivePool()) return;
      const themes = themeReply.themes || [];
      const themeId = themeReply.current || stateRef.current.data.themeId;
      offsetRef.current = (status.now_ms != null ? status.now_ms : Date.now()) - Date.now();
      try { lastStatsJsonRef.current = JSON.stringify(stats); } catch (_) { /* ignore */ }
      dispatch({
        type: 'data',
        patch: { status, stats, catalog: (cat && cat.providers) || [], strategy, modelGroups: modelGroups || [], themes, themeId, pools, poolsRestartRequired: !!poolReply.restart_required },
      });
    } catch (e) { /* transient; next tick retries */ }
  }, []);

  /* ---------- api key live status (1s poll) ---------- */
  const refreshAkStatus = useCallback(async () => {
    if (document.hidden) return;
    const seq = poolRequestSeqRef.current;
    const pool = getApiActivePool();
    try {
      const status = await api<Status>('GET', '/api/status');
      if (seq !== poolRequestSeqRef.current || pool !== getApiActivePool()) return;
      offsetRef.current = (status.now_ms != null ? status.now_ms : Date.now()) - Date.now();
      expiredRef.current.clear();
      dispatch({ type: 'data', patch: { status } });
    } catch (e) { /* transient; next tick retries */ }
  }, []);

  /* ---------- stats live refresh (1s poll, change-detected) ---------- */
  const refreshStats = useCallback(async () => {
    if (stateRef.current.ui.tab !== 'stats' || document.hidden) return;
    const seq = poolRequestSeqRef.current;
    const pool = getApiActivePool();
    try {
      const raw = await apiText('GET', '/api/stats');
      if (seq !== poolRequestSeqRef.current || pool !== getApiActivePool()) return;
      if (raw === lastStatsJsonRef.current) return; // no change → no render
      lastStatsJsonRef.current = raw;
      dispatch({ type: 'data', patch: { stats: JSON.parse(raw) } });
    } catch (e) { /* transient; next tick retries */ }
  }, []);

  /* ---------- 1s local tick: smooth countdown, expiry re-sync ---------- */
  const tick = useCallback(() => {
    const now = Date.now() + offsetRef.current;
    dispatch({ type: 'data', patch: { now } });
    if (stateRef.current.ui.tab !== 'apikeys' || document.hidden) return;
    let anyExpired = false;
    for (const k of derivedRef.current.keys) {
      if (!k.cool || !k.untilMs) continue;
      if (k.untilMs <= now && !expiredRef.current.has(k.kid)) {
        expiredRef.current.add(k.kid);
        anyExpired = true;
      }
    }
    if (anyExpired && !akSyncingRef.current) {
      akSyncingRef.current = true;
      refreshAkStatus().finally(() => { akSyncingRef.current = false; });
    }
  }, [refreshAkStatus]);

  /* ---------- misc actions ---------- */
  const setTab = useCallback((id: TabId) => {
    dispatch({ type: 'ui', patch: { tab: id } });
    if (id === 'apikeys') refreshAkStatus();
  }, [refreshAkStatus]);

  const setLocalProv = useCallback((id: string) => {
    dispatch({ type: 'ui', patch: { localProv: id, addState: null } });
  }, []);

  const setModelTab = useCallback((mt: 'info' | 'groups') => {
    dispatch({ type: 'ui', patch: { modelTab: mt, groupEdit: null } });
  }, []);

  const setActivePool = useCallback((id: string) => {
    if (!id || id === getApiActivePool()) return;
    poolRequestSeqRef.current++;
    setApiActivePool(id);
    expiredRef.current.clear();
    lastStatsJsonRef.current = '';
    dispatch({ type: 'ui', patch: { activePool: id, localProv: null, groupEdit: null, akEdit: null, akEditKey: null, addDraft: null, addState: null, keyFilter: 'all', modelFilter: 'all', modelSearch: '' } });
    dispatch({ type: 'data', patch: { status: null, stats: null, strategy: null, modelGroups: [] } });
    window.setTimeout(() => { void refresh(); }, 0);
  }, [refresh]);

  const setLang = useCallback((l: Lang) => {
    setI18nLang(l);
    dispatch({ type: 'ui', patch: { lang: l } });
  }, []);

  const findRealKey = useCallback(async (keyId: string): Promise<string | null> => {
    const cfg = await api<{ providers?: { keys?: { id: string; key: string }[] }[] }>('GET', '/api/config/export');
    for (const p of (cfg.providers || [])) for (const k of (p.keys || [])) if (k.id === keyId) return k.key;
    return null;
  }, []);

  const refreshModelGroups = useCallback(async () => {
    const modelGroups = (await api<ModelGroup[]>('GET', '/api/model-groups')) || [];
    dispatch({ type: 'data', patch: { modelGroups } });
  }, []);

  const setTheme = useCallback(async (id: string) => {
    const d = stateRef.current.data;
    const s = d.status;
    if (!s) return;
    try {
      // SettingsInput is a full-settings write — resend current values + theme.
      await api('PUT', '/api/settings', {
        default_cooldown_secs: s.default_cooldown_secs ?? 60,
        max_hold_secs: s.max_hold_secs ?? 120,
        ui_port: s.ui_port || 8001,
        theme: id,
      });
      dispatch({ type: 'data', patch: { themeId: id } });
    } catch (e) {
      console.error('setTheme', e);
      toast(t('失败: ') + (e as Error).message);
    }
  }, []);

  // Apply whenever the selected theme id or the manifests arrive/change.
  useEffect(() => {
    const { themes, themeId } = state.data;
    const meta = themes.find(th => th.id === themeId)
      || themes.find(th => th.id === DEFAULT_THEME_ID);
    if (meta) applyTheme(meta);
  }, [state.data.themes, state.data.themeId]);

  /* ---------- boot + intervals ---------- */
  useEffect(() => {
    refresh();
    // If the first load races the gateway (or a proxy hiccup), keep retrying —
    // otherwise the console would sit as an empty shell forever.
    const retry = setInterval(() => {
      if (!stateRef.current.data.status) refresh();
    }, 3000);
    const i1 = setInterval(refreshAkStatus, 1000);
    const i2 = setInterval(refreshStats, 1000);
    const i3 = setInterval(tick, 1000);
    return () => { clearInterval(retry); clearInterval(i1); clearInterval(i2); clearInterval(i3); };
  }, [refresh, refreshAkStatus, refreshStats, tick]);

  /* ---------- persist UI state + Android orientation ---------- */
  useEffect(() => { saveUiState(state.ui); }, [state.ui]);
  useEffect(() => {
    try {
      const w = window as unknown as { SakuraAndroid?: { setLandscape(b: boolean): void } };
      if (!w.SakuraAndroid) return;
      const u = state.ui;
      const wide = (u.tab === 'providers' && !!u.addState)
        || (u.tab === 'models' && !!u.groupEdit);
      w.SakuraAndroid.setLandscape(wide);
    } catch (_) { /* ignore */ }
  }, [state.ui.tab, state.ui.addState, state.ui.groupEdit]);

  const controller: Controller = {
    state, derived, dispatch, ui, setData, setTab, setLocalProv, setModelTab, setActivePool, setLang,
    pname, refresh, refreshAkStatus, findRealKey, refreshModelGroups,
    setTheme,
  };
  return <Ctx.Provider value={controller}>{children}</Ctx.Provider>;
}
