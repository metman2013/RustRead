// Checks every screen against WCAG 2.2 A and AA with axe, in light and dark and
// on wide and narrow windows, and uses the reader with the keyboard alone.
//
// Needs `cargo build` and Chrome, or another Chromium named in CHROMIUM.

import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import axe from 'axe-core';
import { chromium } from 'playwright-core';

const root = new URL('../..', import.meta.url).pathname;
let failures = 0;
function check(what, ok, details = '') {
  if (!ok) failures++;
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}${ok || !details ? '' : `\n     ${details}`}`);
}

// ---- A website with a feed, and the app's setup page ------------------------

const posts = Array.from({ length: 60 }, (_, n) => `<item><title>Post ${n}</title><guid>${n}</guid>
  <link>/p/${n}</link><pubDate>Mon, 01 Jan 2024 00:${String(59 - n % 60).padStart(2, '0')}:00 GMT</pubDate>
  <description><![CDATA[<h1>Part ${n}</h1><p>Some text with <a href="/x">a link</a>.</p>
  <img src="/pic.png"><blockquote>Quoted</blockquote><pre>code</pre>]]></description></item>`).join('');
const site = createServer((request, response) => {
  const name = request.url.slice(1);
  if (name.startsWith('feed')) {
    response.setHeader('Content-Type', 'application/rss+xml');
    const title = name === 'feed1' ? 'Blog' : 'A blog with quite a long name that does not fit';
    response.end(`<rss version="2.0"><channel><title>${title}</title><link>/</link><description/>${posts}</channel></rss>`);
  } else if (['index.html', 'setup.css', 'setup.js', 'icon.svg'].includes(name)) {
    const types = { html: 'text/html', css: 'text/css', js: 'text/javascript', svg: 'image/svg+xml' };
    response.setHeader('Content-Type', types[name.split('.')[1]]);
    response.end(readFileSync(join(root, 'app/ui', name)));
  } else {
    response.statusCode = 404;
    response.end();
  }
});
await new Promise(resolve => site.listen(0, '127.0.0.1', resolve));
const siteUrl = `http://127.0.0.1:${site.address().port}`;

// What browsers export, with folders, a feed that is followed already and some
// websites without any.
const bookmarks = {
  name: 'bookmarks.html', mimeType: 'text/html', buffer: Buffer.from(`<!DOCTYPE NETSCAPE-Bookmark-file-1>
<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
<TITLE>Bookmarks</TITLE><H1>Bookmarks</H1>
<DL><p>
  <DT><H3 PERSONAL_TOOLBAR_FOLDER="true">Bookmarks bar</H3>
  <DL><p>
    <DT><A HREF="${siteUrl}/feed3">On the bar</A>
    <DT><H3>Reading &amp; more</H3>
    <DL><p>
      <DT><A HREF="${siteUrl}/feed4" ICON="data:image/png;base64,AAAA">In a folder</A>
      <DT><A HREF="${siteUrl}/nothing">Without a feed</A>
      <DT><A HREF="${siteUrl}/feed1">Followed already</A>
    </DL><p>
    <DT><A HREF="javascript:alert(1)">A bookmarklet</A>
  </DL><p>
</DL><p>`),
};

// ---- RustRead ---------------------------------------------------------------

const folder = mkdtempSync(join(tmpdir(), 'rustread-'));
const port = 7900 + Math.floor(Math.random() * 90);
const url = `http://127.0.0.1:${port}`;
const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/proxy|^RUSTREAD_/i.test(key)));
const server = spawn(join(root, 'target/debug/rustread'),
  ['--no-open', '--port', port, '--refresh', '0', '--db', join(folder, 'test.db')], { env, stdio: 'inherit' });

async function api(method, path, body) {
  const response = await fetch(url + path, {
    method, body: body && JSON.stringify(body),
    headers: { 'X-RustRead': '1', 'Content-Type': 'application/json' },
  });
  if (!response.ok) throw new Error(`${path}: ${await response.text()}`);
  return response.json();
}

for (let tries = 0; ; tries++) {
  try { await fetch(url); break; } catch (error) {
    if (tries > 50) throw error;
    await new Promise(resolve => setTimeout(resolve, 100));
  }
}

const browser = await chromium.launch(process.env.CHROMIUM
  ? { executablePath: process.env.CHROMIUM } : { channel: 'chrome' });

const sizes = { wide: { width: 1200, height: 800 }, medium: { width: 800, height: 600 }, narrow: { width: 320, height: 640 } };

