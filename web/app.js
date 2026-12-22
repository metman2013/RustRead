'use strict';

const $ = id => document.getElementById(id);

/** Creates an element. Strings become text nodes, never markup. */
function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key.includes('-')) node.setAttribute(key, value);
    else node[key] = value;
  }
  node.append(...children);
  return node;
}

let feeds = [];
/** What is on screen: {feed: id}, {folder: name}, {starred: true} or {} for everything. */
let view = {};
let items = [];
let more = false;
let newestId = 0;
let selected = -1;
let openId = null;
/** Bumped on every reload so answers to outdated requests are dropped. */
let generation = 0;
let loadingMore = false;

// ---- Server ---------------------------------------------------------------

async function api(method, path, body) {
  const options = { method, headers: { 'X-RustRead': '1' } };
  if (typeof body === 'string') {
    options.headers['Content-Type'] = 'text/plain';
    options.body = body;
  } else if (body) {
    options.headers['Content-Type'] = 'application/json';
    options.body = JSON.stringify(body);
  }
  let response;
  try {
    response = await fetch('api/' + path, options);
  } catch {
    throw new Error('RustRead is not running');
  }
  const data = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(data.error || `Request failed (${response.status})`);
  return data;
}

let toastTimer;
function toast(message) {
  $('toast').textContent = message;
  $('toast').hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { $('toast').hidden = true; }, 4000);
}

/** Runs an action, disabling its button meanwhile and reporting any failure. */
async function run(action, button) {
  if (button?.disabled) return;
  if (button) button.disabled = true;
  try {
    await action();
  } catch (error) {
    toast(error.message);
  } finally {
    if (button) button.disabled = false;
  }
}

const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;

// ---- Sidebar --------------------------------------------------------------

async function loadFeeds() {
  const data = await api('GET', 'feeds');
  feeds = data.feeds;
  $('user').textContent = data.user || 'Share';
  $('user').href = data.user ? '/' : '/people';
  $('user').title = data.user ? 'Switch person' : 'Add people';
  if (view.feed && !feeds.some(f => f.id === view.feed)) view = {};
  if (view.folder && !feeds.some(f => f.folder === view.folder)) view = {};
  renderNav();
}

const folderNames = () => [...new Set(feeds.map(f => f.folder).filter(Boolean))]
  .sort((a, b) => a.localeCompare(b));

function navButton(name, target, unread, extra = {}) {
  const current = JSON.stringify(target) === JSON.stringify(view);
  const button = el('button', { onclick: () => go(target), title: extra.title || name });
  button.className = [extra.className, unread ? 'unread' : ''].filter(Boolean).join(' ');
  if (current) button.setAttribute('aria-current', 'page');
  button.append(el('span', { className: 'name' }, name));
  if (extra.failed) button.append(el('span', { className: 'warning', 'aria-label': 'Update failed' }, '!'));
  if (unread) button.append(el('span', { className: 'count' }, String(unread)));
  return button;
}

function renderNav() {
  const total = list => list.reduce((sum, f) => sum + f.unread, 0);
  const feedButton = (f, className) => navButton(f.title, { feed: f.id }, f.unread, {
    className, failed: f.last_error,
    title: f.last_error ? `${f.title}\nUpdate failed: ${f.last_error}` : f.title,
  });
  const nodes = [
    navButton('All items', {}, total(feeds)),
    navButton('Starred', { starred: true }, 0),
  ];
  for (const name of folderNames()) {
    const inside = feeds.filter(f => f.folder === name);
    nodes.push(navButton(name, { folder: name }, total(inside), { className: 'folder' }));
    nodes.push(...inside.map(f => feedButton(f, 'child')));
  }
  const loose = feeds.filter(f => !f.folder).map(f => feedButton(f, ''));
  if (loose.length) loose[0].classList.add('folder');
  $('nav').replaceChildren(...nodes, ...loose);
  $('folders').replaceChildren(...folderNames().map(value => el('option', { value })));

  const feed = feeds.find(f => f.id === view.feed);
  $('heading').textContent = feed?.title ?? view.folder ?? (view.starred ? 'Starred' : 'All items');
  $('edit-feed').hidden = !feed;
  $('feed-error').hidden = !feed?.last_error;
  $('feed-error').textContent = feed?.last_error ? `Last update failed: ${feed.last_error}` : '';
  $('show').hidden = Boolean(view.starred);
  const unread = total(feeds);
  document.title = unread ? `(${unread}) RustRead` : 'RustRead';
}

