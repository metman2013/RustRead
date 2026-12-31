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
  if (!response.ok) {
    const error = new Error(data.error || `Request failed (${response.status})`);
    throw Object.assign(error, { status: response.status });
  }
  return data;
}

let toastTimer;
/** Shows a message for a while. A problem stays until dismissed. */
function toast(message, problem = false) {
  $('toast').querySelector('span').textContent = message;
  $('toast').querySelector('button').hidden = !problem;
  clearTimeout(toastTimer);
  if (message && !problem) toastTimer = setTimeout(() => toast(''), 8000);
}
$('toast').querySelector('button').onclick = () => {
  toast('');
  $('heading').focus();
};

/** Runs an action, disabling its button meanwhile and reporting any failure. */
async function run(action, button) {
  if (button?.disabled) return;
  const focused = button && document.activeElement === button;
  if (button) button.disabled = true;
  try {
    await action();
  } catch (error) {
    toast(error.message, true);
  } finally {
    if (button) button.disabled = false;
    // Disabling it lost the focus.
    if (focused && document.activeElement === document.body) button.focus();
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
  $('user').setAttribute('aria-label', data.user ? `${data.user}, switch person` : 'Share, add people');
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
  button.dataset.target = JSON.stringify(target);
  if (current) button.setAttribute('aria-current', 'page');
  button.append(el('span', { className: 'name' }, name));
  if (extra.failed) button.append(el('span', { className: 'warning', role: 'img', 'aria-label': 'Update failed' }, '!'));
  if (unread) button.append(el('span', { className: 'count' }, String(unread),
    el('span', { className: 'unseen' }, ' unread')));
  return button;
}

function renderNav() {
  const total = list => list.reduce((sum, f) => sum + f.unread, 0);
  const entry = (...parts) => el('li', {}, ...parts);
  const list = (...entries) => el('ul', { role: 'list' }, ...entries);
  const row = (name, target, ...rest) => el('div', { className: 'nav-row' },
    navButton(name, target, ...rest),
    el('button', { className: 'delete', 'aria-label': `Delete ${name}`, onclick: () => askToDelete(target) }, '✕'));
  const feedEntry = f => entry(row(f.title, { feed: f.id }, f.unread, {
    failed: f.last_error,
    title: f.last_error ? `${f.title}\nUpdate failed: ${f.last_error}` : f.title,
  }));
  const nodes = [
    entry(navButton('All items', {}, total(feeds))),
    entry(navButton('Starred', { starred: true }, 0)),
  ];
  for (const name of folderNames()) {
    const inside = feeds.filter(f => f.folder === name);
    nodes.push(entry(
      row(name, { folder: name }, total(inside), { className: 'folder' }),
      list(...inside.map(feedEntry))));
  }
  const loose = feeds.filter(f => !f.folder).map(feedEntry);
  if (loose.length) loose[0].classList.add('folder');
  const focused = document.activeElement.closest('#nav button')?.dataset.target;
  $('nav').replaceChildren(list(...nodes, ...loose));
  if (focused) {
    [...$('nav').querySelectorAll('button')].find(b => b.dataset.target === focused)?.focus();
  }
  $('folders').replaceChildren(...folderNames().map(value => el('option', { value })));

  const feed = feeds.find(f => f.id === view.feed);
  $('heading').textContent = feed?.title ?? view.folder ?? (view.starred ? 'Starred' : 'All items');
  $('edit-feed').hidden = !feed;
  $('delete-feed').hidden = !feed && !view.folder;
  $('feed-error').hidden = !feed?.last_error;
  $('feed-error').textContent = feed?.last_error ? `Last update failed: ${feed.last_error}` : '';
  $('show').hidden = Boolean(view.starred);
  const unread = total(feeds);
  document.title = `${unread ? `(${unread}) ` : ''}${$('heading').textContent} – RustRead`;
}

function go(target) {
  view = target;
  $('search').value = '';
  renderNav();
  if (menuOpen()) {
    setMenu(false);
    $('heading').focus();
  }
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
  const focused = $('items').contains(document.activeElement);
  renderItems();
  if (focused) $('items').focus();
  $('items').scrollTop = 0;
  $('status').textContent = items.length
    ? `${more ? 'First ' : ''}${plural(items.length, 'item')}` : $('items').textContent;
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
    const button = $('items').querySelector('.more');
    const focused = button && document.activeElement === button;
    button?.remove();
    $('items').append(...page.items.map((item, i) => renderItem(item, start + i)));
    if (more) $('items').append(moreButton());
    if (focused) focusItem(start);
  } finally {
    if (mine === generation) loadingMore = false;
  }
}

