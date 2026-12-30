"use strict";
const $ = (id) => document.getElementById(id);
let same = true;
let page = 0;
let items = [];
let busy = false;

function make(tag, text, name) {
  const e = document.createElement(tag);
  if (text !== undefined) e.textContent = text;
  if (name) e.className = name;
  return e;
}

function bytes(n) {
  return n >= 1e6 ? (n / 1e6).toFixed(1) + " MB" : (n / 1e3).toFixed(1) + " KB";
}

async function ask(path, options) {
  let r;
  try {
    r = await fetch(path, options);
  } catch {
    throw new Error("本体が終了しています。もう一度 rusttagfs similar を実行してください");
  }
  if (!r.ok) throw new Error((await r.text()) || "エラー " + r.status);
  return r;
}

function send(path, body) {
  return ask(path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body ?? null) });
}

function show(error) {
  $("message").textContent = error ? String(error.message ?? error) : "";
}

const rows = [
  ["解像度", (s) => `${s.width} × ${s.height}`],
  ["形式", (s) => s.format + (s.lossless ? "（可逆）" : "（非可逆）")],
  ["容量", (s) => bytes(s.size)],
  ["日付", (s) => s.date],
  ["タグ", (s) => s.tags.join("、") || "なし"],
  ["メタデータ", (s) => (s.metadata ? `あり（${bytes(s.metadata)}）` : "なし")],
  ["場所", (s) => s.path],
];

function sideOf(item, s, other, n) {
  const box = make("div", undefined, "side");
  const img = make("img");
  img.loading = "lazy";
  img.alt = s.name;
  img.src = "image/" + s.id;
  img.onclick = () => openViewer(item, s.id);
  const label = make("label");
  const radio = make("input");
  radio.type = "radio";
  radio.name = "keep" + n;
  radio.checked = item.keep === s.id;
  radio.onchange = () => {
    item.keep = s.id;
    mark(box.parentElement);
  };
  label.append(radio, " こちらを残す: " + s.name);
  const list = make("dl");
  for (const [title, value] of rows) {
    const differs = value(s) !== value(other) && title !== "場所";
    list.append(make("dt", title), make("dd", value(s), differs ? "differs" : ""));
  }
  box.append(img, label, list);
  return box;
}

function mark(sides) {
  for (const s of sides.children) s.classList.toggle("keep", s.querySelector("input").checked);
}

function card(item, n) {
  const box = make("article");
  const sides = make("div", undefined, "sides");
  sides.append(sideOf(item, item.a, item.b, n), sideOf(item, item.b, item.a, n));
  mark(sides);
  const actions = make("div", undefined, "actions");
  const button = (text, run, name) => {
    const b = make("button", text, name);
    b.onclick = run;
    actions.append(b);
  };
  button("選んだ1枚を残す", () => decide([{ item, action: "one" }]), "danger");
  button("全部残す", () => decide([{ item, action: "both" }]));
  button("タグを引き継いで両方残す", () => decide([{ item, action: "share" }]));
  button("後で決める", () => {
    item.later = true;
    box.remove();
    buttons();
  });
  actions.append(make("span", `差 ${item.max.toFixed(1)}・色の偏り ${item.shift.toFixed(1)}・pHash ${item.distance}`));
  box.append(sides, actions);
  return box;
}

function buttons() {
  const n = items.filter((i) => !i.later).length;
  $("all").hidden = !same;
  $("all").disabled = busy || n === 0;
  $("all").textContent = `このページの ${n} 組で、選んだ1枚を残す`;
  document.querySelectorAll("article button, nav button").forEach((b) => (b.disabled = busy));
}

async function load() {
  const data = await (await ask(`pairs?same=${same}&page=${page}`)).json();
  page = data.page;
  items = data.pairs;
  $("count-same").textContent = data.same;
  $("count-check").textContent = data.check;
  $("tab-same").setAttribute("aria-pressed", same);
  $("tab-check").setAttribute("aria-pressed", !same);
  $("page").textContent = `${page + 1} / ${data.pages}`;
  $("prev").disabled = page === 0;
  $("next").disabled = page + 1 >= data.pages;
  $("note").textContent = items.length
    ? "残さない画像のタグは残す画像に付け、残さない画像は .trash フォルダへ移します。「後で決める」は、次のページに進むか、もう一度開くと、また出ます。"
    : "この分類の組はありません。";
  $("pairs").replaceChildren(...items.map(card));
  buttons();
}

