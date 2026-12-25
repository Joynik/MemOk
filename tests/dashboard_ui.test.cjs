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

test('stats errors retain the last coverage and display the server message', async () => {
  const { get, context } = await dashboard();
  await new Promise(setImmediate);
  context.fetch = async () => ({ ok: false, json: async () => ({ error: 'Invalid TOML' }) });
  await get('live-refresh').events.change[0]();
  assert.equal(get('index-failures').textContent, 'Invalid TOML');
  assert.equal(get('d-indexed').textContent, '75% coverage');
});

test('preview uses the token and submits only the reviewed version after confirmation', async () => {
  const { get, context } = await dashboard();
  context.location.hash = '#history';
  const calls = [];
  context.fetch = async (url, options) => {
    if (url !== '/api/workspace') return { ok: false, json: async () => ({error:'busy'}) };
    assert.equal(options.headers.Authorization, 'Bearer test-token');
    const body = JSON.parse(options.body);
    calls.push(body);
    return { ok: true, json: async () => body.op === 'history'
      ? [{id:1, path:'a.md', actor:'local', restorable:true}]
      : { before:'one', after:'two', current:'three', revision:'reviewed' } };
  };
  await get('review-refresh').events.click[0]();
  const card = get('review-list').children[0];
  await card.children[2].events.click[0]();
  const preview = card.children[3];
  assert.match(preview.children[2].textContent, /three/);
  const restore = preview.children[3].events.click[0];
  context.confirm = () => false;
  await restore();
  assert.equal(calls.length, 2);
  context.confirm = () => true;
  await restore();
  assert.deepEqual(calls[2], {id:1, revision:'reviewed', op:'restore'});
});

test('diagnostics preserve errors and comparison requires consent', async () => {
  const { get, context } = await dashboard();
  await new Promise(setImmediate);
  let calls = 0;
  context.fetch = async () => {
    calls++;
    return { ok: false, json: async () => ({ error: 'Index changed' }) };
  };
  get('search-query').value = 'cache';
  context.confirm = () => false;
  await get('compare').events.click[0]();
  assert.equal(calls, 0);
  await get('diagnose').events.click[0]();
  assert.equal(get('search-results').children[0].textContent, 'Index changed');
});

async function reviewPage(name, respond) {
  const app = await dashboard();
  await new Promise(setImmediate);
  app.context.location.hash = '#' + name;
  const original = app.context.fetch;
  app.context.fetch = async (url, options) => url !== '/api/workspace' ? original(url, options)
    : { ok: true, json: async () => respond(JSON.parse(options.body)) };
  app.refresh = app.get('review-refresh').events.click[0];
  await app.refresh();
  app.list = app.get('review-list');
  app.tools = app.get('review-tools');
  return app;
}

function descendants(root) {
  return root.children.flatMap(child => typeof child === 'object' ? [child, ...descendants(child)] : []);
}

test('memory limits rendered rows, preserves filter and sends the reviewed state', async () => {
  const entries = Array.from({ length: 1000 }, (_, i) => ({
    scope:'project', owner:'demo', key:'entry_' + i,
    state:{ current:{ SQL:['a.md'] }, filepath:'a.md', revision:'abc', event_count:10, history:[] }
  }));
  const calls = [];
  const app = await reviewPage('memory', args => {
    calls.push(args);
    return { entries, proposals:[], vault:'demo' };
  });
  const cards = () => app.list.children.filter(c => c.id === 'article');
  assert.ok(cards().length > 0 && cards().length <= 50);
  const filter = () => descendants(app.tools).find(el => el.type === 'search');
  filter().value = 'entry_999';
  filter().events.input[0]();
  assert.equal(cards().length, 1);
  app.context.confirm = () => true;
  await descendants(cards()[0]).find(el => el.textContent === 'Confirm').events.click[0]();
  assert.equal(calls[1].vault, 'demo');
  assert.equal(calls[1].revision, 'abc');
  assert.equal(filter().value, 'entry_999');
  assert.equal(cards().length, 1);
});

test('history can page back and refresh without losing its cursor', async () => {
  const cursors = [];
  const app = await reviewPage('history', args => {
    cursors.push(args.before);
    return {rows:[{id:args.before ? 1 : 2, path:'a.md'}],has_more:!args.before};
  });
  const button = name => descendants(app.tools).find(el => el.textContent === name);
  assert.ok(button('Older'));
  await button('Older').events.click[0]();
  assert.ok(!button('Older'));
  await app.refresh();
  await button('Newer').events.click[0]();
  assert.deepEqual(cursors,[undefined,2,2,undefined]);
});

test('text only mode hides entire service badges', async () => {
  const { get } = await dashboard({textOnly:true});
  await new Promise(setImmediate);
  assert.equal(get('service-ollama').hidden, true);
  assert.equal(get('service-model').hidden, true);
});

test('empty vector cache has no clear action', async () => {
  const app = await reviewPage('storage', () => ({active:{},previous:[],vectors:12288,vector_count:0}));
  assert.ok(!descendants(app.tools).some(el => el.textContent === 'Clear vector cache'));
});

test('live updates fetch the open section and leave the current preview intact', async () => {
  let count = 0;
  const app = await reviewPage('history', () => [{id:++count,path:'a.md'}]);
  const first = app.list.children[0];
  app.get('live-refresh').checked = true;
  await app.get('live-refresh').events.change[0]();
  assert.equal(count,2);
  assert.equal(app.list.children[0],first);
  assert.match(app.get('review-message').textContent,/refresh/i);
});

test('comparison shows rank changes on the same passages without inventing a matching line', async () => {
  const {get,context} = await dashboard();
  await new Promise(setImmediate);
  const results = ['one.md','two.md'].map(path => ({path,similarity:0.5,content:'notes'}));
  const details = results.map(({path},i) => ({path, coverage:0, line:null, passage_start:8, vote:0,
    models:{'local:e5-small':0.9-i/2, 'local:minilm':0.5+i/3}}));
  context.confirm = () => true;
  context.fetch = async () => ({ok:true,json:async()=>({results,details})});
  get('search-query').value='semantic';
  await get('compare').events.click[0]();
  const labels = descendants(get('search-results')).map(el=>el.textContent).join(' ');
  assert.match(labels,/Passage starts at line 8/);
  assert.match(labels,/↑1/);
  assert.match(labels,/↓1/);
});

test('index deletion names the server and schema and distinguishes the notes', async () => {
  const previous = [{name:'memok_archive', server:'localhost:5432/test',backend:'postgres',removable:true}];
  const app = await reviewPage('storage', () => ({active:{},previous}));
  let message;
  app.context.confirm = prompt => { message = prompt; return false; };
  await descendants(app.list).find(el => el.textContent === 'Delete permanently').events.click[0]();
  assert.match(message,/localhost:5432\/test/);
  assert.match(message,/memok_archive/);
  assert.match(message,/Markdown/);
});