const moreButton = () => el('button', { className: 'more', onclick: () => run(loadMore) }, 'Load more');

function renderItems() {
  if (!items.length) {
    let message = 'Nothing here.';
    if (!feeds.length) message = 'Welcome! Subscribe to a website, or import your bookmarks or the feeds of another reader.';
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
    el('div', { className: 'summary' },
      // A click on it, also with the keyboard, is handled by the row.
      el('h2', {}, el('button', { className: 'open', 'aria-expanded': 'false' },
        el('span', { className: 'unseen state' }), item.title)),
      el('span', { className: 'snippet' }, item.snippet ? ' – ' + item.snippet : '')),
    el('time', { dateTime: new Date(item.published * 1000).toISOString() }, formatDate(item.published)),
    ...(item.image ? [cover(item)] : []));
  const node = el('div', { className: 'item' }, row);
  node.addEventListener('focusin', () => highlight(index));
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
  star.setAttribute('aria-label', `Star ${item.title}`);
  node.querySelector('.state').textContent = item.read ? '' : 'Unread: ';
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

/** Makes this the item that shortcuts apply to. */
function highlight(index) {
  itemNode(selected)?.classList.remove('selected');
  selected = index;
  itemNode(index).classList.add('selected');
}

const focusItem = index => itemNode(index)?.querySelector('.open').focus({ preventScroll: true });

function select(index) {
  if (index < 0 || index >= items.length) return false;
  highlight(index);
  focusItem(index);
  itemNode(index).scrollIntoView({ block: 'nearest' });
  if (index >= items.length - 5) run(loadMore);
  return true;
}

function closeItem() {
  const article = $('items').querySelector('article');
  if (article) {
    const node = article.parentNode;
    const focused = article.contains(document.activeElement);
    article.remove();
    if (focused) node.querySelector('.open').focus({ preventScroll: true });
  }
  $('items').querySelector('.open[aria-expanded=true]')?.setAttribute('aria-expanded', 'false');
  openId = null;
}

async function toggle(index) {
  const item = items[index];
  const wasOpen = openId === item.id;
  closeItem();
  if (wasOpen) return;
  openId = item.id;
  const opener = itemNode(index).querySelector('.open');
  opener.setAttribute('aria-expanded', 'true');
  let content;
  try {
    ({ content } = await api('GET', 'items/' + item.id));
  } catch (error) {
    if (openId === item.id) closeItem();
    throw error;
  }
  if (openId !== item.id) return; // the user has moved on

  const body = el('div', { className: 'content' });
  const template = el('template'); // nothing in it loads before it is tidied
  template.innerHTML = content; // sanitized by the server before it was stored
  tidyContent(template.content);
  body.append(template.content);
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
  const article = el('article', { tabIndex: -1, 'aria-labelledby': 'article-title' },
    el('h3', { id: 'article-title' }, heading), el('p', { className: 'byline' }, byline),
    ...(comic ? [actions, body] : [body, actions])); // comic panels are very tall
  node.append(article);
  // Reading starts here, and Space and the arrows scroll; Shift+Tab goes back.
  if (document.activeElement === opener) article.focus({ preventScroll: true });
  updateItem(node, item);
  $('items').scrollTop = node.offsetTop;
  if (!item.read) await setItem(index, { read: true });
}

const webtoonImages = 'https://swebtoon-phinf.pstatic.net/';
const relayed = address => 'api/webtoon-image?url=' + encodeURIComponent(address);

/** The picture beside an item in the list. It adds nothing for screen readers. */
function cover({ image }) {
  // Their server can make them smaller; the panels themselves are huge.
  const src = image.startsWith(webtoonImages) ? relayed(image.split('?')[0] + '?type=f218_218') : image;
  const node = el('img', { className: 'cover', alt: '', loading: 'lazy' });
  node.onerror = () => node.remove();
  node.src = src; // after `loading`, or it would load at once
  return node;
}

/** Makes up for what feeds leave out. */
function tidyContent(body) {
  // Their headings belong below that of the article.
  const headings = [...body.querySelectorAll('h1, h2, h3, h4, h5, h6')];
  const top = Math.min(...headings.map(h => Number(h.localName[1])));
  for (const h of headings) h.setAttribute('aria-level', Math.min(6, Number(h.localName[1]) - top + 4));
  // Firefox blocks these as trackers, so the server passes them on.
  for (const image of body.querySelectorAll(`img[src^="${webtoonImages}"]`)) {
    image.setAttribute('src', relayed(image.getAttribute('src')));
  }
  // Without a description, screen readers would spell out the address.
  for (const image of body.querySelectorAll('img:not([alt])')) {
    if (image.getAttribute('width') === '1') {
      image.alt = '';
      continue;
    }
    image.alt = 'Image without a description';
    image.onerror = () => { image.alt = 'This image could not be loaded'; };
  }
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
  dialog.querySelector('[aria-invalid]')?.removeAttribute('aria-invalid');
  setMenu(false);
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
    const input = form.querySelector('[required]');
    error.textContent = '';
    input?.removeAttribute('aria-invalid');
    button.disabled = true;
    try {
      await action(Object.fromEntries(new FormData(form)));
      dialog.close();
    } catch (e) {
      error.textContent = e.message;
      input?.setAttribute('aria-invalid', 'true');
      input?.focus();
    } finally {
      button.disabled = false;
      if (document.activeElement === document.body) (dialog.open ? button : $('heading')).focus();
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

let doomed = [];
/** Asks before deleting what `target` shows: one feed or a whole folder. */
function askToDelete({ feed, folder }) {
  doomed = feeds.filter(f => (folder ? f.folder === folder : f.id === feed));
  if (!doomed.length) return;
  showDialog('delete-dialog');
  const several = doomed.length > 1;
  $('delete-title').textContent = folder ? 'Delete this folder?' : 'Delete this feed?';
  $('delete-text').textContent = folder
    ? `“${folder}” has ${doomed.length} ${several ? 'feeds' : 'feed'} in it. ${several ? 'They' : 'It'} and all items, starred ones too, will be gone for good.`
    : `“${doomed[0].title}” and all its items, starred ones too, will be gone for good.`;
  $('delete-names').hidden = !folder;
  $('delete-names').replaceChildren(...(folder ? doomed : []).map(f => el('li', {}, f.title)));
  $('delete-dialog').querySelector('.primary').textContent = several ? `Delete ${doomed.length} feeds` : 'Delete';
}

onSubmit('delete-dialog', async () => {
  await api('POST', 'feeds/delete', { ids: doomed.map(f => f.id) });
  await loadFeeds();
  await loadItems();
});

$('opml-file').onchange = event => run(async () => {
  const [file] = event.target.files;
  if (!file) return;
  const text = await file.text();
  event.target.value = '';
  if (/^\s*<!doctype netscape-bookmark/i.test(text)) await findBookmarkedFeeds(text);
  else await imported(await api('POST', 'opml', text));
});

async function imported({ added, existing }) {
  await loadFeeds();
  toast(`Imported ${plural(added, 'feed')}` + (existing ? `; ${existing} already there` : ''));
  if (added) refresh();
}

// ---- Bookmarks ------------------------------------------------------------

/** The websites in a file of bookmarks, which all browsers write alike. */
function parseBookmarks(html) {
  const sites = new Map();
  for (const link of new DOMParser().parseFromString(html, 'text/html').querySelectorAll('a[href]')) {
    const url = link.getAttribute('href');
    if (!/^https?:/i.test(url) || sites.has(url)) continue;
    // The name of a folder comes before the list of what is in it.
    let name = link.closest('dl')?.previousElementSibling;
    while (name?.localName === 'p') name = name.previousElementSibling;
    // The browser's own folders say nothing about what is inside.
    const folder = name?.localName === 'h3'
      && !name.hasAttribute('personal_toolbar_folder') && !name.hasAttribute('unfiled_bookmarks_folder');
    sites.set(url, { url, folder: folder ? name.textContent.trim() : null });
  }
  return [...sites.values()];
}

/** The search in progress; replaced or cleared to stop it. */
let search = null;

/** Asks every bookmarked website for its feed, and offers those found. */
async function findBookmarkedFeeds(text) {
  const sites = parseBookmarks(text);
  if (!sites.length) throw new Error('There are no websites in these bookmarks');
  showDialog('bookmarks-dialog');
  const mine = search = {};
  const known = new Set(feeds.map(f => f.url));
  let checked = 0;
  let already = 0;
  $('bookmarks').replaceChildren();
  $('bookmarks-done').textContent = '';
  $('bookmarks-progress').hidden = false;
  $('bookmarks-progress').max = sites.length;
  const found = () => $('bookmarks').children.length;
  const report = () => {
    $('bookmarks-progress').value = checked;
    $('bookmarks-status').textContent = `Looking for feeds: ${checked} of ${plural(sites.length, 'website')} checked, `
      + `${found()} found. You can already choose.`;
    updateBookmarks();
  };
  report();

  const queue = [...sites.entries()];
  const worker = async () => {
    while (search === mine && queue.length) {
      const [index, site] = queue.shift();
      try {
        const feed = await api('POST', 'feeds/find', { url: site.url });
        if (search !== mine) return;
        // Several bookmarks can lead to the same feed.
        if (known.has(feed.url)) already += feeds.some(f => f.url === feed.url);
        else {
          known.add(feed.url);
          offerFeed(index, { ...feed, folder: site.folder });
        }
      } catch (error) {
        if (error.status !== 422) throw error; // otherwise it just has no feed
      }
      if (search !== mine) return;
      checked++;
      report();
    }
  };
  try {
    await Promise.all(Array.from({ length: 6 }, worker));
  } catch (error) {
    if (search !== mine) return;
    search = null;
    $('bookmarks-dialog').querySelector('.error').textContent = error.message;
  }
  if (search !== mine && search !== null || !$('bookmarks-dialog').open) return;
  $('bookmarks-progress').hidden = true;
  $('bookmarks-status').textContent = $('bookmarks-done').textContent =
    `${found() || 'No'} new feed${found() === 1 ? '' : 's'} found on ${plural(checked, 'website')}.`
    + (already ? ` You already follow ${already}.` : '')
    + (found() ? ' Choose which to follow.' : '');
}

/** Lists a feed in the order of the bookmarks, whichever answers first. */
function offerFeed(index, feed) {
  const box = el('input', { type: 'checkbox', onchange: updateBookmarks });
  const entry = el('li', {}, el('label', { className: 'check' }, box,
    el('span', {}, feed.title,
      el('small', {}, [new URL(feed.url).host, feed.folder].filter(Boolean).join(' · ')))));
  Object.assign(entry, { index, feed });
  $('bookmarks').insertBefore(entry, [...$('bookmarks').children].find(e => e.index > index) ?? null);
}

const bookmarkBoxes = () => [...$('bookmarks').querySelectorAll('input')];

function updateBookmarks() {
  const boxes = bookmarkBoxes();
  const chosen = boxes.filter(box => box.checked).length;
  $('bookmarks-all').hidden = !boxes.length;
  $('bookmarks-all').textContent = boxes.length && chosen === boxes.length ? 'Select none' : 'Select all';
  $('bookmarks-dialog').querySelector('.primary').textContent = chosen ? `Subscribe to ${chosen}` : 'Subscribe';
}

$('bookmarks-all').onclick = () => {
  const boxes = bookmarkBoxes();
  const all = boxes.some(box => !box.checked);
  for (const box of boxes) box.checked = all;
  updateBookmarks();
};
$('bookmarks-dialog').addEventListener('close', () => { search = null; });

onSubmit('bookmarks-dialog', async () => {
  const chosen = [...$('bookmarks').children].filter(e => e.querySelector('input').checked).map(e => e.feed);
  if (!chosen.length) throw new Error('Choose at least one feed');
  await imported(await api('POST', 'feeds/import', chosen));
});

// ---- Wiring ---------------------------------------------------------------

$('subscribe').onclick = () => showDialog('subscribe-dialog');
$('help').onclick = () => showDialog('help-dialog');
$('import').onclick = () => $('opml-file').click();
$('edit-feed').onclick = editFeed;
$('delete-feed').onclick = () => askToDelete(view);
$('mark-all').onclick = markAll;
$('refresh').onclick = refresh;

// On narrow windows the sidebar is a menu on top of everything else.
const menuOpen = () => document.body.classList.contains('menu');
function setMenu(open) {
  document.body.classList.toggle('menu', open);
  $('menu').setAttribute('aria-expanded', open);
  document.querySelector('main').inert = open;
}
function closeMenu() {
  setMenu(false);
  $('menu').focus();
}
$('menu').onclick = () => {
  setMenu(true);
  $('close-menu').focus();
};
$('close-menu').onclick = closeMenu;
$('scrim').onclick = closeMenu;
matchMedia('(max-width: 760px)').onchange = event => { if (!event.matches) setMenu(false); };
$('skip').onclick = event => {
  event.preventDefault();
  $('items').focus();
};
for (const button of document.querySelectorAll('[data-close]')) {
  button.onclick = () => button.closest('dialog').close();
}
for (const dialog of document.querySelectorAll('dialog')) {
  // What opened it may be in the menu, which has closed since.
  dialog.addEventListener('close', () => {
    if (document.activeElement === document.body) $('heading').focus();
  });
}

// People may share this browser, so remember it per page.
const showKey = 'show:' + location.pathname;
$('show').value = localStorage.getItem(showKey) === 'all' ? 'all' : 'unread';
$('show').onchange = () => {
  localStorage.setItem(showKey, $('show').value);
  // Leave it for the shortcuts, but not when going through it with the keyboard.
  if (!$('show').matches(':focus-visible')) $('show').blur();
  run(loadItems);
};

// Kept on the server, so that it is the same on all of a person's devices.
const root = document.documentElement;
$('theme').value = root.dataset.theme;
$('theme').onchange = () => run(async () => {
  const before = root.dataset.theme;
  root.dataset.theme = $('theme').value;
  try {
    await api('PATCH', 'settings', { theme: $('theme').value });
  } catch (error) {
    root.dataset.theme = $('theme').value = before;
    throw error;
  }
});

// Browsers that can install this page as an app say so with this event.
let installer;
window.addEventListener('beforeinstallprompt', event => {
  event.preventDefault();
  installer = event;
  $('install').hidden = false;
});
window.addEventListener('appinstalled', () => { $('install').hidden = true; });
$('install').onclick = () => {
  // It can only be used once; the browser sends another if it is turned down.
  $('install').hidden = true;
  installer.prompt();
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

// Single keys get in the way of speech input, so they can be turned off.
const shortcutsKey = 'shortcuts';
$('shortcuts').checked = localStorage.getItem(shortcutsKey) !== 'off';
$('shortcuts').onchange = () => localStorage.setItem(shortcutsKey, $('shortcuts').checked ? 'on' : 'off');

let pendingG = false;
document.addEventListener('keydown', event => {
  if (event.ctrlKey || event.metaKey || event.altKey || document.querySelector('dialog[open]')) return;
  if (event.target.closest('input, select, textarea')) {
    if (event.key === 'Escape') event.target.blur();
    return;
  }
  if (event.key === 'Escape') {
    if (menuOpen()) closeMenu();
    else toast('');
    return;
  }
  if (menuOpen() || !$('shortcuts').checked) return;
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
