'use strict';

// In the desktop and Android app, offer the way back to its setup page. The app
// intercepts this address; see app/src/lib.rs.
if (navigator.userAgent.includes('RustReadApp')) {
  const link = document.createElement('a');
  link.href = 'https://rustread.invalid/setup';
  link.textContent = 'Server';
  link.className = 'app-server';
  (document.querySelector('#sidebar footer') ?? document.body).append(link);
  // The app has nowhere to download to, so it passes this on to the browser.
  document.querySelector('a[download]')?.removeAttribute('download');

  // New windows work differently, or not at all, from system to system. Plain
  // navigation always reaches the app, which opens other sites in the browser.
  window.open = url => { location.href = url; };
  document.addEventListener('click', event => {
    const target = event.target.closest?.('a[target=_blank]');
    if (!target) return;
    event.preventDefault();
    location.href = target.href;
  });
}
