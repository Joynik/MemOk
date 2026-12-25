import { applyLanguage, captureStaticText, LANGUAGE_KEY, savedLanguage, t } from "./i18n.js";

const DASHBOARD_TOKEN = document.querySelector('meta[name="memok-token"]').content;
const THEME_KEY = 'memok-dashboard-theme';
let dashboardInstance = null;
let searchResult = null;
let activeSearch = null;
const customSelects = new Map();
const memoryFilter = { text: '', status: 'All', page: 0 };
const historyFilter = { path: '', cursors: [], grouped: false };
const reviewPages = new Set(['history', 'memory', 'storage']);
const currentPage = () => (location.hash || '#overview').slice(1);
let reviewSerial = 0;
let reviewSnapshot = null;
let statsSerial = 0;

function refreshed() {
  document.getElementById('footer').textContent =
    t('Last refresh') + ': ' + new Date().toLocaleTimeString(document.documentElement.lang) +
    ' · ' + t(document.getElementById('live-refresh').checked ? 'Live updates every 30s' : 'Live updates paused');
}

function savedTheme() {
  try {
    const value = localStorage.getItem(THEME_KEY);
    if (value === 'light' || value === 'dark') {
      return value;
    }
  } catch { /* Private browsing may block storage. */ }
  return window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
}

function applyTheme(theme) {
  document.documentElement.dataset.theme = theme;
  const next = theme === 'dark' ? 'light' : 'dark';
  document.getElementById('theme-icon').textContent = next === 'light' ? '☀' : '☾';
  document.getElementById('theme-label').textContent = t(next === 'light' ? 'Light theme' : 'Dark theme');
  document.getElementById('theme-toggle').setAttribute('aria-label', t(next === 'light' ? 'Switch to light theme' : 'Switch to dark theme'));
}

captureStaticText();
applyLanguage(savedLanguage());
applyTheme(savedTheme());
document.getElementById('language-select').addEventListener('change', event => {
  applyLanguage(event.target.value);
  applyTheme(document.documentElement.dataset.theme);
  try {
    localStorage.setItem(LANGUAGE_KEY, event.target.value);
  } catch { /* Selection still works. */ }
  if (searchResult) {
    renderSearchResult(searchResult);
  }
  syncCustomSelects();
  syncNavigation();
  fetchStats();
});
document.getElementById('theme-toggle').addEventListener('click', () => {
  const next = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark';
  applyTheme(next);
  try { localStorage.setItem(THEME_KEY, next); } catch { /* Theme still changes for this tab. */ }
});

function timeAgo(iso) {
  if (!iso) {
    return '—';
  }
  const diff = Math.max(0, (Date.now() - new Date(iso).getTime()) / 1000);
  const [value, unit] = diff < 60 ? [Math.floor(diff), 'second']
    : diff < 3600 ? [Math.floor(diff / 60), 'minute']
      : diff < 86400 ? [Math.floor(diff / 3600), 'hour'] : [Math.floor(diff / 86400), 'day'];
  return new Intl.RelativeTimeFormat(document.documentElement.lang, { numeric: 'auto' }).format(-value, unit);
}

function dot(el, ok) {
  el.className = 'dot ' + (ok ? 'green' : 'red');
}

function toggleRecent() {
  document.getElementById('recent-list').classList.toggle('hidden');
  const button = document.getElementById('recent-toggle');
  button.classList.toggle('collapsed');
  button.setAttribute('aria-expanded', !button.classList.contains('collapsed'));
}