/** Runs `scan(name)` wherever `visit` calls it, for each colour scheme and size. */
async function everywhere(visit) {
  for (const colorScheme of ['light', 'dark']) {
    for (const [size, viewport] of Object.entries(sizes)) {
      const context = await browser.newContext({ colorScheme, viewport, reducedMotion: 'reduce' });
      const page = await context.newPage();
      page.setDefaultTimeout(5000);
      const scan = async name => {
        await page.evaluate(axe.source);
        const { violations } = await page.evaluate(() => axe.run(document, {
          runOnly: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'],
        }));
        const sideways = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth);
        check(`${name} (${colorScheme}, ${size})`, !violations.length && !sideways, [
          ...violations.map(v => `${v.id}: ${v.help}: ${v.nodes.slice(0, 3).map(n => n.target).join(' | ')}`),
          ...(sideways ? ['scrolls sideways'] : []),
        ].join('\n     '));
      };
      try {
        await visit(page, scan, size);
      } catch (error) {
        check(`screens (${colorScheme}, ${size})`, false, error.message.split('\n')[0]);
      }
      await context.close();
    }
  }
}

/** The focused element, as its id, or its text. */
const focus = page => page.evaluate(() => {
  const node = document.activeElement;
  return node.id || node.innerText?.trim().split('\n')[0] || node.localName;
});

/** A keyboard check that fails, rather than ending everything, when stuck. */
async function step(what, test) {
  try {
    const problem = await test();
    check(what, !problem, problem);
  } catch (error) {
    check(what, false, error.message.split('\n')[0]);
  }
}
const same = (actual, wanted) => (actual === wanted ? '' : `${actual} instead of ${wanted}`);

