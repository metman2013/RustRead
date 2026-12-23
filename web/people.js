'use strict';

// Choosing, adding and removing people; for people.html and name.html.

const $ = id => document.getElementById(id);

/** Sends a change, then shows the start page as it is now. */
async function change(form, method, path, body) {
  const error = form.querySelector('.error');
  const button = form.querySelector('.buttons button:last-child, .primary');
  const input = form.elements.name;
  error.textContent = '';
  input?.removeAttribute('aria-invalid');
  button.disabled = true;
  try {
    const response = await fetch('/api/people' + path, {
      method,
      headers: { 'X-RustRead': '1', 'Content-Type': 'application/json' },
      body: body && JSON.stringify(body),
    });
    const data = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(data.error || `Request failed (${response.status})`);
    location.replace('/');
  } catch (problem) {
    error.textContent = problem instanceof TypeError ? 'RustRead is not running' : problem.message;
    button.disabled = false;
    if (input) {
      input.setAttribute('aria-invalid', 'true');
      input.focus();
    } else button.focus();
  }
}

$('name-form').addEventListener('submit', event => {
  event.preventDefault();
  const form = event.target;
  change(form, 'POST', '', { name: form.elements.name.value });
});
$('alone')?.addEventListener('click', () => change($('name-form'), 'POST', '', { name: null }));

for (const button of document.querySelectorAll('[data-close]')) {
  button.addEventListener('click', () => button.closest('dialog').close());
}

$('add')?.addEventListener('click', () => $('add-dialog').showModal());

// While removing, choosing a person asks about them instead of opening their page.
const remove = $('remove');
if (remove) {
  const people = document.querySelectorAll('nav a');
  let removing = false;
  let name;
  remove.hidden = people.length < 2;
  remove.addEventListener('click', () => {
    removing = !removing;
    document.body.classList.toggle('removing', removing);
    $('question').textContent = removing ? 'Who should be removed?' : 'Who’s reading?';
    remove.textContent = removing ? 'Cancel' : 'Remove person';
    $('add').hidden = removing;
    for (const person of people) {
      if (removing) person.lastChild.before(Object.assign(document.createElement('span'),
        { className: 'unseen', textContent: 'Remove ' }));
      else person.querySelector('.unseen').remove();
    }
  });
  for (const person of people) {
    person.addEventListener('click', event => {
      if (!removing) return;
      event.preventDefault();
      name = person.lastChild.textContent;
      $('remove-dialog').querySelector('h2').textContent = `Remove ${name}?`;
      $('remove-dialog').querySelector('.error').textContent = '';
      $('remove-dialog').showModal();
    });
  }
  $('remove-dialog').querySelector('form').addEventListener('submit', event => {
    event.preventDefault();
    change(event.target, 'DELETE', '/' + name);
  });
}