async function fetchStats() {
  const serial = ++statsSerial;
  try {
    const r = await fetch('/api/stats', { signal: AbortSignal.timeout(15000) });
    const s = await r.json();
    if (serial !== statsSerial) return;
    if (!r.ok || s.error) {
      const message = s.error || r.statusText;
      const failures = document.getElementById('index-failures');
      failures.textContent = message;
      failures.classList.remove('hidden');
      if (!reviewPages.has(currentPage())) document.getElementById('footer').textContent = message;
      return;
    }
    document.getElementById('offline-banner').classList.add('hidden');
    const failures = document.getElementById('index-failures');
    failures.textContent = s.index_error || Object.entries(s.index_failures || {})
      .map(([vault, error]) => vault + ': ' + error).join('\n');
    failures.classList.toggle('hidden', !failures.textContent);
    const metrics = s.search_metrics;
    if (metrics) {
      document.getElementById('v-search-requests').textContent = metrics.available ? metrics.requests : '—';
      document.getElementById('v-search-duration').textContent = metrics.available && metrics.requests ? (metrics.duration_ms / metrics.requests).toFixed(1) + ' ms' : '—';
      document.getElementById('d-search-outcomes').textContent =
        t('Results') + ': ' + metrics.results + ' · ' + t('Errors') + ': ' + metrics.errors;
      const backends = {};
      metrics.series.forEach(row => { backends[row.backend] = (backends[row.backend] || 0) + row.requests; });
      document.getElementById('d-search-backends').textContent = metrics.available
        ? (Object.entries(backends).map(([name, count]) => name + ': ' + count).join(' · ') || '0')
        : t('Unavailable');
    }

    const mode = document.getElementById('search-mode');
    const textOnly = Boolean(s.text_only);
    if (mode.dataset.textOnly !== String(textOnly)) {
      mode.dataset.textOnly = String(textOnly);
      if (textOnly) mode.value = 'keyword';
      for (const option of mode.options) option.disabled = textOnly && option.value !== 'keyword';
      syncCustomSelects();
    }
    dot(document.getElementById('dot-db'), s.db_ok);
    dot(document.getElementById('dot-ollama'), s.ollama_ok);
    dot(document.getElementById('dot-model'), s.model_loaded);
    document.getElementById('service-ollama').hidden = textOnly || Boolean(s.local_model);
    document.getElementById('service-model').hidden = textOnly;
    document.getElementById('dot-model').hidden = Boolean(s.local_model);
    document.getElementById('lbl-db').textContent =
      s.db_ok ? s.db_label : s.db_label + ' — ' + t('DOWN');
    document.getElementById('err-db').textContent =
      (!s.db_ok && s.db_error) ? s.db_error.split('\n')[0] : '';
    document.getElementById('err-db').title = document.getElementById('err-db').textContent;
    document.getElementById('lbl-ollama').textContent =
      s.ollama_ok ? 'Ollama' : 'Ollama — ' + t('DOWN');
    document.getElementById('btn-ollama').classList.toggle('hidden', s.ollama_ok || !s.can_start_ollama);
    document.getElementById('lbl-model').textContent =
      (s.local_model || s.model_loaded) ? s.embedding_model : t('Model — NOT LOADED');
    const hideVector = s.db_label === 'Qdrant' || textOnly || Boolean(s.local_model);
    document.getElementById('vector-card').hidden = hideVector;
    document.getElementById('index-grid').classList.toggle('compact', hideVector);
    document.getElementById('lbl-vector').textContent = s.vector_label;
    const errors = document.getElementById('vault-errors');
    errors.replaceChildren();
    for (const [path, error] of Object.entries(s.vault_errors || {})) {
      const banner = label('div', '', 'indexing-banner');
      banner.append(label('span', t('Incomplete inventory') + ' · ' + path + ' — ' + error),
        action('Refresh', fetchStats));
      errors.append(banner);
    }
    document.getElementById('v-indexed').textContent = s.indexed_count ?? '—';
    document.getElementById('v-vault').textContent = s.vault_file_count ?? '—';
    document.getElementById('v-gap').textContent = s.unindexed_count ?? '—';
    document.getElementById('v-orphaned').textContent = s.orphaned_embeddings ?? '—';
    document.getElementById('v-dbsize').textContent = s.db_size_human;
    document.getElementById('v-last').textContent = timeAgo(s.last_indexed);
    document.getElementById('d-last').textContent = s.last_indexed
      ? new Date(s.last_indexed).toLocaleString(document.documentElement.lang) : '';
    document.getElementById('v-pgvec').textContent = 'v' + s.pgvector_version;
    document.getElementById('d-pgver').textContent = s.pg_version;

    const coverage = s.vault_file_count > 0
      ? Math.round((s.matched_note_count ?? 0) / s.vault_file_count * 100) : 0;
    document.getElementById('d-indexed').textContent = s.matched_note_count == null ? '—' : coverage + '% ' + t('coverage');
    document.getElementById('d-vault').textContent = s.available_files == null ? t('.md files in vault') : t('Available files') + ' · ' + s.available_files;

    const list = document.getElementById('recent-list');
    if (s.recent_notes.length === 0) {
      list.innerHTML = '<div class="recent-item"><span class="recent-path"></span></div>';
      list.querySelector('.recent-path').textContent = t('No notes indexed yet');
    } else {
      list.innerHTML = '';
      s.recent_notes.forEach(n => {
        const row = document.createElement('div');
        row.className = 'recent-item';
        const pathEl = document.createElement('span');
        pathEl.className = 'recent-path';
        pathEl.textContent = n.path;
        const timeEl = document.createElement('span');
        timeEl.className = 'recent-time';
        timeEl.title = n.indexed_at;
        timeEl.textContent = new Date(n.indexed_at).toLocaleString(document.documentElement.lang,
          { dateStyle: 'short', timeStyle: 'short' });
        row.appendChild(pathEl);
        row.appendChild(timeEl);
        list.appendChild(row);
      });
    }

    // Keep banner in sync with actual reindex state — prevents it getting
    // stuck visible after a server restart or page reload.
    if (!s.reindex_busy) {
      document.getElementById('indexing-banner').classList.add('hidden');
    }

    if (!reviewPages.has(currentPage())) refreshed();
  } catch (e) {
    if (serial !== statsSerial || reviewPages.has(currentPage())) return;
    document.getElementById('offline-banner').classList.remove('hidden');
    const msg = e.name === 'AbortError' ? t('timed out') : e.message;
    document.getElementById('footer').textContent =
      t('Service unreachable') + ' (' + msg + ') — memok status';
    ['dot-db', 'dot-ollama', 'dot-model'].forEach(id => {
      document.getElementById(id).className = 'dot grey';
    });
  }
}

async function checkDashboard() {
  try {
    const response = await fetch('/api/health', { cache: 'no-store', signal: AbortSignal.timeout(2000) });
    if (!response.ok) {
      throw new Error('Dashboard unavailable');
    }
    const health = await response.json();
    if (dashboardInstance && health.instance !== dashboardInstance) {
      location.reload();
      return;
    }
    dashboardInstance = health.instance;
    document.getElementById('offline-banner').classList.add('hidden');
  } catch {
    document.getElementById('offline-banner').classList.remove('hidden');
    document.getElementById('footer').textContent = t('Dashboard disconnected');
  }
}

