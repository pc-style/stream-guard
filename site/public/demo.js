// The live demo. Text is checked by the app's own detector, compiled to WebAssembly, and nothing
// leaves the browser.
const $ = s => document.querySelector(s), $$ = s => [...document.querySelectorAll(s)];
const LATE = 2000;
const esc = t => t.replace(/[&<>]/g, c => `&#${c.charCodeAt()};`);

// In the order of `Kind` in crates/core/src/detect.rs
const KINDS = ["email", "phone", "card", "pesel", "bank", "ip", "key", "password"];
const NAMES = { email: "an email address", phone: "a phone number", card: "a card number", pesel: "a PESEL number", bank: "a bank account", ip: "an IP address", key: "an API key", password: "a password" };

// Until the detector is here, nothing can be checked, so the whole picture is covered.
let find = null;
const loaded = WebAssembly.instantiateStreaming(fetch("/detector.wasm")).then(({ instance: { exports: x } }) => {
  find = text => {
    const bytes = new TextEncoder().encode(text), at = x.reserve(bytes.length);
    new Uint8Array(x.memory.buffer, at, bytes.length).set(bytes);
    const from = x.find() / 4, all = new Uint32Array(x.memory.buffer);
    return Array.from({ length: all[from] }, (_, i) => {
      const [a, b, kind] = all.slice(from + 1 + i * 3, from + 4 + i * 3);
      return { a, b, kind: KINDS[kind] };
    });
  };
}).catch(e => console.error("The detector didn’t load, so the stream stays covered.", e));

const start = $("#txt").value;
// Made-up secrets, put together here so that secret scanners don't report this file.
const files = {
  open: "note",
  note: start,
  env: ["PAY_KEY=sk" + "_live_" + "9fQ2teaPot71kWz", "DB_HOST=203.0.113.24", "DB_PASSWORD" + "=mleko-i-" + "chleb7", "MAIL_FROM=ola.zyla@example.com"].join("\n"),
};
const txt = $("#txt"), stream = $("#s-txt");

// Every change reaches the stream two seconds later, never sooner.
const later = f => setTimeout(f, LATE);

function show(file, text, at) {
  $(".desk").classList.toggle("all", !find);
  if (!find) return void loaded.then(() => find && show(file, text, at));
  const now = file === files.open ? txt.value : files[file], found = find(text);
  // What has turned out to be a secret since then is covered from its first letter.
  for (const n of find(now)) {
    let end = n.a;
    while (end < n.b && text[end] === now[end]) end++;
    if (end > n.a && text.slice(0, n.a) === now.slice(0, n.a) && !found.some(f => n.a < f.b && end > f.a)) found.push({ a: n.a, b: end });
  }
  found.sort((x, y) => x.a - y.a);

  let html = "", i = 0;
  const put = (a, b) => html += at >= a && at < b ? esc(text.slice(a, at)) + "<u class=caret></u>" + esc(text.slice(at, b)) : esc(text.slice(a, b));
  for (const f of found) {
    put(i, f.a);
    html += `<i class="cov">${"0".repeat(f.b - f.a)}</i>`;
    i = f.b;
  }
  put(i, text.length);
  if (at >= text.length) html += "<u class=caret></u>";
  stream.innerHTML = html;
  stream.classList.toggle("env", file === "env");
  const caret = stream.querySelector(".caret");
  if (caret) stream.scrollTop = Math.max(0, caret.offsetTop - stream.offsetTop - stream.clientHeight + 60);
  $$("#s-ed [data-t]").forEach(e => e.classList.toggle("on", e.dataset.t === file));
  react(file, found, text);
}

const push = () => {
  const file = files.open, text = txt.value, at = txt.selectionStart;
  later(() => show(file, text, at));
};

function open(file) {
  if (files.open !== file) {
    files[files.open] = txt.value;
    files.open = file;
    txt.value = files[file];
    txt.className = file;
    txt.scrollTop = 0;
  }
  for (const tab of $$("#mine [role=tab]")) {
    const on = tab.dataset.t === file;
    tab.setAttribute("aria-selected", on);
    tab.tabIndex = on ? 0 : -1;
  }
  $("#b-env").textContent = file === "env" ? "Close .env" : "Open .env";
  push();
}

