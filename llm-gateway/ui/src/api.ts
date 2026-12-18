/* api helper — same semantics as the single-file console's api()/apiText(). */

let activePool = '';
export function setActivePool(id: string): void {
  activePool = id;
  try { if (id) sessionStorage.setItem('activePool', id); else sessionStorage.removeItem('activePool'); } catch (_) { /* ignore */ }
}
export function getActivePool(): string {
  if (activePool) return activePool;
  try { activePool = sessionStorage.getItem('activePool') || ''; } catch (_) { /* ignore */ }
  return activePool;
}
function requestHeaders(json = true): Record<string, string> {
  const headers: Record<string, string> = json ? { 'Content-Type': 'application/json' } : {};
  const pool = getActivePool();
  if (pool) headers['x-sakura-pool'] = pool;
  return headers;
}

export async function api<T = any>(method: string, url: string, body?: unknown): Promise<T> {
  const r = await fetch(url, {
    method,
    headers: requestHeaders(),
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  if (!r.ok) {
    let msg = '' + r.status;
    try {
      const e = await r.json();
      if (e && e.error) msg = e.error;
    } catch (_) { /* keep status */ }
    throw new Error(msg);
  }
  const txt = await r.text();
  return (txt ? JSON.parse(txt) : null) as T;
}

/** Raw-text variant for change-detected polling (stats 1s refresh): lets the
    caller compare payloads byte-for-byte and skip the render when unchanged. */
export async function apiText(method: string, url: string): Promise<string> {
  const r = await fetch(url, { method, headers: requestHeaders(false) });
  if (!r.ok) throw new Error('' + r.status);
  return r.text();
}

export function copyText(s: string): void {
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(s).catch(() => {});
  } else {
    const ta = document.createElement('textarea');
    ta.value = s;
    document.body.appendChild(ta);
    ta.select();
    try { document.execCommand('copy'); } catch (e) { /* ignore */ }
    ta.remove();
  }
}