async function decide(list) {
  if (busy) return;
  busy = true;
  buttons();
  let problems = [];
  try {
    const body = list.map(({ item, action }) => ({ a: item.a.id, b: item.b.id, action, keep: item.keep }));
    const done = await (await send("decide", body)).json();
    problems = done.filter((d) => d.error).map((d) => d.error);
    const later = new Set(items.filter((i) => i.later).map((i) => i.a.id + "-" + i.b.id));
    await load();
    // 「後で決める」にした組を、ほかの組を決めるたびに出し直さない
    items.forEach((item, n) => {
      if (later.has(item.a.id + "-" + item.b.id)) {
        item.later = true;
        $("pairs").children[n].hidden = true;
      }
    });
    show(problems.length ? "整理できなかった組があります（画像は残っています）\n" + problems.join("\n") : "");
  } catch (e) {
    show(e);
  }
  busy = false;
  buttons();
}

async function go(change) {
  if (busy) return;
  change();
  try {
    await load();
    show("");
    scrollTo(0, 0);
  } catch (e) {
    show(e);
  }
}

$("tab-same").onclick = () => go(() => { same = true; page = 0; });
$("tab-check").onclick = () => go(() => { same = false; page = 0; });
$("prev").onclick = () => go(() => page--);
$("next").onclick = () => go(() => page++);
$("all").onclick = () => {
  const list = items.filter((i) => !i.later);
  if (confirm(`このページの ${list.length} 組で、緑の枠の画像を残し、もう片方を .trash へ移します。よろしいですか？`)) {
    decide(list.map((item) => ({ item, action: "one" })));
  }
};
$("quit").onclick = async () => {
  try {
    await send("quit");
    document.body.replaceChildren(make("p", "終了しました。このタブは閉じてかまいません。"));
  } catch (e) {
    show(e);
  }
};

// 拡大して見比べる画面
let view = null;

function draw() {
  const s = view.id === view.item.a.id ? view.item.a : view.item.b;
  $("full").src = `image/${s.id}?full=true`;
  $("caption").textContent = `${s.name}（${s.width} × ${s.height}、${s.format}）`;
  $("overlay").hidden = !$("mark").checked;
  if ($("mark").checked) $("overlay").src = `diff/${view.item.a.id}/${view.item.b.id}`;
}

function place() {
  $("sheet").style.transform = `translate(${view.x}px, ${view.y}px) scale(${view.zoom})`;
}

function openViewer(item, id) {
  view = { item, id, zoom: 1, x: 0, y: 0 };
  $("viewer").hidden = false;
  document.body.style.overflow = "hidden";
  draw();
  place();
}

function closeViewer() {
  view = null;
  $("viewer").hidden = true;
  document.body.style.overflow = "";
  $("full").removeAttribute("src");
  $("overlay").removeAttribute("src");
}

function swap() {
  view.id = view.id === view.item.a.id ? view.item.b.id : view.item.a.id;
  draw();
}

$("swap").onclick = swap;
$("close").onclick = closeViewer;
$("mark").onchange = draw;
$("stage").addEventListener("wheel", (e) => {
  e.preventDefault();
  const zoom = Math.min(40, Math.max(1, view.zoom * (e.deltaY < 0 ? 1.25 : 0.8)));
  const box = $("stage").getBoundingClientRect();
  const [x, y] = [e.clientX - box.left, e.clientY - box.top];
  // カーソルの下にある場所を動かさない
  view.x = zoom === 1 ? 0 : x - ((x - view.x) * zoom) / view.zoom;
  view.y = zoom === 1 ? 0 : y - ((y - view.y) * zoom) / view.zoom;
  view.zoom = zoom;
  place();
}, { passive: false });
$("stage").onpointerdown = (e) => $("stage").setPointerCapture(e.pointerId);
$("stage").onpointermove = (e) => {
  if (!e.buttons) return;
  view.x += e.movementX;
  view.y += e.movementY;
  place();
};
document.addEventListener("keydown", (e) => {
  if (!view) return;
  if (e.key === "Escape") closeViewer();
  else if (e.key === " ") swap();
  else if (e.key === "d" || e.key === "D") {
    $("mark").checked = !$("mark").checked;
    draw();
  } else return;
  e.preventDefault();
});

go(() => {});
