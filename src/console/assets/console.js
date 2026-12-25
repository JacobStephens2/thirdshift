import { activity, loadLook, motionAllowed, showFolder } from './look.js';
import './folds.js';
import { watchCommands } from './changes.js';
import { initSpanTree } from './spans.js';
import { initStages } from './stages.js';
import { initStarts } from './start.js';
let spanTree;

// Elapsed Pass ages keep advancing even when no Command or file changes.
function agePassStarts() {
  for (const element of document.querySelectorAll('[data-pass-fired-at]')) {
    const seconds = Math.max(0, Math.floor((Date.now() - Date.parse(element.dataset.passFiredAt)) / 1000));
    if (!Number.isFinite(seconds)) continue;
    element.textContent = seconds < 60 ? `${seconds} sec`
      : seconds < 3600 ? `${Math.floor(seconds / 60)} min`
      : `${Math.floor(seconds / 3600)} hr ${Math.floor(seconds % 3600 / 60)} min`;
  }
}
// Inbox refreshes can introduce the first observed Pass after page load.
if (document.getElementById('inbox') || document.querySelector('[data-pass-fired-at]')) {
  agePassStarts();
  setInterval(agePassStarts, 1000);
}

// Browser preferences are conveniences; malformed or unavailable storage hides nothing.
function stored(key, fallback) {
  try { return JSON.parse(localStorage.getItem(key)) ?? fallback; } catch { return fallback; }
}
function remember(key, value) {
  try { localStorage.setItem(key, JSON.stringify(value)); } catch { /* storage is optional */ }
}
const visitKey = "thirdshift:console:last-look";
const visit = stored(visitKey, Date.now());
const lastLook = typeof visit === "number" && Number.isFinite(visit) && visit >= 0 && visit <= Date.now() ? visit : Date.now();
function markNew() {
  for (const row of document.querySelectorAll("#inbox .command")) {
    row.querySelector(":scope > .row-head > .new").hidden = Number(row.dataset.startedMs) <= lastLook;
  }
}
markNew();
remember(visitKey, Date.now());
window.addEventListener("pagehide", () => remember(visitKey, Date.now()));
// Folding a group keeps a selected row inside it, to regain focus when reopened
// from its heading. The toggle event is queued, so focus may have moved on by
// the time it arrives; leave focus where it is unless it is on that heading or nowhere.
document.addEventListener("toggle", event => {
  const section = event.target;
  if (!section.matches("details[data-group]")) return;
  const active = document.activeElement;
  const focusOnHeadingOrNowhere = !active || active === document.body || active === section.querySelector(":scope > summary");
  if (section.open && focusOnHeadingOrNowhere && selected && section.contains(selected)) selected.focus({ preventScroll: true });
}, true);
document.addEventListener("focusin", event => {
  const row = event.target.closest(".command");
  if (row) select(row, { scroll: false });
  else if (event.target.matches('#inbox > .group > summary, .review-group > details > summary')) select(event.target, { scroll: false });
});
document.addEventListener("click", event => {
  if (!event.target.closest('a, button, input, select, textarea')) {
    event.target.closest(".command")?.focus({ preventScroll: true });
  }
});

function logLengths(row) {
  return row.dataset.logGrowth.split(":").map(Number);
}
function growth() {
  return new Map([...document.querySelectorAll(".command")].map(row => [row.id, logLengths(row)]));
}

function refreshedTarget(id, wasSummary, reviewGroupId) {
  const node = id ? document.getElementById(id) : null;
  const reviewGroup = reviewGroupId ? document.getElementById(reviewGroupId) : null;
  if (node && !node.matches('.review-group') && (!reviewGroup || reviewGroup.contains(node))) {
    return wasSummary ? node.querySelector(':scope > summary') : node;
  }
  const group = reviewGroup ?? node;
  return group?.matches('.review-group') ? group.querySelector(':scope > details > summary') : group;
}

