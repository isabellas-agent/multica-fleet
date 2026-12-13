// Terminal page: xterm.js <-> WebSocket (binary = bytes, text = resize message).
(function () {
  const el = document.getElementById("terminal");
  if (!el) return;
  const term = new Terminal({ cursorBlink: true, scrollback: 5000, fontSize: 14 });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(el);
  fit.fit();
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const ws = new WebSocket(`${proto}//${location.host}${el.dataset.ws}&cols=${term.cols}&rows=${term.rows}`);
  ws.binaryType = "arraybuffer";
  const enc = new TextEncoder();
  ws.onmessage = (e) => term.write(typeof e.data === "string" ? e.data : new Uint8Array(e.data));
  ws.onclose = (e) => {
    term.write(`\r\n\x1b[2m[closed${e.reason ? ": " + e.reason : ""}]\x1b[0m\r\n`);
    const st = document.getElementById("terminal-state");
    st.textContent = "closed";
    st.className = "badge idle";
  };
  term.onData((d) => ws.readyState === 1 && ws.send(enc.encode(d)));
  const resize = () => {
    fit.fit();
    if (ws.readyState === 1) ws.send(JSON.stringify({ type: "resize", cols: term.cols, rows: term.rows }));
  };
  window.addEventListener("resize", resize);
  term.focus();
})();
