// multica-fleet portal: dialogs, confirmations and the agent profile collision check.
// Loaded as a file: the CSP allows no inline scripts.
(function () {
  'use strict';

  function openDialog(id) {
    var d = document.getElementById(id);
    if (d && typeof d.showModal === 'function' && !d.open) {
      d.showModal();
      d.querySelectorAll('[data-models]').forEach(function (box) {
        if (box.dataset.loaded !== '1') loadModels(box);
      });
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

  // Agent forms: the model dropdown lists what the chosen CLI (runtime) offers. It is fetched when
  // the dialog opens and again whenever the CLI changes; the agent's current model stays selected
  // while its own CLI is picked.
  function loadModels(box) {
    var form = box.closest('form');
    var rt = form && form.querySelector('select[name=runtime_id]');
    var runtime = rt ? rt.value : box.dataset.runtime;
    var picked = box.querySelector('select[name=model]');
    var current = runtime === box.dataset.runtime ? box.dataset.current : '';
    if (picked && picked.value && runtime === box.dataset.runtime) current = picked.value;
    var seq = String(Number(box.dataset.seq || 0) + 1);
    box.dataset.seq = seq;
    box.dataset.loaded = '1';
    var hint = box.querySelector('small');
    if (hint) { hint.className = 'hint'; hint.textContent = "Loading the CLI's models…"; }
    if (!runtime) { if (hint) hint.textContent = 'Pick a CLI first.'; return; }
    var url = box.dataset.models + '&runtime=' + encodeURIComponent(runtime) + '&current=' + encodeURIComponent(current || '');
    fetch(url, { credentials: 'same-origin', headers: { 'Accept': 'text/html' } })
      .then(function (r) { return r.ok ? r.text() : Promise.reject(new Error('HTTP ' + r.status)); })
      .then(function (html) { if (box.dataset.seq === seq) box.innerHTML = html; })
      .catch(function (err) {
        if (box.dataset.seq !== seq) return;
        box.dataset.loaded = '';
        var h = box.querySelector('small') || box.appendChild(document.createElement('small'));
        h.className = 'hint error';
        h.textContent = 'Model list unavailable: ' + err.message;
      });
  }

  // Subscriptions belong to one CLI: the "new agent" form offers only those of the picked CLI.
  function filterSubscriptions(form) {
    var rt = form.querySelector('select[name=runtime_id]');
    var sub = form.querySelector('select[data-subscription]');
    if (!rt || !sub) return;
    var opt = rt.options[rt.selectedIndex];
    var provider = opt ? opt.getAttribute('data-provider') : '';
    Array.prototype.forEach.call(sub.options, function (o) {
      var h = o.getAttribute('data-harness');
      var hide = !!h && h !== provider;
      o.hidden = hide;
      o.disabled = hide;
      if (hide && o.selected) sub.value = '';
    });
  }

  document.addEventListener('change', function (e) {
    if (!e.target.matches || !e.target.matches('select[name=runtime_id]')) return;
    var form = e.target.closest('form');
    var box = form && form.querySelector('[data-models]');
    if (box) loadModels(box);
    if (form) { filterSubscriptions(form); checkCollisions(form); }
  });

  // New subscription: the CLI decides which variables the form starts with.
  document.addEventListener('change', function (e) {
    if (!e.target.matches || !e.target.matches('select[data-harness-select]')) return;
    var form = e.target.closest('form');
    var opt = e.target.options[e.target.selectedIndex];
    var hint = form.querySelector('[data-harness-hint]');
    if (hint) hint.textContent = opt.textContent + ': ' + (opt.getAttribute('data-hint') || '');
    var ed = form.querySelector('[data-kv]');
    if (!ed) return;
    var area = ed.querySelector('textarea');
    if (ed.dataset.mode === 'rows') kvSync(ed);
    // only replace what the user has not filled in yet
    var untouched = kvParse(area.value).every(function (kv) { return kv[1] === ''; });
    if (!untouched) return;
    area.value = opt.getAttribute('data-template') || '';
    if (ed.dataset.mode === 'rows') kvShowRows(ed);
  });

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
    var picked = [];
    form.querySelectorAll('select[data-subscription]').forEach(function (sel) {
      var o = sel.options[sel.selectedIndex];
      if (o && o.hasAttribute('data-harness')) picked.push(o);
    });
    form.querySelectorAll('input[data-vars]').forEach(function (box) { if (box.checked) picked.push(box); });
    picked.forEach(function (box) {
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
        ? 'These set the same variable to different values: ' + clashes.join(', ') + '. Pick only one of them.'
        : '';
    }
    if (submit) submit.disabled = clashes.length > 0;
  }

  document.addEventListener('change', function (e) {
    if (e.target.matches('input[data-vars], select[data-subscription]')) checkCollisions(e.target.form);
  });


  // --- environment variable editor --------------------------------------------------------------
  // [data-kv] wraps a textarea of KEY=value lines (the form value). It is shown as editable
  // key/value rows; "Edit as text" switches to the textarea and back. The textarea is kept in sync,
  // so the form posts the same text in both modes (and works without JavaScript).
  function kvParse(text) {
    var rows = [];
    text.split('\n').forEach(function (line) {
      if (!line.trim() || /^\s*#/.test(line)) return;
      var i = line.indexOf('=');
      rows.push(i < 0 ? [line.trim(), ''] : [line.slice(0, i).trim(), line.slice(i + 1).replace(/\r$/, '')]);
    });
    return rows;
  }
  function kvSync(ed) {
    var lines = [];
    ed.querySelectorAll('.kv-row').forEach(function (row) {
      var k = row.querySelector('[data-k]').value.trim();
      var v = row.querySelector('[data-v]').value;
      if (k || v) lines.push(k + '=' + v);
    });
    ed.querySelector('textarea').value = lines.join('\n');
  }
  function kvRow(ed, k, v) {
    var row = document.createElement('div');
    row.className = 'kv-row';
    var key = document.createElement('input');
    key.setAttribute('data-k', '');
    key.placeholder = 'NAME';
    key.autocomplete = 'off';
    key.spellcheck = false;
    key.setAttribute('aria-label', 'Variable name');
    key.value = k;
    var val = document.createElement('input');
    val.setAttribute('data-v', '');
    val.placeholder = 'value';
    val.autocomplete = 'off';
    val.spellcheck = false;
    val.setAttribute('aria-label', 'Value');
    val.value = v;
    var del = document.createElement('button');
    del.type = 'button';
    del.className = 'icon-button';
    del.title = 'Remove';
    del.setAttribute('aria-label', 'Remove variable');
    del.textContent = '×';
    del.addEventListener('click', function () { row.remove(); kvSync(ed); });
    row.appendChild(key); row.appendChild(val); row.appendChild(del);
    return row;
  }
  function kvShowRows(ed) {
    var box = ed.querySelector('[data-kv-rows]');
    box.innerHTML = '';
    kvParse(ed.querySelector('textarea').value).forEach(function (kv) { box.appendChild(kvRow(ed, kv[0], kv[1])); });
    box.appendChild(kvRow(ed, '', ''));
    var add = document.createElement('button');
    add.type = 'button';
    add.className = 'secondary kv-add';
    add.textContent = '+ Add variable';
    add.addEventListener('click', function () { var r = kvRow(ed, '', ''); box.insertBefore(r, add); r.querySelector('input').focus(); });
    box.appendChild(add);
    box.hidden = false;
    ed.querySelector('.kv-text').hidden = true;
    ed.querySelector('[data-kv-toggle]').textContent = 'Edit as text';
    ed.dataset.mode = 'rows';
  }
  function kvShowText(ed) {
    kvSync(ed);
    ed.querySelector('[data-kv-rows]').hidden = true;
    ed.querySelector('.kv-text').hidden = false;
    ed.querySelector('[data-kv-toggle]').textContent = 'Edit as rows';
    ed.dataset.mode = 'text';
  }
  function kvInit(ed) {
    if (ed.dataset.mode) return;
    var toggle = ed.querySelector('[data-kv-toggle]');
    toggle.hidden = false;
    toggle.addEventListener('click', function () {
      if (ed.dataset.mode === 'rows') { kvShowText(ed); ed.querySelector('textarea').focus(); }
      else {
        var text = ed.querySelector('textarea').value;
        if (/^\s*#/m.test(text) && !window.confirm('Comment lines are dropped in the row view. Continue?')) return;
        kvShowRows(ed);
      }
    });
    ed.addEventListener('input', function (e) { if (e.target.matches('[data-k], [data-v]')) kvSync(ed); });
    // comments only survive in the text view
    if (/^\s*#/m.test(ed.querySelector('textarea').value)) kvShowText(ed); else kvShowRows(ed);
  }

  function init() {
    document.querySelectorAll('[data-kv]').forEach(kvInit);
    document.querySelectorAll('form').forEach(function (f) {
      if (f.querySelector('select[data-subscription]')) filterSubscriptions(f);
      if (f.querySelector('input[data-vars], select[data-subscription]')) checkCollisions(f);
    });
    document.querySelectorAll('dialog[data-open-on-load]').forEach(function (d) { openDialog(d.id); });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