function morph(html) {
  const next = new DOMParser().parseFromString(html, "text/html");
  const current = document.getElementById("inbox");
  const replacement = next.getElementById("inbox");
  if (!replacement) throw new Error("Missing Inbox");
  const active = document.activeElement;
  const focused = active?.id || active?.closest("details")?.id;
  const wasSummary = active?.matches("summary");
  const focusedReview = active?.closest('.review-group')?.id;
  const position = [scrollX, scrollY];
  const selection = selected?.id || selected?.closest('details')?.id;
  const selectedSummary = selected?.matches('summary');
  const selectedReview = selected?.closest('.review-group')?.id;
  const previousGrowth = growth();
  const filters = new Map([...current.querySelectorAll('[data-inbox-filter] select')]
    .map(input => [input.name, input.value]));
  Idiomorph.morph(current, replacement, {
    callbacks: {
      beforeNodeMorphed(node) {
        // Copy feedback belongs to this browser, not the refreshed server row.
        return !node.matches?.('[data-copy-status]');
      },
      beforeAttributeUpdated(name, node) {
        if (name === "open" && node.matches("details")) return false;
      }
    }
  });
  for (const [key, { message }] of copyConfirmations) {
    if (typeof key !== 'string') continue;
    const status = document.getElementById(key);
    if (status && status.textContent !== message) status.replaceChildren(message);
  }
  hideOptimisticallyDismissedRows();
  // A live refresh must keep choices the person has not submitted yet.
  for (const input of current.querySelectorAll('[data-inbox-filter] select')) {
    const value = filters.get(input.name);
    if ([...input.options].some(option => option.value === value)) input.value = value;
  }
  updateStarts(next);
  refreshedTarget(focused, wasSummary, focusedReview)?.focus({ preventScroll: true });
  // Focus cannot enter a folded section. Keep the logical row selected so
  // it remains selected, and regains focus, when that section is reopened.
  select(refreshedTarget(selection, selectedSummary, selectedReview), { scroll: false });
  window.scrollTo(...position);
  document.title = next.title;
  document.querySelector('link[rel="icon"]').href = next.querySelector('link[rel="icon"]').getAttribute("href");
  markNew();
  showDismissal();
  activity();
  loadLook();
  for (const row of document.querySelectorAll('.command[data-logging="true"]')) {
    const previous = previousGrowth.get(row.id) ?? [0, 0];
    const increased = logLengths(row).some((size, index) => size > previous[index]);
    if (increased && row.dataset.live === 'true' && motionAllowed()) {
      row.querySelector(":scope > .row-head > .heartbeat")?.animate([
        { transform: "scale(1)", opacity: 0.4 },
        { transform: "scale(1.8)", opacity: 1, offset: 0.3 },
        { transform: "scale(1)", opacity: 0.4 }
      ], { duration: 900 });
      row.querySelector(':scope > .now')?.animate([
        { outline: '2px solid var(--working)' }, { outline: '2px solid transparent' }
      ], { duration: 900 });
    }
  }
}

const timePage = document.querySelector('main[data-time-page]');
const stages = initStages(timePage, refresh);
function morphTimePage(html) {
  const next = new DOMParser().parseFromString(html, 'text/html');
  const replacement = next.querySelector('main[data-time-page]');
  if (!replacement) throw new Error('Missing time page');
  if (stages && !stages.accepts(replacement)) return;
  const selection = selected?.dataset.command;
  const focused = timePage.contains(document.activeElement);
  const position = [scrollX, scrollY];
  const hours = timePage.querySelector('[name="hours"]')?.value;
  const reading = stages?.capture();
  Idiomorph.morph(timePage, replacement);
  // A push refreshes the rows while the person may still be editing this form.
  if (hours !== undefined) timePage.querySelector('[name="hours"]').value = hours;
  if (selection) {
    const row = [...timePage.querySelectorAll('.command')].find(row => row.dataset.command === selection);
    select(row, { scroll: false });
    if (focused && !stages) row?.focus({ preventScroll: true });
  }
  if (reading) stages.restore(reading);
  window.scrollTo(...position);
  activity();
  loadLook();
}