function go(target) {
  view = target;
  $('search').value = '';
  document.body.classList.remove('menu');
  renderNav();
  return run(loadItems);
}

// ---- Items ----------------------------------------------------------------

function filter() {
  const q = $('search').value.trim();
  const result = { ...view };
  // Starred items and search results are shown whether or not they were read.
  if (!view.starred && !q && $('show').value === 'unread') result.unread = true;
  if (q) result.q = q;
  return result;
}

async function loadItems() {
  const mine = ++generation;
  const page = await api('GET', 'items?' + new URLSearchParams(filter()));
  if (mine !== generation) return;
  items = page.items;
  more = page.more;
  newestId = page.newest_id;
  selected = -1;
  openId = null;
  loadingMore = false;
  renderItems();
  $('items').scrollTop = 0;
}

async function loadMore() {
  if (!more || loadingMore) return;
  loadingMore = true;
  const mine = generation;
  const last = items[items.length - 1];
  try {
    const page = await api('GET', 'items?' + new URLSearchParams({
      ...filter(), before_published: last.published, before_id: last.id,
    }));
    if (mine !== generation) return;
    const start = items.length;
    items.push(...page.items);
    more = page.more;
    $('items').querySelector('.more')?.remove();
    $('items').append(...page.items.map((item, i) => renderItem(item, start + i)));
    if (more) $('items').append(moreButton());
  } finally {
    if (mine === generation) loadingMore = false;
  }
}

const moreButton = () => el('button', { className: 'more', onclick: () => run(loadMore) }, 'Load more');

function renderItems() {
  if (!items.length) {
    let message = 'Nothing here.';
    if (!feeds.length) message = 'Welcome! Subscribe to a website, or import an OPML file from another reader.';
    else if ($('search').value.trim()) message = 'No matching items.';
    else if (view.starred) message = 'Star items to keep them here.';
    else if ($('show').value === 'unread') message = 'You’re all caught up.';
    $('items').replaceChildren(el('p', { className: 'empty' }, message));
    return;
  }
  $('items').replaceChildren(...items.map(renderItem));
  if (more) $('items').append(moreButton());
}

function formatDate(seconds) {
  const date = new Date(seconds * 1000);
  const now = new Date();
  if (date.toDateString() === now.toDateString()) {
    return date.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  }
  const year = date.getFullYear() === now.getFullYear() ? undefined : 'numeric';
  return date.toLocaleDateString([], { month: 'short', day: 'numeric', year });
}

function renderItem(item, index) {
  const star = el('button', { className: 'star', onclick: event => {
    event.stopPropagation();
    run(() => setItem(index, { starred: !item.starred }));
  } });
  const row = el('div', { className: 'row', onclick: () => { select(index); run(() => toggle(index)); } },
    star,
    el('span', { className: 'source' }, item.feed_title),
    el('span', { className: 'summary' },
      el('b', {}, item.title),
      el('span', { className: 'snippet' }, item.snippet ? ' – ' + item.snippet : '')),
    el('time', { dateTime: new Date(item.published * 1000).toISOString() }, formatDate(item.published)));
  const node = el('div', { className: 'item' }, row);
  updateItem(node, item);
  return node;
}

const itemNode = index => $('items').querySelectorAll('.item')[index];

/** Reflects read/starred state in an existing row. */
function updateItem(node, item) {
  node.classList.toggle('read', item.read);
  const star = node.querySelector('.star');
  star.textContent = item.starred ? '★' : '☆';
  star.setAttribute('aria-pressed', item.starred);
  star.setAttribute('aria-label', 'Star');
  const markButton = node.querySelector('.mark');
  if (markButton) markButton.textContent = item.read ? 'Mark as unread' : 'Mark as read';
}

async function setItem(index, change) {
  const item = items[index];
  await api('PATCH', 'items/' + item.id, change);
  if ('read' in change && change.read !== item.read) {
    const feed = feeds.find(f => f.id === item.feed_id);
    if (feed) feed.unread = Math.max(0, feed.unread + (change.read ? -1 : 1));
    renderNav();
  }
  Object.assign(item, change);
  if (items[index] === item) updateItem(itemNode(index), item);
}