txt.addEventListener("input", () => { files[files.open] = txt.value; push(); });
for (const tab of $$("#mine [role=tab]")) {
  tab.onclick = () => open(tab.dataset.t);
  tab.onkeydown = e => {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
    const other = $(files.open === "env" ? "#t-note" : "#t-env");
    open(other.dataset.t);
    other.focus();
  };
}
$("#b-env").onclick = () => open(files.open === "env" ? "note" : "env");

// Typing anywhere goes into the note.
addEventListener("keydown", e => {
  if (document.activeElement !== document.body || e.key.length > 1 || e.key === " " || e.ctrlKey || e.metaKey || e.altKey) return;
  if (scrollY > $("#stage").offsetTop) return;
  txt.focus({ preventScroll: true });
  txt.setSelectionRange(txt.value.length, txt.value.length);
});

let gone;
$("#b-msg").onclick = () => {
  const here = $("#toast"), there = $("#s-toast");
  clearTimeout(gone);
  here.innerHTML = '<img src="/img/signal-desktop.svg" alt=""><div><b>Mama</b>Call your aunt, +44 7700 900461. And eat something.</div>';
  here.classList.add("in");
  gone = setTimeout(() => { here.classList.remove("in"); later(() => there.classList.remove("in")); }, 7000);
  later(() => { there.classList.add("in"); say("mum"); });
};

$("#mine").addEventListener("pointermove", e => {
  const r = $("#mine").getBoundingClientRect();
  const fx = (e.clientX - r.left) / r.width, fy = (e.clientY - r.top) / r.height;
  later(() => {
    const editor = $("#s-ed");
    const x = editor.offsetLeft + fx * editor.offsetWidth;
    const y = editor.offsetTop + fy * editor.offsetHeight;
    $("#s-ptr").style.cssText = `opacity:1;transform:translate(${x - 6}px,${y - 3}px)`;
  });
});

// On a phone, viewers get a closer look at the note.
new ResizeObserver(([{ contentRect: { width } }]) => {
  $("#player").style.setProperty("--k", width / (innerWidth > 820 ? 1280 : 720));
}).observe($("#player"));

// Chat only knows what the stream showed.
const WHO = { mild_salsa: "#a8503a", pan_ziemniak: "#7a6312", lagspike_liz: "#7d4b9e", tabs4ever: "#1f6f6a", krzychu_od_kabli: "#3a62a8" };
const LINES = {
  email: [[["lagspike_liz", "i had a newsletter ready and everything"]], [["mild_salsa", "an email. allegedly"]]],
  card: [[["tabs4ever", "read it out then"], ["mild_salsa", "there goes lunch"]], [["krzychu_od_kabli", "16 digits of nothing"]]],
  phone: [[["pan_ziemniak", "i was going to call"], ["pan_ziemniak", "just to talk"]]],
  pesel: [[["krzychu_od_kabli", "nawet PESEL zasłonił"], ["mild_salsa", "what’s a pesel"], ["krzychu_od_kabli", "nie dowiesz się"]]],
  bank: [[["lagspike_liz", "so where do i send the donation"]]],
  ip: [[["tabs4ever", "can’t even ping you"]]],
  key: [[["tabs4ever", "clip it"], ["lagspike_liz", "clip what"]]],
  password: [[["mild_salsa", "trying “grey box” as the password"], ["mild_salsa", "didn’t work"]]],
  env: [[["tabs4ever", "clip it"], ["lagspike_liz", "clip what"], ["pan_ziemniak", "you opened .env and i learned nothing"]], [["mild_salsa", "trying “grey box” as the password"], ["mild_salsa", "didn’t work"]]],
  mum: [[["pan_ziemniak", "call your aunt"], ["lagspike_liz", "we would but"], ["mild_salsa", "and eat something"]], [["krzychu_od_kabli", "zjedz coś"]]],
  plain: [[["pan_ziemniak", "that part we can read"]]],
  more: [[["mild_salsa", "grey again"]], [["tabs4ever", "nice rectangle"]], [["lagspike_liz", "i pay for hd and this is what i get"]]],
};
const used = {}, queue = [], seen = new Set();
const samples = new Set();
loaded.then(() => {
  for (const { a, b } of find?.(start) ?? []) samples.add(start.slice(a, b));
});
let talking = false, plain = false, inEnv = false;

function line(name, text, you) {
  const li = document.createElement("li"), log = $("#log");
  li.innerHTML = `<b style="--who:${you ? "var(--accent)" : WHO[name]}">${name}</b>&ensp;${esc(text)}`;
  if (you) li.className = "you";
  log.append(li);
  while (log.children.length > 40) log.firstChild.remove();
  log.scrollTop = log.scrollHeight;
}