async function pollReindexDone(id) {
  try {
    const response = await fetch('/api/reindex/status');
    const d = await response.json();
    if (!d.busy) {
      const btn = document.getElementById(id);
      btn.disabled = false;
      btn.textContent = t(id === 'btn-rebuild' ? 'Safe Rebuild' : 'Re-index');
      document.getElementById('indexing-banner').classList.add('hidden');
      fetchStats();
    } else {
      setTimeout(() => pollReindexDone(id), 3000);
    }
  } catch {
    setTimeout(() => pollReindexDone(id), 5000);
  }
}

async function pruneIndex() {
  if (!confirm(t('Remove stale index entries? Check that all vaults are mounted first.'))) { return; }
  const button = document.getElementById('btn-prune');
  const status = document.getElementById('prune-status');
  button.disabled = true;
  status.textContent = '';
  try {
    const response = await fetch('/api/prune', {
      method: 'POST',
      headers: { 'Authorization': 'Bearer ' + DASHBOARD_TOKEN },
    });
    const result = await response.json();
    status.textContent = result.ok ? t('Removed') + ': ' + result.deleted : result.message || t('Failed');
    if (result.ok) { await fetchStats(); }
  } catch {
    status.textContent = t('Error');
  } finally {
    button.disabled = false;
  }
}

async function triggerReindex(full) {
  if (full && !confirm(t('Build a new index, then switch to it? The previous index will be archived.'))) {
    return;
  }
  const id = full ? 'btn-rebuild' : 'btn-reindex';
  const label = t(full ? 'Safe Rebuild' : 'Re-index');
  const btn = document.getElementById(id);
  btn.disabled = true;
  btn.textContent = t('Starting…');
  try {
    const r = await fetch(full ? '/api/reindex/full' : '/api/reindex', {
      method: 'POST',
      headers: { 'Authorization': 'Bearer ' + DASHBOARD_TOKEN },
    });
    const d = await r.json();
    if (d.ok) {
      btn.textContent = t('Running…');
      document.getElementById('indexing-banner').classList.remove('hidden');
      setTimeout(() => pollReindexDone(id), 3000);
    } else {
      btn.textContent = t('Failed') + ': ' + (d.message || '');
      setTimeout(() => { btn.disabled = false; btn.textContent = label; }, 5000);
    }
  } catch {
    btn.textContent = t('Error');
    setTimeout(() => { btn.disabled = false; btn.textContent = label; }, 5000);
  }
}

async function startOllama() {
  const btn = document.getElementById('btn-ollama');
  btn.disabled = true;
  btn.textContent = t('Starting…');
  try {
    const r = await fetch('/api/ollama/start', {
      method: 'POST',
      headers: { 'Authorization': 'Bearer ' + DASHBOARD_TOKEN },
    });
    const d = await r.json();
    btn.textContent = t(d.ok ? 'Started' : 'Failed');
    setTimeout(fetchStats, 3000);
  } catch {
    btn.textContent = t('Error');
  }
  setTimeout(() => { btn.disabled = false; btn.textContent = t('Start'); }, 5000);
}

async function testSearch(operation) {
  const q = document.getElementById('search-query').value.trim();
  if (!q) {
    return;
  }
  if (operation === 'compare' && !confirm(t('Compare these passages using E5 Small and MiniLM? First use downloads model weights.'))) return;
  const started = Date.now();
  const limit = document.getElementById('search-limit').value;
  const minSim = document.getElementById('search-min-sim').value;
  const mode = document.getElementById('search-mode').value;
  const vault = document.getElementById('search-vault').value;
  let url = `/api/search?q=${encodeURIComponent(q)}&limit=${limit}&min_similarity=${minSim}&mode=${mode}`;
  if (vault) {url += `&vault=${encodeURIComponent(vault)}`;}
  activeSearch?.abort();
  const controller = new AbortController();
  activeSearch = controller;
  try {
    const details = operation === 'compare' || operation === 'diagnose';
    document.getElementById('search-summary').textContent = t('Loading…');
    const data = details
      ? await reviewRequest(operation, { query: q, limit: Number(limit), min_similarity: Number(minSim), mode, vault }, controller.signal)
      : await (await fetch(url, { signal: controller.signal })).json();
    if (controller.signal.aborted) { return; }
    searchResult = { ...data, elapsed: Date.now() - started };
  } catch (e) {
    if (controller.signal.aborted) { return; }
    searchResult = { error: operation === 'compare' || operation === 'diagnose' ? e.message : t('Search failed') };
  }
  renderSearchResult(searchResult);
}