let refreshRequests = 0;
let inboxResponseFloor = 0;
async function refresh() {
  if (observesCommands) {
    if (timePage?.matches('[data-span-page]')) {
      const response = await fetch(location.href, { cache: 'no-store' });
      if (!response.ok) throw new Error('Span tree unavailable');
      const html = await response.text();
      if (spanTree) spanTree.update(new DOMParser().parseFromString(html, 'text/html'));
      else {
        morphTimePage(html);
        spanTree = initializeSpanTree();
      }
      activity();
      loadLook();
    } else {
      const request = ++refreshRequests;
      const url = stages?.url() ?? location.href;
      const response = await fetch(url, { cache: "no-store" });
      if (!response.ok) throw new Error("Inbox unavailable");
      const html = await response.text();
      if (timePage) morphTimePage(html);
      else {
        if (request <= inboxResponseFloor) return;
        inboxResponseFloor = request;
        morph(html);
        // A folder opened while this answer was on its way outranks it.
        if (url !== location.href) showFolder(urlFolder()?.dataset.group);
      }
    }
  }
  await refreshPeek();
}
let stopWatching;
function startUpdates() {
  stopWatching ??= watchCommands(refresh);
}
const observesCommands = document.getElementById('inbox') || timePage;
if (observesCommands) startUpdates();
const updateStarts = initStarts(() => observesCommands ? refresh() : Promise.resolve());
const startPage = document.querySelector('[data-watch-start]');
if (startPage) {
  // Fleet scopes can change without a local notice. Refresh Start work without reading Fleet Inbox records.
  watchCommands(async () => {
    const response = await fetch(location.href, { cache: 'no-store' });
    if (response.redirected || (!response.ok && response.status !== 403)) throw new Error('Start work unavailable');
    updateStarts(new DOMParser().parseFromString(await response.text(), 'text/html'));
  }, { fleet: false, interval: Number(startPage.dataset.watchStart) });
}

function stopPeekUpdates() {
  if (observesCommands) return;
  stopWatching?.();
  stopWatching = undefined;
}

const peek = document.querySelector('#peek');
const content = document.querySelector('#peek-content');
const help = document.querySelector('#keys');
const jumps = document.querySelector('#jumps');
let selected = null;
let peekUrl = null;
let pendingPeek = null;
// Inbox rows and details can be replaced while a dismissal request is in flight.
const dismissals = new Map();
function dismissalKey(form) {
  return JSON.stringify([form.elements.machine?.value ?? '', form.elements.command.value]);
}

function showDismissal() {
  for (const form of document.querySelectorAll('form[data-dismiss]')) {
    const state = dismissals.get(dismissalKey(form));
    form.querySelector('button').disabled = state?.pending ?? false;
    form.querySelector('[role="status"]').textContent = state && (state.pending || state.action === form.action)
      ? state.message : '';
  }
}

function snapshotRow(row) {
  return {
    row,
    parent: row.parentElement,
    nextSibling: row.nextSibling,
    nextId: row.nextElementSibling?.id || null,
    groupId: row.closest('details')?.id || null,
    hadSelection: false
  };
}

// A refresh landing while a Dismiss is in flight must not bring its row back.
// Keep the server-rendered row it inserts, so a later restore shows that row.
function hideOptimisticallyDismissedRows() {
  for (const form of document.querySelectorAll('#inbox form[data-dismiss]')) {
    const state = dismissals.get(dismissalKey(form));
    if (!state?.optimistic || !state.pending || state.action !== form.action) continue;
    const fresh = form.closest('.command');
    if (!fresh || fresh.closest('.review-members')) continue;
    const hadSelection = state.optimistic.hadSelection;
    state.optimistic = snapshotRow(fresh);
    state.optimistic.hadSelection = hadSelection;
    fresh.remove();
  }
}

function restoreOptimisticallyDismissedRow(command) {
  const state = dismissals.get(command);
  const entry = state?.optimistic;
  if (!entry) return;
  const { row, parent, nextSibling, nextId, groupId } = entry;
  if (!row.isConnected && !document.getElementById(row.id)) {
    const target = parent?.isConnected ? parent
      : document.getElementById(groupId)?.querySelector(':scope > ul.commands, :scope > .commands');
    if (!target) return;
    const sibling = nextSibling?.parentElement === target ? nextSibling
      : nextId ? [...target.children].find(child => child.id === nextId) : null;
    if (sibling) target.insertBefore(row, sibling);
    else target.append(row);
  }
  const restored = refreshedTarget(row.id, false, null);
  if (entry.hadSelection && restored) {
    select(restored);
    restored.focus({ preventScroll: true });
  }
}

function removeDismissalNotice(command) {
  for (const form of document.querySelectorAll('#dismissal-notices form')) {
    if (dismissalKey(form) === command) form.parentElement.remove();
  }
}