function say(about) {
  if (queue.length > 3) return;
  const n = used[about] = (used[about] || 0) + 1;
  if (LINES[about][n - 1]) queue.push(...LINES[about][n - 1]);
  else if (about !== "plain") {
    used.more = (used.more || 0) + 1;
    queue.push(...LINES.more[(used.more - 1) % LINES.more.length]);
  }
  talk();
}

function talk() {
  if (talking || !queue.length) return;
  talking = true;
  setTimeout(() => { line(...queue.shift()); talking = false; talk(); }, 900 + Math.random() * 500);
}

function react(file, found, text) {
  const tell = kind => $("#told").textContent = `Viewers can’t see ${NAMES[kind]}.`;
  if (file === "env") {
    if (!inEnv) { inEnv = true; say("env"); $("#told").textContent = "Viewers see .env with every value covered."; }
    return;
  }
  inEnv = false;
  const count = {};
  const remainingSamples = new Set(samples);
  let fresh = false;
  for (const { kind, a, b } of found) {
    if (!kind || remainingSamples.delete(text.slice(a, b))) continue;
    const id = `${kind}:${count[kind] = (count[kind] ?? -1) + 1}`;
    if (!seen.has(id)) { seen.add(id); fresh = true; say(kind); tell(kind); }
  }
  for (const id of [...seen]) {
    const [kind, n] = id.split(":");
    if (!(count[kind] >= +n)) seen.delete(id);
  }
  if (!fresh && !plain && text.length > start.length + 24 && !found.some(f => f.b > start.length)) { plain = true; say("plain"); }
}

$("#say").onsubmit = e => {
  e.preventDefault();
  const input = e.target.elements[0], text = input.value.trim();
  if (!text) return;
  line("ola_zyla", text, true);
  input.value = "";
  if (find?.(text).length) { queue.push(["krzychu_od_kabli", "you know chat isn’t covered, right"]); talk(); }
};

for (const l of [["krzychu_od_kabli", "part 3 of the taxes, let’s go"], ["lagspike_liz", "did we finish part 2"], ["krzychu_od_kabli", "we did not"], ["mild_salsa", "Piekarnia Świt has good rolls"], ["tabs4ever", "what’s their account number"], ["tabs4ever", "asking for a bakery"], ["mild_salsa", "refund to who"], ["lagspike_liz", "to grey box"], ["pan_ziemniak", "love that guy"]]) line(...l);
// A browser may restore what was typed before a reload.
if (txt.value !== start) show("note", txt.value, txt.value.length);

const began = Date.now(), two = n => String(n).padStart(2, "0");
(function tick() {
  const n = Math.floor((Date.now() - began) / 1000), shown = new Date(Date.now() - LATE);
  $("#up").textContent = `${Math.floor(n / 60)}:${two(n % 60)}`;
  $("#s-now").textContent = `${two(shown.getHours())}:${two(shown.getMinutes())}`;
  setTimeout(tick, 1000);
})();

// Installing
const agent = navigator.userAgent, phone = /Android|iPhone|iPad|Mobile/.test(agent);
const system = /Windows/.test(agent) ? "Windows" : /Mac/.test(agent) ? "macOS" : "Linux";
const pick = name => $$(".pick button").forEach(b => {
  const on = b.dataset.os === name;
  b.setAttribute("aria-selected", on);
  b.tabIndex = on ? 0 : -1;
  $("#" + b.getAttribute("aria-controls")).hidden = !on;
});
for (const b of $$(".pick button")) {
  b.onclick = () => pick(b.dataset.os);
  b.onkeydown = e => {
    const all = $$(".pick button"), step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
    if (!step) return;
    const next = all[(all.indexOf(b) + step + all.length) % all.length];
    pick(next.dataset.os);
    next.focus();
  };
}
if (!phone) {
  $("#get span").textContent = `Get it for ${system}`;
  pick(system);
}
for (const b of $$(".cmd button")) b.onclick = async () => {
  const code = b.previousElementSibling;
  try {
    await navigator.clipboard.writeText(code.textContent);
    b.textContent = "Copied";
    setTimeout(() => b.textContent = "Copy", 1600);
  } catch {
    getSelection().selectAllChildren(code);
  }
};