function renderSearchResult(data) {
  const div = document.getElementById('search-results');
  div.replaceChildren();
  document.getElementById('search-summary').textContent = data.results
    ? t('Results') + ': ' + data.results.length + ' · ' + data.elapsed + ' ms' : '';
  if (!data.results || data.results.length === 0) {
    const empty = document.createElement('p');
    empty.className = 'empty-state';
    empty.textContent = data.error || t('No results found.');
    div.appendChild(empty);
    return;
  }
  if (data.details?.some(item => item.models)) {
    div.append(label('p', t('Both models rank the same passages.'), 'card-detail comparison-note'));
  }
  data.results.forEach((result, index) => {
    const card = document.createElement('div');
    card.className = 'search-result';
    const score = document.createElement('strong');
    score.textContent = t('Score') + ' ' + percent(result.similarity);
    const path = document.createElement('code');
    path.textContent = result.path;
    const excerpt = document.createElement('p');
    let preview = '';
    let count = 0;
    for (const char of result.content) {
      if (++count > 200) break;
      preview += char;
    }
    card.append(score, ' — ', path, excerpt);
    const info = data.details?.[index];
    if (info) {
      const evidence = [t('Term coverage') + ' ' + percent(info.coverage), t('Vote') + ' ' + info.vote];
      if (info.line) evidence.push(t('Line') + ' ' + info.line);
      else if (info.passage_start) evidence.push(t('Passage starts at line') + ' ' + info.passage_start);
      if (info.matched_terms?.length) evidence.push(info.matched_terms.join(', '));
      if (info.semantic != null) evidence.push(t('Passage similarity') + ' ' + percent(info.semantic));
      card.append(label('div', evidence.join('  ·  '), 'evidence'));
      if (info.models) {
        const scores = label('div', '', 'model-scores');
        for (const [model, similarity] of Object.entries(info.models)) {
          const rank = 1 + data.details.filter(d => d.models?.[model] > similarity).length;
          const delta = index + 1 - rank;
          const change = delta ? (delta > 0 ? '↑' : '↓') + Math.abs(delta) : '—';
          const col = label('div', '', 'model-score');
          col.append(label('div', model.replace(/^local:/, ''), 'card-label'),
            label('strong', '#' + rank + '  ' + change + '  ·  ' + percent(similarity)));
          scores.append(col);
        }
        card.append(scores);
      }
    }
    if (count <= 200) {
      excerpt.textContent = preview;
    } else {
      const toggle = document.createElement('button');
      toggle.className = 'collapse-btn';
      let expanded = false;
      const show = () => {
        excerpt.textContent = expanded ? result.content : preview + '…';
        toggle.textContent = t(expanded ? 'Show less' : 'Show passage');
        toggle.setAttribute('aria-expanded', String(expanded));
      };
      toggle.addEventListener('click', () => { expanded = !expanded; show(); });
      show();
      card.append(toggle);
    }
    div.appendChild(card);
  });
}

async function fetchVaults() {
  try {
    const r = await fetch('/api/vaults');
    const d = await r.json();
    if (!d.vaults || d.vaults.length <= 1) {
      return;
    }
    const sel = document.getElementById('search-vault');
    d.vaults.forEach(v => {
      const opt = document.createElement('option');
      opt.value = v.path;
      opt.textContent = d.vaults.filter(other => other.name === v.name).length > 1 ? v.path : v.name;
      sel.appendChild(opt);
    });
    document.getElementById('vault-label').classList.remove('hidden');
    syncCustomSelects();
  } catch { /* single-vault — keep hidden */ }
}

function closeCustomSelects() {
  customSelects.forEach(({ trigger, menu }) => {
    menu.hidden = true;
    trigger.setAttribute('aria-expanded', 'false');
  });
}

function syncCustomSelects() {
  customSelects.forEach(({ select, trigger, value, menu, label }) => {
    const selected = select.selectedOptions[0];
    value.textContent = selected ? selected.textContent : '';
    trigger.setAttribute('aria-label', t(label) + ': ' + value.textContent);
    menu.setAttribute('aria-label', t(label));
    menu.replaceChildren();
    Array.from(select.options).filter(option => !option.disabled).forEach((option, index) => {
      const item = document.createElement('button');
      item.type = 'button';
      item.className = 'select-option';
      item.setAttribute('role', 'option');
      item.setAttribute('aria-selected', String(option.selected));
      item.tabIndex = -1;
      item.textContent = option.textContent;
      item.addEventListener('click', () => {
        closeCustomSelects();
        select.value = option.value;
        select.dispatchEvent(new Event('change', { bubbles: true }));
        trigger.focus();
      });
      item.addEventListener('keydown', event => {
        const items = Array.from(menu.querySelectorAll('.select-option'));
        let next;
        if (event.key === 'ArrowDown') {
          next = (index + 1) % items.length;
        } else if (event.key === 'ArrowUp') {
          next = (index - 1 + items.length) % items.length;
        } else if (event.key === 'Home') {
          next = 0;
        } else if (event.key === 'End') {
          next = items.length - 1;
        } else if (event.key === 'Escape') {
          closeCustomSelects();
          trigger.focus();
          return;
        } else {
          return;
        }
        event.preventDefault();
        items[next].focus();
      });
      menu.appendChild(item);
    });
  });
}

function initCustomSelect(select, label) {
  const shell = document.createElement('div');
  shell.className = 'custom-select';
  const trigger = document.createElement('button');
  trigger.type = 'button';
  trigger.className = 'select-trigger';
  trigger.setAttribute('aria-haspopup', 'listbox');
  trigger.setAttribute('aria-expanded', 'false');
  const menu = document.createElement('div');
  menu.className = 'select-menu';
  menu.id = select.id + '-menu';
  menu.setAttribute('role', 'listbox');
  menu.setAttribute('aria-label', t(label));
  menu.hidden = true;
  trigger.setAttribute('aria-controls', menu.id);
  const value = document.createElement('span');
  value.className = 'select-value';
  const chevron = document.createElement('span');
  chevron.className = 'select-chevron';
  chevron.setAttribute('aria-hidden', 'true');
  trigger.append(value, chevron);
  shell.append(trigger, menu);
  select.insertAdjacentElement('afterend', shell);
  select.hidden = true;
  customSelects.set(select.id, { select, trigger, value, menu, label });
  trigger.addEventListener('click', () => {
    const wasOpen = !menu.hidden;
    closeCustomSelects();
    if (!wasOpen) {
      menu.hidden = false;
      trigger.setAttribute('aria-expanded', 'true');
    }
  });
  trigger.addEventListener('keydown', event => {
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) {
      return;
    }
    event.preventDefault();
    closeCustomSelects();
    menu.hidden = false;
    trigger.setAttribute('aria-expanded', 'true');
    const items = menu.querySelectorAll('.select-option');
    if (!items.length) {
      return;
    }
    const selected = Math.max(0, Array.from(items).findIndex(
      item => item.getAttribute('aria-selected') === 'true'
    ));
    const index = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1
      : event.key === 'ArrowUp' ? Math.max(0, selected - 1) : Math.min(items.length - 1, selected + 1);
    items[index].focus();
  });
  select.addEventListener('change', syncCustomSelects);
}

