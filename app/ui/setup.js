'use strict';

const { invoke } = window.__TAURI__.core;
const $ = id => document.getElementById(id);

function choose(error = '') {
  $('error').textContent = error;
  $('status').hidden = true;
  $('choices').hidden = false;
}

/** Runs a command that ends in leaving this page, or explains why it did not. */
async function open(command, args) {
  $('status').hidden = false;
  $('choices').hidden = true;
  $('server').removeAttribute('aria-invalid');
  try {
    await invoke(command, args);
  } catch (error) {
    choose(`Sorry, ${error}.`);
    if (command === 'connect') {
      $('server').setAttribute('aria-invalid', 'true');
      $('server').focus();
    } else $('here').focus();
  }
}

$('connect').addEventListener('submit', event => {
  event.preventDefault();
  open('connect', { server: $('server').value });
});
$('here').onclick = () => open('run_here');

(async () => {
  const { mode, server } = await invoke('settings');
  $('server').value = server;
  // Arriving through the "Server" link means wanting to change something.
  if (location.hash === '#choose') choose();
  else if (mode === 'device') open('run_here');
  else if (server) open('connect', { server });
  else choose();
})();