function select(index) {
  if (index < 0 || index >= items.length) return false;
  itemNode(selected)?.classList.remove('selected');
  selected = index;
  itemNode(index).classList.add('selected');
  itemNode(index).scrollIntoView({ block: 'nearest' });
  if (index >= items.length - 5) run(loadMore);
  return true;
}

function closeItem() {
  $('items').querySelector('article')?.remove();
  openId = null;
}

async function toggle(index) {
  const item = items[index];
  const wasOpen = openId === item.id;
  closeItem();
  if (wasOpen) return;
  openId = item.id;
  const { content } = await api('GET', 'items/' + item.id);
  if (openId !== item.id) return; // the user has moved on

  const body = el('div', { className: 'content' });
  body.innerHTML = content; // sanitized by the server before it was stored
  // Episode feeds hold a few preview panels; the comic itself is read on WEBTOON.
  const comic = item.url?.startsWith('https://www.webtoons.com/');
  body.classList.toggle('comic', Boolean(comic));
  const heading = item.url
    ? el('a', { href: item.url, target: '_blank', rel: 'noopener noreferrer' }, item.title)
    : item.title;
  const byline = [item.feed_title, item.author, new Date(item.published * 1000).toLocaleString([], {
    dateStyle: 'medium', timeStyle: 'short',
  })].filter(Boolean).join(' · ');
  const actions = el('div', { className: 'actions' },
    el('button', { className: 'mark', onclick: () => run(() => setItem(index, { read: !item.read })) }));
  if (item.url) actions.append(el('button', {
    className: comic ? 'primary' : '', onclick: () => openOriginal(item),
  }, comic ? 'Read episode' : 'View original'));
  const node = itemNode(index);
  node.append(el('article', {},
    el('h3', {}, heading), el('p', { className: 'byline' }, byline),
    ...(comic ? [actions, body] : [body, actions]))); // comic panels are very tall
  updateItem(node, item);
  $('items').scrollTop = node.offsetTop;
  if (!item.read) await setItem(index, { read: true });
}

function openOriginal(item) {
  if (item?.url) window.open(item.url, '_blank', 'noopener,noreferrer');
}

// ---- Actions --------------------------------------------------------------

const markAll = () => run(async () => {
  const { marked } = await api('POST', 'mark-read', { filter: filter(), up_to: newestId });
  await loadFeeds();
  await loadItems();
  toast(marked ? `Marked ${plural(marked, 'item')} as read` : 'Nothing to mark as read');
}, $('mark-all'));

async function refreshNow() {
  $('refresh').textContent = 'Refreshing…';
  try {
    const { new_items, failed_feeds } = await api('POST', 'refresh');
    await loadFeeds();
    // Don't pull an article out from under the reader.
    if (openId === null) await loadItems();
    const failures = failed_feeds ? `; ${plural(failed_feeds, 'feed')} failed` : '';
    toast((new_items ? plural(new_items, 'new item') : 'No new items') + failures);
  } finally {
    $('refresh').textContent = 'Refresh';
  }
}
const refresh = () => run(refreshNow, $('refresh'));

function showDialog(id) {
  const dialog = $(id);
  dialog.querySelector('form')?.reset();
  const error = dialog.querySelector('.error');
  if (error) error.textContent = '';
  document.body.classList.remove('menu');
  dialog.showModal();
}

/** Submits a dialog's form, keeping it open with a message if that fails. */
function onSubmit(id, action) {
  const dialog = $(id);
  const form = dialog.querySelector('form');
  form.addEventListener('submit', async event => {
    event.preventDefault();
    const button = form.querySelector('button.primary');
    const error = form.querySelector('.error');
    error.textContent = '';
    button.disabled = true;
    try {
      await action(Object.fromEntries(new FormData(form)));
      dialog.close();
    } catch (e) {
      error.textContent = e.message;
    } finally {
      button.disabled = false;
    }
  });
}

onSubmit('subscribe-dialog', async values => {
  const { id, added } = await api('POST', 'feeds', values);
  await loadFeeds();
  // If the dialog was dismissed meanwhile, leave the reader where they are.
  if ($('subscribe-dialog').open) await go({ feed: id });
  if (!added) toast('You are already subscribed to this feed');
});

function editFeed() {
  const feed = feeds.find(f => f.id === view.feed);
  if (!feed) return;
  showDialog('edit-dialog');
  delete $('unsubscribe').dataset.sure;
  $('unsubscribe').textContent = 'Unsubscribe';
  const form = $('edit-dialog').querySelector('form');
  form.elements.title.value = feed.title;
  form.elements.folder.value = feed.folder || '';
  form.querySelector('.address').textContent = feed.url;
}