function dismissalNotice(form, subject, owner) {
  const command = dismissalKey(form);
  removeDismissalNotice(command);
  const notices = document.querySelector('#dismissal-notices');
  const notice = document.createElement('div');
  notice.setAttribute('role', 'status');
  const undo = document.createElement('form');
  undo.method = 'post';
  undo.action = '/dismiss/undo';
  undo.dataset.dismiss = '';
  for (const name of ['command', 'csrf']) undo.append(form.elements[name].cloneNode(true));
  if (form.elements.machine) undo.append(form.elements.machine.cloneNode(true));
  const button = document.createElement('button');
  button.textContent = 'Undo';
  if (owner) button.setAttribute('aria-label', `Undo dismissal on ${owner}`);
  const status = document.createElement('span');
  status.setAttribute('role', 'status');
  undo.append(button, status);
  notices.append(notice);
  notice.append(`Dismissed ${subject}${owner ? ` · ${owner}` : ''} · `, undo);
  showDismissal();
  // Keep Undo reachable while someone is using it, saving it, or retrying it.
  function expire() {
    if (!notice.isConnected) return;
    if (notice.matches(':hover, :focus-within') || dismissals.has(command)) setTimeout(expire, 10000);
    else notice.remove();
  }
  setTimeout(expire, 10000);
}

function initializeSpanTree() { return initSpanTree({
  openDetails() {
    peekUrl = null;
    pendingPeek?.abort();
    pendingPeek = null;
  },
  openCommand: span => {
    peekUrl = null;
    togglePeek({ dataset: { command: span.command, peek: span.command_url } });
  }
}); }
spanTree = initializeSpanTree();
activity();

function select(element, { scroll = true } = {}) {
  selected?.classList.remove('is-selected');
  selected?.removeAttribute('aria-current');
  selected = element;
  selected?.classList.add('is-selected');
  if (selected?.matches('.command')) selected.setAttribute('aria-current', 'true');
  if (scroll) selected?.scrollIntoView({ block: 'nearest' });
}

function closePeek() {
  spanTree?.closeDetails();
  stopPeekUpdates();
  pendingPeek?.abort();
  pendingPeek = null;
  peekUrl = null;
  peek.hidden = true;
  document.body.classList.remove('peek-open');
}

async function togglePeek(row) {
  if (!row.dataset.command || !row.dataset.peek) return;
  if (peekUrl === row.dataset.peek) { closePeek(); return; }
  peekUrl = row.dataset.peek;
  content.textContent = 'Loading details…';
  peek.hidden = false;
  document.body.classList.add('peek-open');
  await loadPeek(row.dataset.peek);
}

function showPeek(row) {
  if (peekUrl !== row.dataset.peek) togglePeek(row);
}

// Overview combines the current groups; a folder filters to one section.
// Once opened, Details stays beside the selected row.
const mailbox = document.body.classList.contains('mailbox');
function currentFolder() {
  return document.querySelector('#inbox .folders a[aria-current="page"]');
}
// The folder this page's URL names, if it names one.
function urlFolder() {
  const section = new URLSearchParams(location.search).get('section');
  return [...document.querySelectorAll('#inbox .folders a[data-group]')]
    .find(link => new URL(link.href).searchParams.get('section') === section);
}
function openFolder(link, { push = true } = {}) {
  showFolder(link.dataset.group);
  if (push && link.href !== location.href) history.pushState(null, '', link.href);
  // A selected row that moved into this folder keeps its selection and focus.
  const visible = items();
  const kept = visible.includes(selected) && selected.matches('.command') ? selected : null;
  const row = kept ?? visible.find(item => item.matches('.command'));
  select(row ?? visible.find(item => item.matches('summary')) ?? null, { scroll: false });
  kept?.focus({ preventScroll: true });
  // Open Details move to the folder's row; closed ones stay closed.
  if (!row) closePeek();
  else if (!peek.hidden) showPeek(row);
}
if (mailbox) {
  const folder = currentFolder();
  if (folder && !new URLSearchParams(location.search).has('section')) history.replaceState(null, '', folder.href);
  addEventListener('popstate', () => {
    const link = urlFolder();
    // Only the server knows the default folder of a URL that names none.
    if (link) openFolder(link, { push: false });
    else location.reload();
  });
}