initCustomSelect(document.getElementById('language-select'), 'Language');
initCustomSelect(document.getElementById('search-mode'), 'Mode');
initCustomSelect(document.getElementById('search-vault'), 'Vault');
syncCustomSelects();
document.addEventListener('pointerdown', event => {
  if (!event.target.closest('.custom-select')) {
    closeCustomSelects();
  }
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape') {
    closeCustomSelects();
  }
});

const header = document.querySelector('.topbar');
if (window.ResizeObserver) {
  const measure = () => document.documentElement.style.setProperty('--header-height', header.offsetHeight + 'px');
  measure();
  new window.ResizeObserver(measure).observe(header);
}

fetchStats();
fetchVaults();
checkDashboard();
function syncNavigation() {
  const current = location.hash || '#overview';
  const page = currentPage();
  const review = reviewPages.has(page);
  document.getElementById('review').hidden = !review;
  document.getElementById('monitor').hidden = review;
  reviewSerial++;
  if (review) {
    window.scrollTo?.(0, 0);
    loadReview(page);
  } else {
    if (reviewSnapshot) fetchStats();
    reviewSnapshot = null;
    document.getElementById(page)?.scrollIntoView?.();
  }
  document.querySelectorAll('.nav-link').forEach(link => {
    const selected = link.getAttribute('href') === current;
    link.classList.toggle('active', selected);
    if (selected) {
      link.setAttribute('aria-current', 'location');
    } else {
      link.removeAttribute('aria-current');
    }
  });
}
window.addEventListener('hashchange', syncNavigation);
syncNavigation();
function refreshCurrent() {
  const page = currentPage();
  return reviewPages.has(page) ? loadReview(page, true) : fetchStats();
}
document.getElementById('live-refresh').addEventListener('change', refreshCurrent);
setInterval(checkDashboard, 5000);
setInterval(() => {
  if (!document.hidden && document.getElementById('live-refresh').checked) refreshCurrent();
}, 30000);

document.getElementById('btn-ollama').addEventListener('click', startOllama);
document.getElementById('btn-reindex').addEventListener('click', () => triggerReindex(false));
document.getElementById('btn-rebuild').addEventListener('click', () => triggerReindex(true));
document.getElementById('btn-prune').addEventListener('click', pruneIndex);
document.getElementById('search-query').addEventListener('keydown', event => {
  if (event.key === 'Enter' && !event.isComposing) return testSearch();
});
document.getElementById('btn-search').addEventListener('click', testSearch);
document.getElementById('recent-toggle').addEventListener('click', toggleRecent);

function label(tag, text, css = '') {
  const el = document.createElement(tag);
  el.textContent = text;
  el.className = css;
  return el;
}

function percent(n) {
  return n.toLocaleString(document.documentElement.lang, { style: 'percent', maximumFractionDigits: 1 });
}

function when(stamp) {
  return new Date(stamp).toLocaleString(document.documentElement.lang);
}

function bytes(n) {
  return n == null ? '—' : (n / 1048576).toLocaleString(document.documentElement.lang, { maximumFractionDigits: 2 }) + ' MiB';
}

async function reviewRequest(op, args = {}, signal) {
  const response = await fetch('/api/workspace', {
    method: 'POST',
    headers: { Authorization: 'Bearer ' + DASHBOARD_TOKEN, 'Content-Type': 'application/json' },
    body: JSON.stringify({ ...args, op }),
    signal,
  });
  const data = await response.json();
  if (!response.ok || data.error) {
    const error = new Error(data.error || response.statusText);
    error.status = response.status;
    throw error;
  }
  return data;
}

function action(key, callback, primary = false) {
  const button = label('button', t(key), primary ? 'btn' : 'btn btn-secondary');
  button.addEventListener('click', async () => {
    button.disabled = true;
    try { await callback(); }
    catch (error) {
      if (error.status === 409 && currentPage() === 'memory') await loadReview('memory');
      const message = document.getElementById('review-message');
      message.textContent = error.status === 409 ? t('Memory changed. Review again.') : error.message;
      message.classList.add('warning');
    }
    finally { button.disabled = false; }
  });
  return button;
}

function requestAction(key, op, args, subject, primary = false) {
  return action(key, async () => {
    if (!confirm(t(key) + '?\n' + subject)) return;
    const page = currentPage();
    const cards = Array.from(document.querySelectorAll('#review-list article'));
    const index = cards.findIndex(box => box.contains(document.activeElement));
    const position = window.scrollY;
    await reviewRequest(op, args);
    if (page !== currentPage()) return;
    await loadReview(page);
    if (page === 'memory' && index >= 0) {
      const next = document.querySelectorAll('#review-list article');
      next[Math.min(index, next.length - 1)]?.querySelector('button')?.focus({ preventScroll: true });
      window.scrollTo(0, position);
    }
    if (page === 'storage') fetchStats();
  }, primary);
}

