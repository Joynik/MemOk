const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { test } = require('node:test');
const vm = require('node:vm');
const { join } = require('node:path');

const source = name => readFileSync(join(__dirname, '../src/dashboard_ui', name), 'utf8');
const noop = () => {};

async function dashboard({ textOnly } = {}) {
  const elements = new Map();
  function element(id) {
    return {
      id,
      options: [],
      selectedOptions: [],
      dataset: {},
      content: 'test-token',
      style: {},
      classList: { add: noop, remove: noop, toggle: noop },
      events: {},
      children: [],
      append(...items) { this.children.push(...items); },
      appendChild(item) { this.append(item); this.options.push(item); },
      replaceChildren() { this.children = []; },
      setAttribute: noop,
      insertAdjacentElement: noop,
      addEventListener(type, callback) { (this.events[type] ??= []).push(callback); },
      querySelector() { return this; },
    };
  }
  const get = id => {
    if (!elements.has(id)) elements.set(id, element(id));
    return elements.get(id);
  };
  if (textOnly !== undefined) {
    const mode = get('search-mode');
    mode.options = ['hybrid', 'semantic', 'keyword'].map(value => ({ value }));
    mode.value = 'hybrid';
  }
  const replies = {
    '/api/health': { instance: 'test' },
    '/api/vaults': { vaults: [
      { name: 'Notes', path: '/one/Notes' },
      { name: 'Notes', path: '/two/Notes' },
    ] },
    '/api/stats': { text_only: textOnly, indexed_count: 10, matched_note_count: 6, vault_file_count: 8, recent_notes: [] },
  };
  let searchReply = { results: [] };
  const context = vm.createContext({
    document: {
      documentElement: get('html'),
      querySelector: () => get('meta'),
      querySelectorAll: () => [],
      addEventListener: noop,
      createElement: element,
      createTreeWalker: () => ({ nextNode: () => false }),
      getElementById: get,
    },
    window: { matchMedia: () => ({ matches: false }), addEventListener: noop },
    location: {},
    localStorage: { getItem: noop, setItem: noop },
    NodeFilter: { SHOW_TEXT: 4 },
    navigator: { language: 'en', languages: ['en'] },
    AbortController,
    AbortSignal,
    setTimeout: noop,
    clearTimeout: noop,
    setInterval: noop,
    fetch: async url => ({
      ok: true,
      json: async () => url.startsWith('/api/search?') ? searchReply : replies[url],
    }),
  });
  const translations = new vm.SourceTextModule(source('i18n.js'), { context });
  const module = new vm.SourceTextModule(source('dashboard.js'), { context });
  await module.link(specifier => {
    assert.equal(specifier, './i18n.js');
    return translations;
  });
  await module.evaluate();
  return { get, context, setSearchReply: reply => { searchReply = reply; } };
}

test('language changes translate an empty search and preserve server errors', async () => {
  const { get, setSearchReply } = await dashboard();
  const changeLanguage = event => {
    for (const callback of get('language-select').events.change) callback(event);
  };
  const message = () => get('search-results').children[0].textContent;
  get('search-query').value = 'example';
  const search = get('btn-search').events.click[0];
  await search();
  assert.equal(message(), 'No results found.');
  changeLanguage({ target: { value: 'ru' } });
  assert.equal(message(), 'Ничего не найдено.');
  setSearchReply({ error: 'Database offline' });
  await search();
  changeLanguage({ target: { value: 'en' } });
  assert.equal(message(), 'Database offline');
});

test('same-name vaults use distinct paths and coverage excludes orphaned records', async () => {
  const { get } = await dashboard();
  await new Promise(setImmediate);
  assert.deepEqual(get('search-vault').options.map(option => [option.value, option.textContent]), [
    ['/one/Notes', '/one/Notes'],
    ['/two/Notes', '/two/Notes'],
  ]);
  assert.equal(get('d-indexed').textContent, '75% coverage');
});

test('only the latest search renders, including network failures', async () => {
  const { get, context } = await dashboard();
  const search = get('btn-search').events.click[0];
  get('search-query').value = 'old';
  let finish;
  let signal;
  context.fetch = (_, options) => {
    signal = options.signal;
    return new Promise(resolve => { finish = resolve; });
  };
  const pending = search();
  get('search-query').value = 'new';
  context.fetch = async () => { throw new Error('offline'); };
  await search();
  assert.equal(signal.aborted, true);
  finish({ json: async () => ({ results: [] }) });
  await pending;
  assert.equal(get('search-results').children[0].textContent, 'Search failed');
});

test('prune requires confirmation and reports the removed count', async () => {
  const { get, context } = await dashboard();
  const prune = get('btn-prune').events.click[0];
  const calls = [];
  const original = context.fetch;
  context.fetch = async (url, options) => {
    if (url !== '/api/prune') return original(url, options);
    calls.push([options.method, options.headers.Authorization]);
    return { json: async () => ({ ok: true, deleted: 2 }) };
  };
  context.confirm = () => false;
  await prune();
  assert.equal(calls.length, 0);
  context.confirm = () => true;
  await prune();
  assert.deepEqual(calls, [['POST', 'Bearer test-token']]);
  assert.equal(get('prune-status').textContent, 'Removed: 2');
});

test('SQLite text-only mode offers only keyword search', async () => {
  const { get } = await dashboard({ textOnly: true });
  await new Promise(setImmediate);
  const mode = get('search-mode');
  assert.equal(mode.value, 'keyword');
  assert.deepEqual(mode.options.filter(option => !option.disabled).map(option => option.value), ['keyword']);
});

test('Enter searches and short excerpts stay intact while long ones expand', async () => {
  const {get,setSearchReply}=await dashboard();
  get('search-query').value='rail';
  const long='🚉'.repeat(230);
  setSearchReply({results:[
    {path:'short.md',similarity:1,content:'Train'},
    {path:'long.md',similarity:0.9,content:long}
  ]});
  await get('search-query').events.keydown[0]({key:'Enter'});
  const [shortCard,longCard]=get('search-results').children;
  assert.equal(shortCard.children[3].textContent,'Train');
  assert.equal(longCard.children[3].textContent,'🚉'.repeat(200)+'…');
  longCard.children[4].events.click[0]();
  assert.equal(longCard.children[3].textContent,long);
  longCard.children[4].events.click[0]();
  assert.equal(longCard.children[3].textContent,'🚉'.repeat(200)+'…');
});