async function refreshPeek() {
  if (peekUrl && !pendingPeek) {
    await loadPeek(peekUrl);
  }
}

// The Command whose details the pane shows, as an absolute URL.
let shownCommand = null;

// A live refresh replaces the pane; keep each copy's status, its by-hand
// selection and each copy icon's tick.
function keepCopy() {
  const selection = getSelection();
  const copied = new Set([...content.querySelectorAll('[data-copy-text][data-copied]')].map(icon => icon.dataset.copyText));
  const kept = new Map([...content.querySelectorAll('.peek-cli')].map(line => {
    const code = line.querySelector('code');
    return [code.textContent, {
      status: line.querySelector('[role="status"]').textContent,
      selected: line.contains(selection.anchorNode) && selection.toString() === code.textContent
    }];
  }));
  return () => {
    content.querySelectorAll('.peek-cli').forEach(fresh => {
      const code = fresh.querySelector('code');
      const previous = kept.get(code.textContent);
      if (!previous) return;
      fresh.querySelector('[role="status"]').textContent = previous.status;
      if (previous.selected) selection.selectAllChildren(code);
    });
    for (const text of copied) copyIcons(text).forEach(markCopied);
  };
}

// Command details open folded; a refresh of the same Command keeps what was opened.
function keepFolds(sameCommand) {
  const open = sameCommand
    ? new Set([...content.querySelectorAll('details[data-fact][open]')].map(fold => fold.dataset.fact))
    : new Set();
  return () => {
    for (const fold of content.querySelectorAll('details[data-fact]')) if (open.has(fold.dataset.fact)) fold.open = true;
  };
}

async function loadPeek(url) {
  pendingPeek?.abort();
  const request = new AbortController();
  pendingPeek = request;
  let timedOut = false;
  const timeout = setTimeout(() => {
    timedOut = true;
    request.abort();
  }, 10000);
  try {
    const response = await fetch(url, { signal: request.signal, cache: 'no-store' });
    // Remote refusals use an escaped local template, including the missing
    // scope and the owning Console link. Keep that explanation in the pane.
    if (!response.ok && !response.headers.get('content-type')?.startsWith('text/html')) throw new Error('Details unavailable');
    const html = await response.text();
    if (request.signal.aborted) return;
    const command = new URL(url, location.href).href;
    const sameCommand = command === shownCommand;
    shownCommand = command;
    const restoreCopy = keepCopy();
    const restoreFolds = keepFolds(sameCommand);
    // The server's template escapes facts and the plain-text Command output.
    content.replaceChildren(document.createRange().createContextualFragment(html));
    const output = content.querySelector('.peek-output pre');
    if (output) output.scrollTop = output.scrollHeight;
    restoreCopy();
    restoreFolds();
    showDismissal();
    if (content.querySelector('[data-live="true"]')) startUpdates();
    else stopPeekUpdates();
  } catch (error) {
    if (pendingPeek === request && (timedOut || (!request.signal.aborted && error.name !== 'AbortError'))) {
      content.textContent = 'Details unavailable. Reload to try again.';
    }
  } finally {
    clearTimeout(timeout);
    if (pendingPeek === request) pendingPeek = null;
  }
}

function items() {
  return [...document.querySelectorAll('main .group > summary, .review-group > details > summary, main .command, main .log-row')]
    .filter(element => {
      for (let parent = element.parentElement; parent; parent = parent.parentElement) {
        if (parent.hidden || (parent.tagName === 'DETAILS' && !parent.open && element !== parent.firstElementChild)) return false;
      }
      // One-line Inbox rows keep their child rows for Details, undrawn.
      return element.getClientRects().length > 0;
    });
}

const sectionLetters = { overview: 'u', 'needs you': 'n', 'ready for review': 'r', landing: 'l', working: 'w', done: 'd', resolved: 'v' };
const targets = new Map();
for (const link of document.querySelectorAll('nav[aria-label="Pages"] a[data-jump]')) {
  targets.set(link.dataset.jump, { label: link.textContent.replace(/^\d+ /, ''), go: () => link.click() });
}
for (const link of document.querySelectorAll('#inbox .folders a[data-group]')) {
  const letter = sectionLetters[link.dataset.group];
  if (letter) targets.set(letter, {
    label: link.querySelector('span').textContent,
    go: () => {
      const current = document.querySelector(`#inbox .folders a[data-group="${CSS.escape(link.dataset.group)}"]`);
      if (current && !current.hidden) openFolder(current);
    }
  });
}
for (const [letter, target] of targets) {
  const button = document.createElement('button');
  button.type = 'button';
  button.textContent = `${letter} · ${target.label}`;
  button.addEventListener('click', () => { jumps.hidden = true; target.go(); });
  jumps.append(button);
}