function card(parent, title, subtitle) {
  const box = label('article', '', 'review-card panel');
  box.append(label('h3', title), label('div', subtitle, 'card-detail'));
  parent.append(box);
  return box;
}

function filterInput(key, text) {
  const search = document.createElement('input');
  search.type = 'search';
  search.placeholder = t(key);
  search.setAttribute('aria-label', search.placeholder);
  search.value = text;
  return search;
}

function memoryTitle(item) {
  return [t(item.scope), item.owner, item.key].filter(Boolean).join(' / ') || '#' + item.id;
}

function proposalCard(list, item, vault) {
  const title = memoryTitle(item);
  const box = card(list, title, [when(item.time), item.source].filter(Boolean).join(' · '));
  if (item.error) {
    box.append(label('p', item.error, 'warning'));
    return;
  }
  box.append(label('p', item.value));
  const old = Object.keys(item.current);
  if (old.length) box.append(label('p', t('Current') + ' · ' + old.join(' / '), item.conflict ? 'warning' : 'card-detail'));
  const decide = (key, decision) => requestAction(key, 'resolve',
    { id: item.id, decision, vault, revision: item.revision }, title + '\n' + item.value, decision === 'accept');
  const actions = label('div', '', 'review-tools');
  actions.append(decide('Accept', 'accept'), decide('Reject', 'reject'));
  if (item.conflict) actions.append(decide('Replace alternatives', 'correct'));
  box.append(actions);
}

function memoryCard(list, item, vault) {
  const { scope, owner, key, state } = item;
  const title = memoryTitle(item);
  const box = card(list, title, item.error || state.filepath);
  if (!state) return;
  box.classList.add('memory-card');
  const args = { scope, owner, key, vault, revision: state.revision };
  if (state.conflict) box.append(label('strong', t('Conflict'), 'warning'));
  if (item.stale) box.append(label('strong', t('Review after 90 days'), 'warning'));
  for (const [value, sources] of Object.entries(state.current)) {
    const row = label('div', '', 'review-row');
    const text = label('div', value);
    text.append(label('div', sources.join(' · '), 'card-detail'));
    const decide = (name, op) => requestAction(name, 'decide', { ...args, value, action: op }, title + '\n' + value);
    row.append(text, state.conflict ? decide('Replace alternatives', 'correct') : decide('Confirm', 'add'), decide('Reject', 'reject'));
    box.append(row);
  }
  const timeline = document.createElement('details');
  const body = label('div', '', 'timeline');
  const sources = [...new Set(Object.values(state.current).flat())];
  const evidence = label('div', sources.join(' · '), 'card-detail memory-sources');
  timeline.append(label('summary', [t('History'), state.event_count, state.updated && when(state.updated)].filter(Boolean).join(' · ')), evidence, body);
  let loaded = false;
  timeline.addEventListener('toggle', async () => {
    if (!timeline.open || loaded) return;
    loaded = true;
    body.textContent = t('Loading…');
    try {
      const events = await reviewRequest('memory_history', args);
      body.replaceChildren();
      for (const event of events.reverse()) {
        body.append(label('p', [when(event.time), t(event.action), event.value, event.source].join(' · ')));
      }
    } catch (error) {
      body.textContent = error.status === 409 ? t('Memory changed. Review again.') : error.message;
      loaded = false;
    }
  });
  box.append(timeline);
}

function memoryView(list, tools, { entries, proposals, vault }) {
  const search = filterInput('Filter memories', memoryFilter.text);
  const filters = label('div', '', 'review-tools');
  const paging = label('div', '', 'review-tools page-controls');
  tools.append(search, filters, paging);
  const prepare = (item, pending) => {
    const current = item.state?.current || item.current || {};
    const text = [memoryTitle(item), item.value, item.source, item.state?.filepath, item.error,
      ...Object.keys(current), ...Object.values(current).flat()].join(' ').toLocaleLowerCase();
    return { item, text, pending, conflict: item.conflict || item.state?.conflict };
  };
  const rows = [...proposals.map(item => prepare(item, true)), ...entries.map(item => prepare(item, false))];
  const statuses = {
    All: () => true, Proposals: row => row.pending, Conflict: row => row.conflict,
    'Review after 90 days': row => row.item.stale, Errors: row => row.item.error,
  };
  const size = 30;
  function render() {
    const term = memoryFilter.text.trim().toLocaleLowerCase();
    const matches = term ? rows.filter(row => row.text.includes(term)) : rows;
    filters.replaceChildren();
    for (const [status, include] of Object.entries(statuses)) {
      const count = matches.filter(include).length;
      if (!count && status === 'Errors' && memoryFilter.status !== status) continue;
      const button = action(status, () => {
        memoryFilter.status = status;
        memoryFilter.page = 0;
        render();
      });
      button.textContent += ' · ' + count;
      button.setAttribute('aria-pressed', String(memoryFilter.status === status));
      filters.append(button);
    }
    const visible = matches.filter(statuses[memoryFilter.status]);
    const pages = Math.max(1, Math.ceil(visible.length / size));
    memoryFilter.page = Math.min(memoryFilter.page, pages - 1);
    const page = memoryFilter.page;
    const move = delta => { memoryFilter.page += delta; render(); };
    paging.replaceChildren();
    paging.hidden = pages === 1;
    if (page > 0) paging.append(action('Previous', () => move(-1)));
    paging.append(label('span', (page + 1) + ' / ' + pages, 'card-detail'));
    if (page + 1 < pages) paging.append(action('Next', () => move(1)));
    list.replaceChildren();
    if (!visible.length) list.append(label('p', t('No memories found'), 'empty-state'));
    let group;
    for (const { item, pending } of visible.slice(page * size, (page + 1) * size)) {
      if (pending !== group) list.append(label('h2', t(pending ? 'Proposals' : 'Memory')));
      group = pending;
      if (pending) proposalCard(list, item, vault);
      else memoryCard(list, item, vault);
    }
  }
  search.addEventListener('input', () => {
    memoryFilter.text = search.value;
    memoryFilter.page = 0;
    render();
  });
  render();
}