onSubmit('edit-dialog', async values => {
  const feed = feeds.find(f => f.id === view.feed);
  // Only send a changed name, so the feed's own title keeps updating.
  if (values.title === feed.title) delete values.title;
  await api('PATCH', 'feeds/' + feed.id, values);
  await loadFeeds();
  await loadItems();
});

// Asks on the button itself, as confirm() does not work everywhere in the app.
$('unsubscribe').onclick = event => run(async () => {
  if (!$('unsubscribe').dataset.sure) {
    $('unsubscribe').dataset.sure = 'yes';
    $('unsubscribe').textContent = 'Delete feed and items?';
    return;
  }
  const feed = feeds.find(f => f.id === view.feed);
  await api('DELETE', 'feeds/' + feed.id);
  $('edit-dialog').close();
  view = {};
  await loadFeeds();
  await loadItems();
}, event.currentTarget);

$('opml-file').onchange = event => run(async () => {
  const [file] = event.target.files;
  if (!file) return;
  const text = await file.text();
  event.target.value = '';
  const { added, existing } = await api('POST', 'opml', text);
  await loadFeeds();
  toast(`Imported ${plural(added, 'feed')}` + (existing ? `; ${existing} already there` : ''));
  if (added) refresh();
});

// ---- Wiring ---------------------------------------------------------------

$('subscribe').onclick = () => showDialog('subscribe-dialog');
$('help').onclick = () => showDialog('help-dialog');
$('import').onclick = () => $('opml-file').click();
$('edit-feed').onclick = editFeed;
$('mark-all').onclick = markAll;
$('refresh').onclick = refresh;
$('menu').onclick = () => document.body.classList.add('menu');
$('scrim').onclick = () => document.body.classList.remove('menu');
for (const button of document.querySelectorAll('[data-close]')) {
  button.onclick = () => button.closest('dialog').close();
}

// People may share this browser, so remember it per page.
const showKey = 'show:' + location.pathname;
$('show').value = localStorage.getItem(showKey) === 'all' ? 'all' : 'unread';
$('show').onchange = () => {
  localStorage.setItem(showKey, $('show').value);
  $('show').blur();
  run(loadItems);
};

let searchTimer;
$('search').oninput = () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => run(loadItems), 250);
};

$('items').addEventListener('scroll', () => {
  const list = $('items');
  if (list.scrollHeight - list.scrollTop - list.clientHeight < 600) run(loadMore);
});

let pendingG = false;
document.addEventListener('keydown', event => {
  if (event.ctrlKey || event.metaKey || event.altKey || document.querySelector('dialog[open]')) return;
  if (event.target.closest('input, select, textarea')) {
    if (event.key === 'Escape') event.target.blur();
    return;
  }
  // Let Enter activate whatever button or link has the focus.
  if (event.key === 'Enter' && event.target.closest('button, a, audio, video')) return;
  const afterG = pendingG;
  pendingG = false;
  const step = (by, open) => {
    if (select(selected + by) && open && openId !== items[selected].id) run(() => toggle(selected));
  };
  const current = items[selected];
  const actions = {
    j: () => step(1, true),
    k: () => step(-1, true),
    n: () => step(1, false),
    p: () => step(-1, false),
    o: () => current && run(() => toggle(selected)),
    Enter: () => current && run(() => toggle(selected)),
    v: () => openOriginal(current),
    s: () => current && run(() => setItem(selected, { starred: !current.starred })),
    m: () => current && run(() => setItem(selected, { read: !current.read })),
    A: markAll,
    r: refresh,
    a: () => showDialog('subscribe-dialog'),
    g: () => { pendingG = true; },
    '/': () => $('search').focus(),
    '?': () => showDialog('help-dialog'),
  };
  if (afterG) Object.assign(actions, { a: () => go({}), s: () => go({ starred: true }) });
  if (Object.hasOwn(actions, event.key)) {
    event.preventDefault();
    actions[event.key]();
  }
});

run(async () => {
  await loadFeeds();
  await loadItems();
});

// Pick up what the background refresh found; the list itself stays put.
setInterval(() => { if (!document.hidden) loadFeeds().catch(() => {}); }, 60_000);