function contextLink(link) {
  return link.textContent === link.href ? link.href : `${link.textContent} (${link.href})`;
}

// Copy the rendered facts, including child Commands, without fetching or exposing logs.
function commandContext(row) {
  const facts = row.cloneNode(true);
  // A reservation, a steward's question or its missed ticks: no Command backs the row.
  const generated = row.dataset.generated === 'true';
  const copyCommandButton = generated ? facts.querySelector(':scope > .peek-cli [data-copy-cli]') : null;
  copyCommandButton?.closest('.peek-cli').remove();
  for (const control of facts.querySelectorAll('button, form, [role="status"], .new, .heartbeat, .gist')) control.remove();
  for (const link of facts.querySelectorAll('a')) link.replaceWith(contextLink(link));
  for (const block of facts.querySelectorAll('p, li, ul, .row-head, .row-head > span, .pr-checks > span')) block.append('\n');
  const text = facts.textContent.split('\n').map(line => line.trim()).filter(Boolean).join('\n');
  const machine = row.dataset.machine || document.querySelector('header h1').textContent;
  if (generated) return [`Machine: ${machine}`, text, copyCommandButton?.dataset.copyCli].filter(Boolean).join('\n');
  const command = row.dataset.command.replaceAll("'", "'\\''");
  const remote = row.dataset.console ? ` --machine '${machine.replaceAll("'", "'\\''")}'` : '';
  return `Machine: ${machine}\nCommand: ${row.dataset.command}\n${text}\nthirdshift show '${command}' --json${remote}`;
}

function reviewGroupContext(group) {
  const link = group.querySelector('.review-heading h4 a');
  const title = group.querySelector('.review-heading .issue-title').textContent;
  const warnings = [...group.querySelectorAll('.review-warnings > span')].map(warning => warning.textContent);
  const heading = [contextLink(link), title, ...warnings].filter(Boolean).join('\n');
  const members = [...group.querySelectorAll('.review-members > .command')].map(commandContext);
  return [heading, ...members].join('\n\n');
}

function inboxContext(copy) {
  const section = copy.closest('.group').getAttribute('aria-label');
  const row = copy.closest('.command');
  const facts = row ? commandContext(row) : reviewGroupContext(copy.closest('.review-group'));
  return `thirdshift · ${section}\n${facts}`;
}

const copyConfirmations = new Map();

function showCopyConfirmation(status, message) {
  if (!status) return;
  const key = status.id || status;
  clearTimeout(copyConfirmations.get(key)?.timeout);
  status.replaceChildren(message);
  const timeout = setTimeout(() => {
    const current = document.getElementById(status.id) ?? status;
    if (current.textContent === message) current.replaceChildren();
    copyConfirmations.delete(key);
  }, 3000);
  copyConfirmations.set(key, { message, timeout });
}

const selectedCopyMessage = 'Selected; copy it with your keyboard.';

function showManualCopy(text, { title, label, rows }) {
  // Keep the text outside the live Inbox so an update cannot erase the selection.
  const dialog = document.getElementById('copy-context');
  const field = dialog.querySelector('textarea');
  const status = dialog.querySelector('[role="status"]');
  dialog.querySelector('h2').textContent = title;
  dialog.querySelector('label').textContent = label;
  field.rows = rows;
  field.value = text;
  status.textContent = '';
  dialog.showModal();
  field.focus();
  field.select();
  status.textContent = field.selectionStart === 0 && field.selectionEnd === text.length
    ? `Clipboard unavailable. ${selectedCopyMessage}`
    : 'Clipboard unavailable.';
}

document.addEventListener('click', async event => {
  const copy = event.target.closest('[data-copy-context], [data-copy-group-command]');
  if (!copy) return;
  const status = copy.parentElement.querySelector('[data-copy-status]');
  const text = copy.dataset.copyGroupCommand ?? inboxContext(copy);
  try {
    await navigator.clipboard.writeText(text);
    showCopyConfirmation(status, 'Copied.');
  } catch {
    showManualCopy(text, { title: 'Inbox information', label: 'Information to share with an agent', rows: 12 });
  }
});