function difference(a, b) {
  const left = (a ?? '').split('\n');
  const right = (b ?? '').split('\n');
  let start = 0;
  while (start < left.length && left[start] === right[start]) start++;
  let end = 0;
  while (end < Math.min(left.length, right.length) - start && left[left.length - 1 - end] === right[right.length - 1 - end]) end++;
  const n = left.length - start - end;
  const m = right.length - start - end;
  const edits = [];
  const remove = i => edits.push('− ' + (start + i + 1) + '  ' + left[start + i]);
  const insert = j => edits.push('+ ' + (start + j + 1) + '  ' + right[start + j]);
  // Align separate changes by longest common subsequence. Show a single
  // replacement block for large rewrites to bound the comparison matrix.
  let i = 0;
  let j = 0;
  if (n && m && n * m <= 500000) {
    const width = m + 1;
    const common = new Uint32Array((n + 1) * width);
    for (let a = n - 1; a >= 0; a--) {
      for (let b = m - 1; b >= 0; b--) {
        const pos = a * width + b;
        common[pos] = left[start + a] === right[start + b]
          ? common[pos + width + 1] + 1 : Math.max(common[pos + width], common[pos + 1]);
      }
    }
    while (i < n && j < m) {
      const pos = i * width + j;
      if (left[start + i] === right[start + j]) { i++; j++; }
      else if (common[pos + width] >= common[pos + 1]) remove(i++);
      else insert(j++);
    }
  }
  while (i < n) remove(i++);
  while (j < m) insert(j++);
  return edits;
}

function diffBlock(before, after) {
  const edits = difference(before, after);
  const added = edits.filter(line => line.startsWith('+')).length;
  const summary = '+' + added + '  −' + (edits.length - added);
  const changes = edits.join('\n');
  const pre = label('pre', changes ? summary + '\n' + changes : t('No changes'), 'diff');
  // Keep large replacements as plain text instead of creating thousands of nodes.
  if (changes && changes.length < 50000 && edits.length <= 500) {
    pre.replaceChildren();
    pre.append(label('strong', summary + '\n'));
    for (const line of edits) {
      pre.append(label('span', line + '\n', line.startsWith('+') ? 'added' : 'removed'));
    }
  }
  return pre;
}

function vaultName(row) {
  return row.vault?.split('/').filter(Boolean).at(-1) || row.vault;
}

function revisionCard(list, row) {
  const box = card(list, row.path, [row.actor === 'Dashboard' ? t('Dashboard') : row.actor,
    t(row.operation), when(row.time), vaultName(row)].join(' · '));
  box.title = row.vault || '';
  const preview = label('div', '', 'revision');
  if (row.destination) box.append(label('p', '→ ' + row.destination));
  const toggle = action('Preview', async () => {
    if (preview.children.length) {
      preview.replaceChildren();
      toggle.textContent = t('Preview');
      toggle.setAttribute('aria-expanded', 'false');
      return;
    }
    const data = await reviewRequest('preview', { id: row.id });
    if (data.truncated) preview.append(label('p', t('Partial preview. Restore uses the full version.'), 'warning'));
    if (data.after != null) preview.append(diffBlock(data.before, data.after));
    if (row.restorable) {
      preview.append(label('h4', t('Restore preview')), diffBlock(data.current, data.before));
      preview.append(requestAction('Restore previous version', 'restore', { id: row.id, revision: data.revision }, row.path, true));
    } else if (data.after == null) preview.append(label('p', t('No preview')));
    toggle.textContent = t('Show less');
    toggle.setAttribute('aria-expanded', 'true');
  });
  toggle.setAttribute('aria-expanded', 'false');
  box.append(toggle, preview);
}

