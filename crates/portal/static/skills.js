// Skills page: loads a skill into a CodeMirror 6 editor with a live rendered preview, saves with
// Ctrl/Cmd+S or the Save button. The editor bundle is /static/skills-editor.js (FleetEditor).
(function () {
  var root = document.querySelector('[data-skills]');
  if (!root) return;
  var set = root.dataset.set, skill = root.dataset.skill, csrf = root.dataset.csrf;
  if (!set || !skill) return;
  var status = root.querySelector('[data-skills-status]');
  var save = root.querySelector('[data-skills-save]');
  var preview = root.querySelector('[data-skills-preview]');
  var saved = '', current = '', view = null, timer = null;
  var url = '/skills/sets/' + encodeURIComponent(set) + '/skills/' + encodeURIComponent(skill);

  function dirty() {
    var d = current !== saved;
    save.disabled = !d;
    status.textContent = d ? 'Unsaved changes' : 'Saved';
  }
  // The front matter is shown as a small table, the rest as markdown.
  function render(text) {
    var m = /^---\n([\s\S]*?)\n---\n?/.exec(text);
    var html = '';
    if (m) {
      html += '<table class="skills-meta">' + m[1].split('\n').map(function (l) {
        var i = l.indexOf(':');
        if (i < 1) return '';
        var tr = document.createElement('tr'), a = document.createElement('th'), b = document.createElement('td');
        a.textContent = l.slice(0, i).trim(); b.textContent = l.slice(i + 1).trim();
        tr.appendChild(a); tr.appendChild(b);
        return tr.outerHTML;
      }).join('') + '</table>';
      text = text.slice(m[0].length);
    }
    preview.innerHTML = html + FleetEditor.renderMarkdown(text);
  }
  function onChange(text) {
    current = text; dirty();
    clearTimeout(timer);
    timer = setTimeout(function () { render(text); }, 120);
  }
  function doSave() {
    if (current === saved) return;
    var body = current;
    status.textContent = 'Saving…';
    fetch(url, { method: 'PUT', headers: { 'X-CSRF-Token': csrf, 'Content-Type': 'text/plain; charset=utf-8' }, body: body })
      .then(function (r) {
        if (!r.ok) return r.text().then(function (t) { throw new Error(t || r.statusText); });
        saved = body; dirty();
      })
      .catch(function (e) { status.textContent = 'Not saved: ' + e.message; });
  }
  save.addEventListener('click', doSave);
  window.addEventListener('beforeunload', function (e) { if (current !== saved) { e.preventDefault(); e.returnValue = ''; } });

  fetch(url, { headers: { Accept: 'text/plain' } })
    .then(function (r) { if (!r.ok) throw new Error(r.statusText); return r.text(); })
    .then(function (text) {
      saved = current = text;
      view = FleetEditor.createEditor({
        parent: root.querySelector('[data-skills-source]'),
        doc: text, onChange: onChange, onSave: doSave,
      });
      render(text); dirty();
    })
    .catch(function (e) { status.textContent = 'Could not load the skill: ' + e.message; });
})();