document.addEventListener('click', async event => {
  const copy = event.target.closest('.peek-cli [data-copy-cli]');
  if (!copy) return;
  const line = copy.closest('.peek-cli');
  const status = line.querySelector('[role="status"]');
  const cli = copy.dataset.copyCli;
  try {
    await navigator.clipboard.writeText(cli);
    if (status.closest('#inbox')) showCopyConfirmation(status, 'CLI copied.');
    else status.textContent = 'CLI copied.';
  } catch {
    const code = line.querySelector('code');
    if (!code) {
      status.textContent = '';
      showManualCopy(cli, { title: 'Copy command', label: 'Command to copy', rows: 3 });
      return;
    }
    const selection = getSelection();
    selection.selectAllChildren(code);
    status.textContent = selection.toString() === cli ? selectedCopyMessage : 'Clipboard unavailable.';
  }
});
// The copy icons in the pane that copy this value; a path may show more than once.
function copyIcons(text) {
  return [...content.querySelectorAll('[data-copy-text]')].filter(icon => icon.dataset.copyText === text);
}
function markCopied(icon) {
  icon.dataset.copied = '';
  icon.setAttribute('aria-label', 'Copied');
}
// A copy icon copies its one value, such as a log path, and ticks every icon
// with that value when done. A live refresh may replace the pane while the copy
// is on its way, so the result lands on the same Command's fresh icons.
content.addEventListener('click', async event => {
  const copy = event.target.closest('[data-copy-text]');
  if (!copy) return;
  const text = copy.dataset.copyText;
  const command = shownCommand;
  const index = copyIcons(text).indexOf(copy);
  try {
    await navigator.clipboard.writeText(text);
    if (shownCommand === command) copyIcons(text).forEach(markCopied);
  } catch {
    const icon = copy.isConnected ? copy : shownCommand === command ? copyIcons(text)[index] : null;
    if (icon) getSelection().selectAllChildren(icon.previousElementSibling);
  }
});

document.addEventListener('submit', async event => {
  const form = event.target.closest('form[data-dismiss]');
  if (!form) return;
  event.preventDefault();
  const command = dismissalKey(form);
  if (dismissals.get(command)?.pending) return;
  const undo = new URL(form.action).pathname === '/dismiss/undo';
  const row = form.closest('.one-line .command');
  const subject = row?.querySelector(':scope > .row-head > .subject').textContent;
  const member = row?.closest('.review-members');
  const state = {
    action: form.action, pending: true,
    message: undo ? 'Taking back dismissal…' : 'Dismissing…'
  };
  dismissals.set(command, state);
  if (row && !member && !undo) {
    state.optimistic = snapshotRow(row);
    if (selected === row) {
      const visible = items().filter(item => item.matches('.command'));
      const next = visible[(visible.indexOf(row) + 1) % visible.length];
      state.optimistic.hadSelection = true;
      const nextRow = next !== row ? document.getElementById(next?.id) : null;
      select(nextRow);
      nextRow?.focus({ preventScroll: true });
    }
    row.remove();
  }
  showDismissal();
  let saved = false;
  try {
    const response = await fetch(form.action, {
      method: 'POST', body: new URLSearchParams(new FormData(form))
    });
    if (!response.ok) throw new Error(await response.text());
    saved = true;
    // A GET already in flight may have read the Inbox before the save.
    inboxResponseFloor = refreshRequests;
    // The owning Inbox can now show a newly uncovered Needs you kind.
    delete state.optimistic;
    if (row && !undo) dismissalNotice(form, subject, member ? row.dataset.machine : null);
    if (undo) removeDismissalNotice(command);
    pendingPeek?.abort();
    pendingPeek = null;
    await refresh();
    dismissals.delete(command);
  } catch (error) {
    state.message = saved
      ? `Dismissal saved. Could not refresh details: ${error.message}`
      : `Could not save the dismissal: ${error.message}`;
  } finally {
    state.pending = false;
    if (!saved) {
      restoreOptimisticallyDismissedRow(command);
      delete state.optimistic;
    }
    showDismissal();
  }
});
document.querySelector('[data-close-peek]').addEventListener('click', closePeek);
document.querySelector('[data-close-keys]').addEventListener('click', () => help.close());
document.querySelector('[data-open-keys]').addEventListener('click', () => help.showModal());
document.addEventListener('click', event => {
  const link = event.target.closest('.peek-link');
  const row = event.target.closest('main .command, main .log-row');
  const folder = event.target.closest('#inbox .folders a[data-group]');
  if (folder && event.button === 0 && !(event.metaKey || event.ctrlKey || event.shiftKey || event.altKey)) { event.preventDefault(); openFolder(folder); }
  else if (link) { event.preventDefault(); select(row); togglePeek(row); }
  else if (row && !event.target.closest('a, button, input, select, textarea')) {
    select(row);
    // One-line rows, in the Inbox, History and Security, open their Details.
    if (row.closest('.one-line')) showPeek(row);
  }
  else if (!event.target.closest('button') && event.target.closest('main .group > summary')) {
    const summary = event.target.closest('summary');
    if (summary.parentElement.open || !selected?.matches('.command') || !summary.parentElement.contains(selected)) select(summary);
  }
});