function historyView(list, tools, data) {
  const rows = data.rows || data;
  const { cursors, grouped } = historyFilter;
  const search = filterInput('Filter by path', historyFilter.path);
  const filter = () => {
    historyFilter.path = search.value.trim();
    cursors.length = 0;
    return loadReview('history');
  };
  search.addEventListener('keydown', event => {
    if (event.key === 'Enter' && !event.isComposing) filter();
  });
  search.addEventListener('search', () => { if (!search.value) filter(); });
  const group = action('Group by note', () => {
    historyFilter.grouped = !grouped;
    list.replaceChildren();
    tools.replaceChildren();
    historyView(list, tools, data);
  });
  group.setAttribute('aria-pressed', String(grouped));
  tools.append(search, action('Search', filter), group);
  if (cursors.length) tools.append(action('Newer', () => { cursors.pop(); return loadReview('history'); }));
  if (cursors.length || data.has_more) tools.append(label('span', String(cursors.length + 1), 'card-detail'));
  if (data.has_more) tools.append(action('Older', () => {
    cursors.push(rows.at(-1).id);
    return loadReview('history');
  }));
  if (!rows.length) list.append(label('p', t('No revisions yet'), 'empty-state'));
  if (!grouped) {
    for (const row of rows) revisionCard(list, row);
    return;
  }
  const groups = new Map();
  for (const row of rows) {
    const key = JSON.stringify([row.vault, row.path]);
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(row);
  }
  for (const group of groups.values()) {
    const section = label('details', '', 'panel revision-group');
    section.title = group[0].vault;
    section.append(label('summary', [group[0].path, group.length, vaultName(group[0])].join(' · '), 'group-heading'));
    section.addEventListener('toggle', () => {
      if (section.open && section.children.length === 1) {
        for (const row of group) revisionCard(section, row);
      }
    });
    list.append(section);
  }
}

function storageView(list, tools, data) {
  const summary = label('div', '', 'storage-grid');
  for (const [key, count] of [['Models', data.models], ['Vector cache', data.vectors], ['History', data.history]]) {
    const metric = label('div', '', 'panel');
    metric.append(label('div', t(key), 'card-label'), label('strong', bytes(count)));
    if (key === 'Vector cache') {
      metric.append(label('div', data.vector_count == null ? t('Unavailable') :
        data.vector_count === 0 ? t('Empty cache') : t('Vectors') + ' · ' + data.vector_count, 'card-detail'));
    }
    summary.append(metric);
  }
  list.append(summary);
  if (data.vector_count > 0) tools.append(requestAction('Clear vector cache', 'clear_vectors', {}, bytes(data.vectors)));
  const describe = x => [x.backend, x.server, x.model, bytes(x.bytes)].filter(Boolean).join(' · ');
  list.append(label('h2', t('Active index')));
  card(list, data.active.name, describe(data.active));
  list.append(label('h2', t('Previous indexes') + ' · ' + data.previous.length));
  if (!data.previous.length) return;
  const table = label('table', '', 'panel index-table');
  const heading = label('tr', '');
  for (const key of ['INDEX', 'Date', 'DB Size', 'Status', 'Maintenance']) heading.append(label('th', t(key)));
  const head = label('thead', '');
  head.append(heading);
  const body = label('tbody', '');
  table.append(head, body);
  list.append(table);
  for (const item of data.previous) {
    const row = label('tr', '');
    const name = label('td', item.name);
    const location = [item.backend, item.server, item.model].filter(Boolean).join(' · ');
    name.append(label('div', location, 'card-detail'));
    const status = item.available ? (item.backend === 'sqlite' ? 'Profile matches' : 'Check on activation') : 'Unavailable';
    const actions = label('td', '');
    const controls = label('div', '', 'review-tools');
    const subject = [item.backend, item.server, item.name].filter(Boolean).join(' · ');
    if (item.available) controls.append(requestAction('Activate index', 'rollback', { id: item.id }, subject));
    if (item.removable) {
      const remove = requestAction('Delete permanently', 'delete_index', { id: item.id },
        subject + '\n' + t('Delete index data only. Markdown files are kept.'));
      remove.classList.add('danger');
      controls.append(remove);
    }
    actions.append(controls);
    row.append(name, label('td', when(item.time)), label('td', bytes(item.bytes)), label('td', t(status)), actions);
    body.append(row);
  }
}

function reviewArgs(page) {
  return page === 'history'
    ? { paged: true, before: historyFilter.cursors.at(-1), path: historyFilter.path }
    : {};
}

async function loadReview(page, background = false) {
  if (!reviewPages.has(page)) return;
  const render = { memory: memoryView, history: historyView, storage: storageView }[page];
  if (background && !reviewSnapshot) return;
  const serial = ++reviewSerial;
  const message = document.getElementById('review-message');
  const list = document.getElementById('review-list');
  const tools = document.getElementById('review-tools');
  if (!background) {
    if (reviewSnapshot?.page !== page) {
      list.replaceChildren();
      tools.replaceChildren();
      document.getElementById('footer').textContent = '';
    }
    reviewSnapshot = null;
    document.getElementById('review-title').textContent = t(page[0].toUpperCase() + page.slice(1));
    message.textContent = t('Loading…');
    message.classList.remove('warning');
  }
  try {
    const data = await reviewRequest(page, reviewArgs(page));
    if (serial !== reviewSerial) return;
    const snapshot = JSON.stringify(data);
    if (background) {
      if (reviewSnapshot.content !== snapshot) {
        message.textContent = t('Changes available. Refresh to view.');
        return;
      }
    } else {
      list.replaceChildren();
      tools.replaceChildren();
      render(list, tools, data);
      reviewSnapshot = { page, content: snapshot };
    }
    message.textContent = '';
    message.classList.remove('warning');
    refreshed();
  } catch (error) {
    if (serial === reviewSerial) {
      message.textContent = error.message;
      message.classList.add('warning');
    }
  }
}

document.getElementById('review-refresh').addEventListener('click', () => loadReview(location.hash.slice(1)));
for (const operation of ['diagnose', 'compare']) {
  document.getElementById(operation).addEventListener('click', () => testSearch(operation));
}
