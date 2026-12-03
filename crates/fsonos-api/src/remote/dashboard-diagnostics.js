// The dashboard shares the remote's bounded, explicit diagnostic reads.
'use strict';
const DashboardDiagnostics = (() => {
  const D = typeof DiagnosticsRemote !== 'undefined' ? DiagnosticsRemote
    : typeof require === 'function' ? require('./studio-diagnostics.js') : null;

  function panel({ call, demo = false, document: doc = document,
    readDiagnostics = D.reader(), diagnostics = D }) {
    const el = (tag, attrs = {}, ...children) => {
      const node = doc.createElement(tag);
      for (const [key, value] of Object.entries(attrs)) {
        if (key === 'text') node.textContent = value;
        else if (key === 'class') node.className = value;
        else if (value === true) node.setAttribute(key, '');
        else if (value != null && value !== false) node.setAttribute(key, String(value));
      }
      node.append(...children); return node;
    };
    const dialog = el('dialog', { id: 'diagnostics-dialog', class: 'dashboard-diagnostics',
      'aria-labelledby': 'diagnostics-title' });
    const closeButton = el('button', { type: 'button', class: 'outline-button',
      text: 'Close', 'aria-label': 'Close house diagnostics' });
    dialog.append(el('header', {}, el('div', {},
      el('span', { class: 'eyebrow', text: 'UNDERSTAND YOUR HOUSE' }),
      el('h2', { id: 'diagnostics-title', text: 'Get the music flowing.' })), closeButton),
    el('p', { class: 'diagnostics-intro', text: 'Check missing rooms, silent playback, Spotify and your tailnet connection. Read the limits that apply to this browser. Each report comes from your daemon, including when no speakers are online.' }));
    const unavailable = () => Promise.reject(new Error('Diagnostics require a running daemon. This is a read-only design preview.'));
    const doctor = diagnostics.panel({ el, document: doc, read: demo ? unavailable : readDiagnostics });
    const policy = diagnostics.policyPanel({ el, document: doc,
      read: demo ? unavailable : signal => call('/policy', undefined, { signal }) });
    dialog.append(doctor.node, policy.node);
    if (demo) dialog.append(el('p', { class: 'diagnostics-preview',
      text: 'Design preview: connect to your own daemon to run these checks. No diagnostic or policy requests are sent here.' }));
    doc.body.append(dialog);
    const buttons = [...doc.querySelectorAll('[data-open-diagnostics]')];
    let active = !doc.hidden, disposed = false, opener = null;

    function stop() {
      doctor.model.close(); policy.model.close();
      for (const panel of [doctor, policy]) panel.node.querySelector('details').open = false;
    }
    function observe() {
      for (const button of buttons) {
        button.disabled = !active || disposed;
        button.setAttribute('aria-expanded', String(dialog.open));
      }
    }
    function close(restoreFocus = true) {
      stop();
      if (dialog.open) dialog.close();
      observe();
      if (restoreFocus && active && opener?.isConnected) opener.focus();
    }
    function open(event) {
      if (!active || disposed || dialog.open) return false;
      opener = event?.currentTarget || doc.activeElement;
      dialog.showModal(); observe(); closeButton.focus();
      return true;
    }
    const onClose = () => close();
    const onCancel = event => { event.preventDefault(); close(); };
    for (const button of buttons) button.addEventListener('click', open);
    closeButton.addEventListener('click', onClose);
    dialog.addEventListener('cancel', onCancel);
    dialog.addEventListener('close', () => {
      // Native close() and browser dismissal retire pending reads too.
      if (!dialog.open) { stop(); observe(); }
    });
    observe();
    return { node: dialog, doctor: doctor.model, policy: policy.model, open, close, observe,
      suspend() { active = false; close(false); },
      resume() { if (!disposed && !doc.hidden) { active = true; observe(); } },
      dispose() {
        active = false; close(false); disposed = true;
        for (const button of buttons) button.removeEventListener('click', open);
        closeButton.removeEventListener('click', onClose);
        dialog.removeEventListener('cancel', onCancel);
        doctor.dispose(); policy.dispose(); observe();
      },
    };
  }
  return { panel };
})();
if (typeof module !== 'undefined' && module.exports) module.exports = DashboardDiagnostics;