document.addEventListener('keydown', event => {
  if (document.querySelector('#copy-context[open]')) return;
  if (event.ctrlKey || event.metaKey || event.altKey || event.target.closest('input, select, textarea, [contenteditable="true"]')) return;
  if (event.target.matches('summary') && (!event.target.closest('.group') || event.target.closest('#inbox')) && ['Enter', ' '].includes(event.key)) return;
  if (event.key === 'Enter' && event.target.closest('a, button')) return;
  if (event.key === ' ' && event.target.closest('button')) return;
  if (document.querySelector('#themes[open], #sections-chooser[open], #start-confirm[open]')) return;
  if (event.key === 'T' && event.shiftKey) { event.preventDefault(); document.querySelector('[data-open-themes]')?.click(); return; }
  if (event.key === 'Escape') {
    event.preventDefault();
    if (help.open) help.close();
    else if (!jumps.hidden) jumps.hidden = true;
    else if (!peek.hidden) closePeek();
    else { select(null); spanTree?.clearSelection(); }
    return;
  }
  if (help.open) return;
  if (!jumps.hidden) {
    event.preventDefault();
    jumps.hidden = true;
    targets.get(event.key.toLowerCase())?.go();
    return;
  }
  const page = document.querySelector(`nav[aria-label="Pages"] a[data-key="${CSS.escape(event.key)}"]`);
  if (page) { event.preventDefault(); page.click(); return; }
  if (event.key === '?') { event.preventDefault(); help.showModal(); return; }
  if (event.key === 'g') { event.preventDefault(); jumps.hidden = false; return; }
  if (event.key === 'j' || event.key === 'k') {
    event.preventDefault();
    const visible = items();
    const index = visible.indexOf(selected);
    const next = index < 0 ? (event.key === 'j' ? 0 : visible.length - 1)
      : (index + (event.key === 'j' ? 1 : -1) + visible.length) % visible.length;
    select(visible[next] ?? null);
    if (selected?.closest('#inbox')) selected.focus({ preventScroll: true });
    if (!peek.hidden && selected?.matches('.one-line .command')) showPeek(selected);
  } else if (event.key === 'd' && !event.shiftKey && selected) {
    const form = selected.querySelector(':scope > .row-head form[data-dismiss]');
    if (!form || !selected.matches('.one-line .command')) return;
    event.preventDefault();
    form.requestSubmit();
  } else if (event.key === ' ' && selected) {
    event.preventDefault();
    if (selected.tagName === 'SUMMARY') selected.parentElement.open = !selected.parentElement.open;
    else togglePeek(selected);
  } else if (event.key === 'z' && selected) {
    event.preventDefault();
    const section = selected.closest('details.group');
    if (!section) return;
    section.open = false;
    select(section.querySelector('summary'));
  } else if (event.key === 'Enter' && selected) {
    event.preventDefault();
    if (selected.matches('#inbox > .group > summary')) selected.parentElement.open = !selected.parentElement.open;
    else {
      const row = selected.matches('.command, .log-row') ? selected : selected.parentElement.querySelector('.command, .log-row');
      if (row?.dataset.log) location.assign(row.dataset.log);
    }
  }
});
