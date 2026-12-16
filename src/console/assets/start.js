// Page controls submit to the same scoped, CSRF-protected start API.
export function initStarts(refresh) {
  let area, dialog, result, accept;
  let pending;
  let sending = false;
  const buttons = () => document.querySelectorAll('[data-start-enable]');

  function updateRepositories(current, replacement) {
    const matches = (option, repository, machine) => option.value === repository && option.dataset.machine === machine;
    for (const choices of replacement.querySelectorAll('[data-start-form] select[name="repository"]')) {
      const select = current.querySelector(`#${choices.id}`);
      if (select.innerHTML === choices.innerHTML) continue;
      const selected = select.selectedOptions[0];
      const options = [...choices.options];
      const index = options.findIndex(option => matches(option, selected?.value, selected?.dataset.machine));
      select.replaceChildren(...options);
      if (index >= 0) select.selectedIndex = index;
      if (pending && select.form.dataset.startForm === (pending.request.command ?? '')
          && !options.some(option => matches(option, pending.request.repository, pending.machine))) {
        pending = undefined;
        dialog.close();
      }
    }
  }

  function update(next) {
    const current = document.querySelector('[data-live-start]');
    const replacement = next?.querySelector('[data-live-start]');
    // A scope change can introduce or remove the confirmation controls.
    // Otherwise keep the person's form edits and the submission result.
    const permission = node => {
      const controls = node?.querySelector('[data-start-area]');
      return controls ? `${controls.dataset.startRun}:${controls.dataset.startRelease}:${controls.dataset.startInbox}` : '';
    };
    if (current && replacement && !sending) {
      if (permission(current) !== permission(replacement)) {
        current.replaceChildren(...replacement.childNodes);
        pending = undefined;
      } else {
        updateRepositories(current, replacement);
      }
    }
    if (next) {
      const currentLink = document.querySelector('[data-start-link]');
      const nextLink = next.querySelector('[data-start-link]');
      if (currentLink && !nextLink) currentLink.remove();
      if (!currentLink && nextLink) document.querySelector('nav[aria-label="Pages"] a[href="/account"]').before(nextLink);
    }
    area = document.querySelector('[data-start-area]');
    dialog = document.getElementById('start-confirm');
    result = area?.querySelector('[data-start-result]');
    accept = dialog?.querySelector('[data-start-accept]');
    for (const button of buttons()) button.disabled = sending || !dialog;
  }
  update();

  // Feedback stays in view, beside no row: a live refresh can move or remove
  // the row that started it. It names what was started and where.
  function show(outcome, headline, { target, detail, link, close = true } = {}) {
    result.dataset.startOutcome = outcome;
    const parts = [Object.assign(document.createElement('strong'), { textContent: headline })];
    if (target) parts.push(' ', Object.assign(document.createElement('span'), { textContent: target }));
    if (detail) parts.push(' ', Object.assign(document.createElement('span'), { textContent: detail }));
    if (link) parts.push(' ', link);
    if (close) {
      const button = Object.assign(document.createElement('button'), { type: 'button', textContent: 'Close' });
      button.dataset.startClose = '';
      button.setAttribute('aria-label', 'Close start result');
      parts.push(' ', button);
    }
    result.replaceChildren(...parts);
  }

  function review(request, harness, machine = '', machineName = machine, body = JSON.stringify(request)) {
    if (sending) return;
    update();
    if (!dialog) return;
    const subject = `${request.repository}${request.issue ? ` issue ${request.issue}` : ''}${request.pull_request ? ` pull request ${request.pull_request}` : ''}`;
    const where = machineName ? ` on machine ${machineName}` : '';
    const target = `${request.command ?? 'ticket'} on ${subject}${where}.`;
    pending = { request, body, machine, target: target[0].toUpperCase() + target.slice(1) };
    const releaseMode = request.command === 'release' && !request.version ? (request.bump ? ` --${request.bump}` : ' automatic minor or patch Pass') : '';
    dialog.querySelector('[data-start-description]').textContent = `${request.command ?? 'ticket'}${request.version ? ` ${request.version}` : releaseMode} on ${subject}, ${harness ? `with Harness ${harness}` : 'using User config and CLI defaults'}${where}.`;
    // A server-supplied threshold may exceed JavaScript's exact integer range.
    const largeThreshold = Number.isInteger(request.behind) && !Number.isSafeInteger(request.behind);
    dialog.querySelector('[data-start-summary]').textContent = largeThreshold ? body : JSON.stringify(request, null, 2);
    dialog.showModal();
  }
  document.addEventListener('submit', event => {
    if (!event.target.matches('[data-start-form]')) return;
    event.preventDefault();
    const values = new FormData(event.target);
    const request = {};
    for (const field of ['command', 'repository', 'version', 'bump', 'issue', 'harness', 'model', 'effort']) {
      const value = values.get(field)?.trim();
      if (value) request[field] = value;
    }
    if (request.version && request.bump) {
      show('invalid', 'Version and Bump are mutually exclusive.');
      return;
    }
    for (const field of ['merge', 'base_fix', 'security_review', 'security_fix', 'security_close', 'with_experiment']) {
      if (values.get(field)) request[field] = values.get(field) === 'true';
    }
    if (values.get('parallel')) request.parallel = Number(values.get('parallel'));
    const mode = values.get('email');
    const address = values.get('email_address').trim();
    if (address && (!mode || mode === 'never')) {
      show('invalid', 'Choose Always or Unless merged to use an email address.');
      return;
    }
    if (mode) request.email = { mode, ...(address ? { address } : {}) };
    review(request, request.harness, event.target.elements.repository.selectedOptions[0].dataset.machine);
  });
  // Delegation includes rows introduced or replaced by the Inbox's live morph.
  document.addEventListener('click', event => {
    const button = event.target.closest('[data-start-request]');
    if (button) {
      const body = button.dataset.startRequest;
      review(JSON.parse(body), button.dataset.startHarness,
        button.dataset.startMachine ?? area?.dataset.machine, button.dataset.startMachineName, body);
    }
    if (event.target.closest('[data-start-cancel]')) dialog.close();
    if (event.target.closest('[data-start-close]')) {
      result.replaceChildren();
      delete result.dataset.startOutcome;
    }
  });
  document.addEventListener('close', event => {
    if (event.target.id === 'start-confirm') pending = undefined;
  }, true);
  // One submission per confirmation. A lost or unconfirmed response can follow
  // a successful spawn, so it is reported as uncertain and never retried.
  document.addEventListener('click', async event => {
    if (!event.target.closest('[data-start-accept]')) return;
    if (!pending || sending) return;
    const { body, machine, target } = pending;
    sending = true;
    for (const button of buttons()) button.disabled = true;
    accept.disabled = true;
    dialog.close();
    show('pending', 'Starting…', { target, detail: 'Wait for the result before starting it again.', close: false });
    const uncertain = reason => show('uncertain', 'Start result unknown.', {
      target, detail: `${reason} It may still start: check the Inbox and Command logs before retrying.`
    });
    try {
      let response;
      try {
        response = await fetch(machine ? `/fleet/runs?machine=${encodeURIComponent(machine)}` : '/api/v1/runs', {
          method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': area.dataset.csrf },
          body
        });
      } catch {
        uncertain('The response was lost.');
        return;
      }
      const value = await response.json().catch(() => ({}));
      // 5xx includes a Command record timeout (504) and a lost Fleet forward (502).
      if (response.status >= 500) {
        uncertain(value.error ?? `The Console answered HTTP ${response.status}.`);
      } else if (!response.ok) {
        show('rejected', 'Not started.', { target, detail: value.error ?? `The Console refused the start (HTTP ${response.status}).` });
      } else if (value.name) {
        let link;
        if (area.dataset.startInbox !== 'false') {
          link = document.createElement('a');
          link.href = `/log?command=${encodeURIComponent(value.name)}${machine ? `&machine=${encodeURIComponent(machine)}` : ''}`;
          link.textContent = 'Open Command';
        }
        show('started', `Started Command ${value.name}.`, { target, link });
        try { await refresh(); } catch { result.querySelector('[data-start-close]').before('Reload Inbox to see the latest rows. '); }
      } else if (value.outcome === 'skipped') {
        show('skipped', `Pass skipped: ${value.reason}`, { target });
      } else if (value.outcome === 'started') {
        show('started', `Started process ${value.process_id}.`, { target, detail: 'It keeps no Command record.' });
      } else {
        uncertain('The Console answered without a Command.');
      }
    } finally {
      sending = false;
      for (const button of buttons()) button.disabled = false;
      accept.disabled = false;
    }
  });
  return update;
}
