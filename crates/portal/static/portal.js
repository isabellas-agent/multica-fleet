// multica-fleet portal: dialogs, confirmations and the agent profile collision check.
// Loaded as a file: the CSP allows no inline scripts.
(function () {
  'use strict';

  function openDialog(id) {
    var d = document.getElementById(id);
    if (d && typeof d.showModal === 'function' && !d.open) {
      d.showModal();
      loadOnce(d);
      var first = d.querySelector('input:not([type=hidden]), select, textarea');
      if (first) first.focus();
    }
    return d;
  }

  document.addEventListener('click', function (e) {
    var opener = e.target.closest('[data-open-dialog]');
    if (opener) {
      e.preventDefault();
      var d = openDialog(opener.getAttribute('data-open-dialog'));
      if (d && d.hasAttribute('data-load')) startLoading(d);
      return;
    }
    var closer = e.target.closest('[data-close-dialog]');
    if (closer) {
      e.preventDefault();
      var dialog = closer.closest('dialog');
      if (dialog) dialog.close();
    }
  });

  // Dialogs with data-load="<url>" (agent activity) fetch their content while open, every 5 s.
  // The answer is server-rendered, escaped HTML of the portal itself.
  function startLoading(d) {
    if (d.dataset.loading === '1') return;
    d.dataset.loading = '1';
    var target = d.querySelector('[data-load-target]') || d;
    var tick = function () {
      if (!d.open) { d.dataset.loading = ''; return; }
      fetch(d.getAttribute('data-load'), { credentials: 'same-origin', headers: { 'Accept': 'text/html' } })
        .then(function (r) { return r.ok ? r.text() : Promise.reject(new Error('HTTP ' + r.status)); })
        .then(function (html) {
          var atBottom = target.scrollTop + target.clientHeight >= target.scrollHeight - 20;
          target.innerHTML = html;
          if (atBottom) target.scrollTop = target.scrollHeight;
        })
        .catch(function (err) { target.innerHTML = '<p class="error"></p>'; target.firstChild.textContent = 'Could not load: ' + err.message; })
        .then(function () { setTimeout(tick, 5000); });
    };
    tick();
  }

  // Parts of a dialog with data-load-once="<url>" (the model list of an agent form) are fetched
  // the first time the dialog opens, so the page itself never waits for them.
  function loadOnce(d) {
    d.querySelectorAll('[data-load-once]').forEach(function (el) {
      if (el.dataset.loaded === '1') return;
      el.dataset.loaded = '1';
      fetch(el.getAttribute('data-load-once'), { credentials: 'same-origin', headers: { 'Accept': 'text/html' } })
        .then(function (r) { return r.ok ? r.text() : Promise.reject(new Error('HTTP ' + r.status)); })
        .then(function (html) { el.innerHTML = html; })
        .catch(function (err) {
          el.dataset.loaded = '';
          var hint = el.querySelector('small') || el.appendChild(document.createElement('small'));
          hint.className = 'hint error';
          hint.textContent = 'Model list unavailable: ' + err.message;
        });
    });
  }

  document.addEventListener('submit', function (e) {
    var form = e.target.closest('form[data-confirm]');
    if (form && !window.confirm(form.getAttribute('data-confirm'))) e.preventDefault();
  });

  // --- agent profiles: two picked profiles must not set one variable to different values -----
  // Each profile checkbox carries data-vars='{"VAR": "<fingerprint>"}' (an HMAC of the value,
  // never the value itself). A collision is shown at once and blocks the submit button.
  function checkCollisions(form) {
    var seen = {};
    var clashes = [];
    form.querySelectorAll('input[data-vars]').forEach(function (box) {
      if (!box.checked) return;
      var vars = {};
      try { vars = JSON.parse(box.getAttribute('data-vars') || '{}'); } catch (err) { vars = {}; }
      var profile = box.getAttribute('data-profile') || box.value;
      Object.keys(vars).forEach(function (name) {
        var prev = seen[name];
        if (prev && prev.fp !== vars[name]) {
          clashes.push(name + ' (' + prev.profile + ' ≠ ' + profile + ')');
        } else if (!prev) {
          seen[name] = { fp: vars[name], profile: profile };
        }
      });
    });
    var out = form.querySelector('[data-collisions]');
    var submit = form.querySelector('button[type=submit]');
    if (out) {
      out.hidden = clashes.length === 0;
      out.textContent = clashes.length
        ? 'These profiles set the same variable to different values: ' + clashes.join(', ') + '. Pick only one of them.'
        : '';
    }
    if (submit) submit.disabled = clashes.length > 0;
  }

  document.addEventListener('change', function (e) {
    if (e.target.matches('input[data-vars]')) checkCollisions(e.target.form);
  });

  function init() {
    document.querySelectorAll('form').forEach(function (f) {
      if (f.querySelector('input[data-vars]')) checkCollisions(f);
    });
    document.querySelectorAll('dialog[data-open-on-load]').forEach(function (d) { openDialog(d.id); });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