try {
  await everywhere(async (page, scan) => {
    await page.goto(url);
    await scan('first start');
  });
  await api('POST', '/api/people', { name: 'Sam' });
  await api('POST', '/api/people', { name: 'Alex' });
  await api('POST', '/Sam/api/feeds', { url: `${siteUrl}/feed1` });
  await api('POST', '/Sam/api/feeds', { url: `${siteUrl}/feed2`, folder: 'Things' });

  await everywhere(async (page, scan, size) => {
    await page.goto(url);
    await scan('people');
    await page.click('#add');
    await scan('add a person');
    await page.keyboard.press('Escape');
    await page.click('#remove');
    await scan('removing people');
    await page.click('text=Alex');
    await scan('remove a person');

    await page.goto(`${url}/Alex/`);
    await page.waitForSelector('.empty');
    await scan('no feeds');

    await page.goto(`${url}/Sam/`);
    await page.selectOption('#show', 'all');
    await page.waitForSelector('.item');
    await scan('items');
    await page.click('.item:nth-child(2) .summary');
    await page.waitForSelector('article .content');
    await scan('open item');
    if (size === 'narrow') await page.click('#menu');
    await scan('subscriptions');
    // The opposite of the device, with everything still readable.
    const dark = await page.evaluate(() => matchMedia('(prefers-color-scheme: dark)').matches);
    await page.selectOption('#theme', dark ? 'light' : 'dark');
    await scan('other theme');
    await page.selectOption('#theme', 'auto');
    await page.click('#subscribe');
    await scan('subscribe');
    await page.keyboard.press('Escape');
    await page.setInputFiles('#opml-file', bookmarks);
    await page.waitForSelector('#bookmarks-progress', { state: 'hidden' });
    await page.check('#bookmarks li:first-child input');
    await scan('bookmarks');
    await page.keyboard.press('Escape');
    if (size === 'narrow') await page.click('#menu');
    await page.click('#help');
    await scan('shortcuts');
    await page.keyboard.press('Escape');
    if (size === 'narrow') await page.click('#menu');
    await page.click('#nav button[title="Blog"]');
    await page.click('#edit-feed');
    await scan('edit');
    await page.keyboard.press('Escape');
    await page.click('#delete-feed');
    await scan('delete');
    await page.keyboard.press('Escape');
  });

  await everywhere(async (page, scan) => {
    await page.addInitScript(() => {
      window.__TAURI__ = { core: { invoke: async command => {
        if (command === 'settings') return { mode: null, server: '' };
        throw 'no server was found there';
      } } };
    });
    await page.goto(`${siteUrl}/index.html`);
    await page.waitForSelector('#connect');
    await scan('app setup');
    await page.fill('#server', 'nowhere.example');
    await page.keyboard.press('Enter');
    await page.waitForSelector('#error:has-text("no server")');
    await scan('app setup, failed');
    await step('app setup returns to the address after a failure', async () => same(await focus(page), 'server'));
  });

  const page = await browser.newPage({ viewport: sizes.wide });
  page.setDefaultTimeout(3000);
  await page.goto(`${url}/Sam/`);
  await page.selectOption('#show', 'all');
  await page.waitForSelector('.item');
  const key = name => page.keyboard.press(name);

  await step('the first Tab offers to skip to the items', async () => {
    await page.reload();
    await page.waitForSelector('.item');
    await key('Tab');
    const wrong = same(await focus(page), 'skip');
    if (wrong) return wrong;
    await key('Enter');
    return same(await focus(page), 'items');
  });
  await step('items open with Tab and Enter', async () => {
    await key('Tab'); // the star
    await key('Tab');
    await key('Enter');
    await page.waitForSelector('.item:first-child article .content');
    const open = await page.getAttribute('.item:first-child .open', 'aria-expanded');
    return same(open, 'true') || same(await page.evaluate(() => document.activeElement.localName), 'article');
  });
  await step('j moves on to the next item, o closes it and keeps the focus', async () => {
    await key('j');
    await page.waitForSelector('.item:nth-child(2) article .content');
    await page.waitForFunction(() => document.activeElement.localName === 'article');
    await key('o');
    await page.waitForSelector('article', { state: 'detached' });
    return same(await page.evaluate(() => document.activeElement.closest('.item:nth-child(2) .open') !== null), true);
  });
  await step('loading more keeps the place in the list', async () => {
    const before = await page.locator('.item').count();
    await page.focus('.more');
    await key('Enter');
    await page.waitForFunction(n => document.querySelectorAll('.item').length > n, before);
    return same(await page.evaluate(n =>
      [...document.querySelectorAll('.item')].indexOf(document.activeElement.closest('.item')) >= n - 1, before), true);
  });
  await step('choosing a feed keeps the focus on it', async () => {
    await page.focus('#nav button[title="Blog"]');
    await key('Enter');
    await page.waitForFunction(() => document.querySelector('#heading').textContent === 'Blog');
    return same((await focus(page)).startsWith('Blog'), true);
  });
  await step('the number of items is announced', async () => {
    await page.fill('#search', 'Post 12');
    await page.waitForFunction(() => /\d+ items?/.test(document.querySelector('#status')?.textContent));
  });
  await step('a failure stays until dismissed', async () => {
    await page.route('**/api/refresh', route => route.abort());
    await page.click('#refresh');
    await page.waitForSelector('#toast:has-text("not running")');
    await page.clock.install();
    await page.clock.runFor(60_000);
    if (!await page.isVisible('#toast')) return 'it disappeared';
    await key('Escape');
    return same(await page.isVisible('#toast'), false);
  });
  await step('single-key shortcuts can be turned off', async () => {
    await page.click('#help');
    await page.uncheck('#shortcuts');
    await key('Escape');
    await page.focus('#refresh');
    await key('?');
    return same(await page.isVisible('#help-dialog'), false);
  });

  await step('chosen bookmarks are followed, in their folder', async () => {
    await page.reload();
    await page.waitForSelector('#nav button');
    await page.setInputFiles('#opml-file', bookmarks);
    await page.waitForSelector('#bookmarks-progress', { state: 'hidden' });
    const wrong = same(await page.textContent('#bookmarks-done'),
      '2 new feeds found on 4 websites. You already follow 1. Choose which to follow.');
    if (wrong) return wrong;
    await page.click('#bookmarks-dialog .primary');
    await page.waitForSelector('#bookmarks-dialog .error:has-text("at least one")');
    await page.check('#bookmarks li:has-text("Reading & more") input');
    await page.click('text=Subscribe to 1');
    await page.waitForSelector('#nav li:has(> div > button[title="Reading & more"]) li');
    const { feeds } = await api('GET', '/Sam/api/feeds');
    return same(feeds.map(f => f.url.split('/').pop()).sort().join(), 'feed1,feed2,feed4');
  });
  await step('closing stops the search for feeds', async () => {
    let asked = 0;
    await page.route('**/feeds/find', async route => {
      asked++;
      await new Promise(resolve => setTimeout(resolve, 200));
      await route.fulfill({ status: 422, json: { error: 'no feed' } });
    });
    const links = Array.from({ length: 40 }, (_, n) => `<DT><A HREF="${siteUrl}/${n}">x</A>`).join('');
    const buffer = Buffer.from(`<!DOCTYPE NETSCAPE-Bookmark-file-1><DL><p>${links}</DL>`);
    await page.setInputFiles('#opml-file', { ...bookmarks, buffer });
    await page.waitForSelector('#bookmarks-dialog[open]');
    await key('Escape');
    await new Promise(resolve => setTimeout(resolve, 700));
    await page.unroute('**/feeds/find');
    return asked <= 6 ? '' : `${asked} were still asked`;
  });
  await step('the theme is remembered', async () => {
    await page.emulateMedia({ colorScheme: 'dark' });
    const saved = page.waitForResponse('**/api/settings');
    await page.selectOption('#theme', 'light');
    await saved;
    await page.reload();
    await page.waitForSelector('#nav button');
    const background = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
    return same(await page.inputValue('#theme'), 'light') || same(background, 'rgb(255, 255, 255)');
  });

  await page.setViewportSize(sizes.narrow);
  await step('the narrow menu holds the focus and gives it back', async () => {
    await page.focus('#menu');
    await key('Enter');
    await page.waitForFunction(() => document.activeElement.closest('#sidebar'));
    for (let i = 0; i < 30; i++) {
      await key('Tab');
      if (await page.evaluate(() => document.activeElement.closest('main') !== null)) return 'Tab reached the page behind it';
    }
    await key('Escape');
    return same(await focus(page), 'menu');
  });
} finally {
  await browser.close();
  server.kill();
  site.close();
  rmSync(folder, { recursive: true, force: true });
}
console.log(failures ? `\n${failures} failed` : '\nAll accessible');
process.exitCode = failures ? 1 : 0;
