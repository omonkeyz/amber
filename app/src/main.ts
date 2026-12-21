// Amber window: ribbon, sidebar panes (files, search, bookmarks, recent), note tabs with history,
// reader, outline and backlinks. Built for huge vaults: the file tree only draws visible rows and
// only loads the pages of a folder it is showing.
import "./style.css";
import { Marked, type Tokens } from "marked";
import { fillIcons, icon } from "./icons";
import { GraphView, decodeGraph, type GraphData } from "./graphview";

type Item = { kind: "folder"; path: string; name: string; notes: number } | { kind: "note"; rel: string; name: string };
type Page = { path: string; total: number; offset: number; items: Item[]; _ms?: number };

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const esc = (s: string) => s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);
const nameOf = (rel: string) => rel.split("/").pop()!.replace(/\.md$/i, "");
const ROW = 26;
const PAGE = 500;
const IN_TAURI = "__TAURI_INTERNALS__" in window;

// ------------------------------------------------------------------ backend calls

let invokeFn: (cmd: string, args: Record<string, unknown>) => Promise<unknown>;
async function backend() {
  if (invokeFn) return invokeFn;
  if (IN_TAURI) invokeFn = (await import("@tauri-apps/api/core")).invoke;
  else invokeFn = (await import("./mock")).mockInvoke; // browser preview only
  return invokeFn;
}

async function call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  const inv = await backend();
  for (let i = 0; ; i++) {
    try {
      return (await inv(cmd, args)) as T;
    } catch (e) {
      // The index opens on a background thread; retry briefly while it starts.
      if (String(e) === "starting" && i < 300) {
        await new Promise((r) => setTimeout(r, 50));
        continue;
      }
      throw e;
    }
  }
}

let lastMs = "";
function timing(ms: number | undefined, what: string) {
  if (ms !== undefined) lastMs = `${what} ${ms < 10 ? ms.toFixed(1) : ms.toFixed(0)} ms`;
  renderPill();
}

// ------------------------------------------------------------------ saved state

const saved = {
  get<T>(k: string, d: T): T {
    try {
      const v = localStorage.getItem("amber." + k);
      return v === null ? d : (JSON.parse(v) as T);
    } catch {
      return d;
    }
  },
  set(k: string, v: unknown) {
    localStorage.setItem("amber." + k, JSON.stringify(v));
  },
};

// ------------------------------------------------------------------ file tree (virtual)

class Folder {
  total = -1;
  pages = new Map<number, Item[]>();
  private loading = new Map<number, Promise<void>>();
  constructor(public path: string, public depth: number) {}
  item(i: number): Item | undefined {
    return this.pages.get(Math.floor(i / PAGE))?.[i % PAGE];
  }
  /** Resolves once the page is really here. (Resolving early while another load was running made
   *  rebuildRows call itself forever, which froze the window at startup.) */
  load(pageNo: number): Promise<void> {
    if (this.pages.has(pageNo)) return Promise.resolve();
    let p = this.loading.get(pageNo);
    if (!p) this.loading.set(pageNo, (p = this.fetch(pageNo).finally(() => this.loading.delete(pageNo))));
    return p;
  }
  private async fetch(pageNo: number) {
    const p = await call<Page>("list_folder", { path: this.path, offset: pageNo * PAGE, limit: PAGE });
    this.total = p.total;
    this.pages.set(pageNo, p.items);
    timing(p._ms, "folder");
  }
}

const folders = new Map<string, Folder>();
const expanded = new Set<string>(saved.get<string[]>("expanded", [""]));
expanded.add("");
let rows: { f: Folder; i: number }[] = [];

function folderState(path: string, depth: number): Folder {
  let f = folders.get(path);
  if (!f) folders.set(path, (f = new Folder(path, depth)));
  return f;
}

/** Flatten the expanded folders into one row list. Unloaded rows stay as placeholders. */
function rebuildRows() {
  const out: { f: Folder; i: number }[] = [];
  const walk = (f: Folder) => {
    for (let i = 0; i < Math.max(f.total, 0); i++) {
      out.push({ f, i });
      const it = f.item(i);
      if (it?.kind === "folder" && expanded.has(it.path)) {
        const child = folderState(it.path, f.depth + 1);
        if (child.total >= 0) walk(child);
        else child.load(0).then(rebuildRows);
      }
    }
  };
  walk(folderState("", 0));
  rows = out;
  $("tree-space").style.height = `${rows.length * ROW}px`;
  renderTree();
}

let treeQueued = false;
function renderTree() {
  if (treeQueued) return;
  treeQueued = true;
  requestAnimationFrame(() => {
    treeQueued = false;
    const tree = $("tree");
    const first = Math.max(0, Math.floor(tree.scrollTop / ROW) - 10);
    const last = Math.min(rows.length, Math.ceil((tree.scrollTop + tree.clientHeight) / ROW) + 10);
    const active = tabs[activeTab]?.rel ?? "";
    const html: string[] = [];
    const need = new Map<Folder, Set<number>>();
    const chev = icon("chev");
    for (let r = first; r < last; r++) {
      const { f, i } = rows[r];
      const it = f.item(i);
      const pad = 6 + f.depth * 16;
      const top = r * ROW;
      if (!it) {
        if (!need.has(f)) need.set(f, new Set());
        need.get(f)!.add(Math.floor(i / PAGE));
        html.push(`<div class="row loading" style="top:${top}px;padding-left:${pad}px"><span class="chev"></span><span class="label">…</span></div>`);
      } else if (it.kind === "folder") {
        const open = expanded.has(it.path) ? " open" : "";
        html.push(
          `<div class="row folder${open}" data-folder="${esc(it.path)}" style="top:${top}px;padding-left:${pad}px">` +
            `<span class="chev">${chev}</span><span class="label">${esc(it.name)}</span><span class="count">${it.notes.toLocaleString()}</span></div>`,
        );
      } else {
        const act = it.rel === active ? " active" : "";
        html.push(
          `<div class="row note${act}" data-rel="${esc(it.rel)}" style="top:${top}px;padding-left:${pad + 20}px">` +
            `<span class="label">${esc(it.name)}</span></div>`,
        );
      }
    }
    $("tree-space").innerHTML = html.join("");
    for (const [f, pages] of need) for (const p of pages) f.load(p).then(rebuildRows);
  });
}

async function toggleFolder(path: string) {
  if (expanded.has(path)) expanded.delete(path);
  else {
    expanded.add(path);
    const f = folderState(path, path.split("/").length);
    if (f.total < 0) await f.load(0);
  }
  saved.set("expanded", [...expanded]);
  rebuildRows();
}

/** Expand the folders above a note and scroll it into view. */
async function reveal(rel: string) {
  const loc = await call<{ steps: { folder: string; index: number; child?: string }[] }>("locate", { rel });
  let depth = 0;
  for (const s of loc.steps) {
    await folderState(s.folder, depth).load(Math.floor(s.index / PAGE));
    if (s.child) {
      expanded.add(s.child);
      depth++;
    }
  }
  saved.set("expanded", [...expanded]);
  rebuildRows();
  const last = loc.steps[loc.steps.length - 1];
  const r = rows.findIndex((x) => x.f.path === last.folder && x.i === last.index);
  const tree = $("tree");
  if (r >= 0 && (r * ROW < tree.scrollTop || r * ROW > tree.scrollTop + tree.clientHeight - ROW)) tree.scrollTop = r * ROW - tree.clientHeight / 3;
  renderTree();
}

$("tree").addEventListener("scroll", renderTree, { passive: true });
$("tree").addEventListener("click", (ev) => {
  const row = (ev.target as HTMLElement).closest(".row") as HTMLElement | null;
  if (!row) return;
  if (row.dataset.folder !== undefined) toggleFolder(row.dataset.folder);
  else if (row.dataset.rel) open(row.dataset.rel, { newTab: ev.ctrlKey, reveal: false });
});
$("tree").addEventListener("auxclick", (ev) => {
  const row = (ev.target as HTMLElement).closest(".row.note") as HTMLElement | null;
  if (row?.dataset.rel && ev.button === 1) open(row.dataset.rel, { newTab: true, reveal: false });
});
$("collapse-all").addEventListener("click", () => {
  expanded.clear();
  expanded.add("");
  saved.set("expanded", [""]);
  $("tree").scrollTop = 0;
  rebuildRows();
});

// ------------------------------------------------------------------ tabs + history

type Tab = { rel: string | null; title: string; back: string[]; fwd: string[]; graph?: boolean };
let tabs: Tab[] = saved.get<Tab[]>("tabs", [{ rel: null, title: "New tab", back: [], fwd: [] }]);
let activeTab = Math.min(saved.get("activeTab", 0), tabs.length - 1);
if (!tabs.length) tabs = [{ rel: null, title: "New tab", back: [], fwd: [] }];

function saveTabs() {
  saved.set("tabs", tabs);
  saved.set("activeTab", activeTab);
}

function renderTabs() {
  $("tabs").innerHTML = tabs
    .map(
      (t, i) =>
        `<div class="tab${i === activeTab ? " active" : ""}" data-i="${i}" title="${esc(t.rel ?? "New tab")}">` +
        `<span class="ti">${icon(t.graph ? "graph" : t.rel ? "file" : "plus")}</span><span class="tl">${esc(t.title)}</span>` +
        `<span class="tx" data-close="${i}">${icon("x")}</span></div>`,
    )
    .join("");
  const t = tabs[activeTab];
  $<HTMLButtonElement>("nav-back").disabled = !t.back.length;
  $<HTMLButtonElement>("nav-fwd").disabled = !t.fwd.length;
}

$("tabs").addEventListener("click", (ev) => {
  const el = ev.target as HTMLElement;
  const close = el.closest("[data-close]") as HTMLElement | null;
  if (close) return closeTab(Number(close.dataset.close));
  const tab = el.closest(".tab") as HTMLElement | null;
  if (tab) showTab(Number(tab.dataset.i));
});
$("tabs").addEventListener("auxclick", (ev) => {
  const tab = (ev.target as HTMLElement).closest(".tab") as HTMLElement | null;
  if (tab && ev.button === 1) closeTab(Number(tab.dataset.i));
});

function newTab() {
  tabs.push({ rel: null, title: "New tab", back: [], fwd: [] });
  showTab(tabs.length - 1);
}
function closeTab(i: number) {
  // A normal-sized graph stays drawn, so opening it again is instant; a huge one is freed.
  if (tabs[i]?.graph && gv && gv.size > GRAPH_KEEP) {
    gv.kill();
    gv = null;
    $("graph").innerHTML = "";
  }
  tabs.splice(i, 1);
  if (!tabs.length) tabs.push({ rel: null, title: "New tab", back: [], fwd: [] });
  showTab(Math.min(i <= activeTab ? Math.max(activeTab - 1, 0) : activeTab, tabs.length - 1));
}
function showTab(i: number) {
  activeTab = i;
  const t = tabs[i];
  saveTabs();
  renderTabs();
  if (t.graph) showGraph();
  else if (t.rel) render(t.rel, true);
  else showEmpty();
}

// ------------------------------------------------------------------ graph view

const GRAPH_KEEP = 20000; // graphs up to this many notes are drawn ahead and kept
let gv: GraphView | null = null;
let graphStale = false;
function leaveGraph() {
  if (gv && !$("graph").classList.contains("asleep")) gv.hide();
  $("graph").classList.add("asleep");
  $("center").classList.remove("graph-mode");
}
function graphView(): GraphView {
  $("graph").hidden = false; // `asleep` hides it; it needs a size to be drawn
  return (gv ??= new GraphView(
    $("graph"),
    async (maxNodes) => {
      const t0 = performance.now();
      const d = await call<ArrayBuffer | GraphData>("graph", { maxNodes });
      if (tabs[activeTab].graph) timing(performance.now() - t0, "graph");
      return d instanceof ArrayBuffer ? decodeGraph(d) : d;
    },
    (rel, newTab) => open(rel, { newTab }),
    (st) => saved.set("graph", st),
    saved.get("graph", {}),
    vault.read_only,
  ));
}
function showGraph() {
  ++renderSeq;
  $("empty").hidden = true;
  $("note").hidden = true;
  $("center").scrollTop = 0;
  $("center").classList.add("graph-mode");
  $("graph").classList.remove("asleep");
  $("view-title").textContent = "Graph view";
  $("outline").innerHTML = `<div class="muted">Hover a note to see its links; click to open it in a new tab (Ctrl click: this tab).</div>`;
  $("backlinks-label").textContent = "Backlinks";
  $("backlinks").innerHTML = "";
  $("star").classList.remove("on");
  graphShown = graphView().show();
  if (graphStale) {
    // Show what is there now, then bring it up to date once it is on screen.
    graphStale = false;
    graphShown.then(() => setTimeout(() => gv?.reload(), 50));
  }
}

/** Draw the graph out of sight once the user has paused, so opening it takes no time. */
let lastInput = 0;
for (const ev of ["keydown", "pointerdown", "wheel"]) window.addEventListener(ev, () => (lastInput = performance.now()), { capture: true, passive: true });
function prepareGraph() {
  if (gv || (stats?.notes ?? 0) > GRAPH_KEEP) return;
  if (performance.now() - lastInput < 1500) return void setTimeout(prepareGraph, 500);
  requestIdleCallback(() => {
    if (gv) return;
    $("graph").classList.add("asleep");
    graphView().prepare().catch(() => {});
  });
}
let graphShown: Promise<void> = Promise.resolve();
function openGraph() {
  const i = tabs.findIndex((t) => t.graph);
  if (i >= 0) return showTab(i);
  tabs.push({ rel: null, title: "Graph view", back: [], fwd: [], graph: true });
  showTab(tabs.length - 1);
}

/** Open a note in the current tab (with history) or a new tab. */
async function open(rel: string, opts: { newTab?: boolean; reveal?: boolean } = {}) {
  if (opts.newTab || tabs[activeTab].graph) tabs.push({ rel: null, title: nameOf(rel), back: [], fwd: [] }), (activeTab = tabs.length - 1);
  leaveGraph();
  const t = tabs[activeTab];
  if (t.rel && t.rel !== rel) {
    t.back.push(t.rel);
    t.fwd = [];
  }
  t.rel = rel;
  t.title = nameOf(rel);
  saveTabs();
  renderTabs();
  await render(rel, opts.reveal ?? true);
}

function go(dir: "back" | "fwd") {
  const t = tabs[activeTab];
  const from = dir === "back" ? t.back : t.fwd;
  const to = dir === "back" ? t.fwd : t.back;
  const rel = from.pop();
  if (!rel) return;
  if (t.rel) to.push(t.rel);
  t.rel = rel;
  t.title = nameOf(rel);
  saveTabs();
  renderTabs();
  leaveGraph();
  render(rel, true);
}
$("nav-back").addEventListener("click", () => go("back"));
$("nav-fwd").addEventListener("click", () => go("fwd"));
$("new-tab").addEventListener("click", newTab);

// ------------------------------------------------------------------ reader

type Note = { rel: string; path: string; title: string; text: string; truncated: boolean; chars: number; size: number; tags: string[]; outline: [number, string][]; _ms?: number };

const marked = new Marked({ gfm: true });
marked.use({
  // Raw HTML in notes is shown as text, never run: vaults hold pasted web content.
  renderer: {
    html(token: Tokens.HTML | Tokens.Tag) {
      return esc(token.text);
    },
    link(token: Tokens.Link) {
      return `<a data-href="${esc(token.href)}" title="${esc(token.href)}">${this.parser.parseInline(token.tokens)}</a>`;
    },
    image(token: Tokens.Image) {
      return `<span class="muted">[image: ${esc(token.text || token.href)}]</span>`;
    },
  },
  extensions: [
    {
      name: "wikilink",
      level: "inline",
      start(src: string) {
        const i = src.search(/!?\[\[/);
        return i < 0 ? undefined : i;
      },
      tokenizer(src: string) {
        const m = /^!?\[\[([^\[\]\n]+?)\]\]/.exec(src);
        if (!m) return undefined;
        const [target, alias] = m[1].replace(/\\\|/g, "|").split("|", 2);
        return { type: "wikilink", raw: m[0], target: target.trim(), text: (alias ?? target).trim() };
      },
      renderer(token) {
        return `<span class="wikilink" data-target="${esc(token.target)}">${esc(token.text)}</span>`;
      },
    },
  ],
});

function stripFrontmatter(text: string): string {
  if (!text.startsWith("---")) return text;
  const end = text.indexOf("\n---", 3);
  return end < 0 ? text : text.slice(text.indexOf("\n", end + 1) + 1);
}

/** Obsidian callouts: a quote starting with [!type] Title becomes a titled box. */
function styleCallouts(root: HTMLElement) {
  root.querySelectorAll("blockquote").forEach((bq) => {
    const p = bq.querySelector("p");
    const m = p && /^\[!(\w+)\][+-]?\s*([^\n]*)/.exec(p.textContent ?? "");
    if (!p || !m) return;
    const kind = m[1].toLowerCase();
    bq.classList.add("callout", `co-${kind}`);
    p.innerHTML = p.innerHTML.replace(/^\[!\w+\][+-]?\s*/, "");
    const title = document.createElement("div");
    title.className = "co-title";
    title.textContent = m[2] && !p.textContent!.startsWith(m[2]) ? m[2] : kind.charAt(0).toUpperCase() + kind.slice(1);
    bq.prepend(title);
  });
}

/** Link text without the brackets: [[Note|Alias]] -> Alias, for snippets. */
const plainLinks = (s: string) => s.replace(/!?\[\[([^\]|]+)\|?([^\]]*)\]\]/g, (_, a, b) => b || a);

/** Split Markdown at blank lines outside code blocks into pieces of about `size` characters. */
function chunkMarkdown(md: string, size: number): string[] {
  const out: string[] = [];
  let start = 0, fence = false, lastBreak = -1;
  for (let i = 0, lineStart = 0; i <= md.length; i++) {
    if (i === md.length || md[i] === "\n") {
      const line = md.slice(lineStart, i);
      if (/^\s*(```|~~~)/.test(line)) fence = !fence;
      else if (!fence && line.trim() === "") lastBreak = i;
      lineStart = i + 1;
      if (i - start >= size && lastBreak > start) {
        out.push(md.slice(start, lastBreak));
        start = lastBreak;
      }
    }
  }
  out.push(md.slice(start));
  return out;
}

/** Draw the first part of a note at once and the rest in small pieces, so long notes appear instantly. */
function renderMarkdown(body: string, seq: number) {
  const el = $("note-body");
  const parts = body.length > 24_000 ? chunkMarkdown(body, 16_000) : [body];
  el.innerHTML = marked.parse(parts[0]) as string;
  styleCallouts(el);
  let i = 1;
  const next = () => {
    if (seq !== renderSeq || i >= parts.length) return;
    const holder = document.createElement("div");
    holder.innerHTML = marked.parse(parts[i++]) as string;
    styleCallouts(holder);
    el.append(...holder.childNodes);
    setTimeout(next, 0);
  };
  if (parts.length > 1) setTimeout(next, 0);
}

/** Very large notes: plain text, top part at once, the rest streamed in behind it. */
function renderPlain(rel: string, body: string, n: Note, seq: number) {
  const el = $("note-body");
  const mb = (n.size / 1048576).toFixed(1);
  el.innerHTML = `<div class="notice">Large note (${mb} MB) shown as plain text.</div>`;
  const pieces: string[] = [];
  for (let i = 0; i < body.length; i += 32_000) pieces.push(body.slice(i, i + 32_000));
  const add = (t: string) => {
    const pre = document.createElement("pre");
    pre.className = "plain";
    pre.textContent = t;
    el.append(pre);
  };
  add(pieces.shift() ?? "");
  let fetched = n.text.length;
  const step = async () => {
    if (seq !== renderSeq) return;
    if (pieces.length) {
      add(pieces.shift()!);
      return void setTimeout(step, 0);
    }
    if (n.truncated && fetched < n.chars) {
      const r = await call<{ text: string }>("note_slice", { rel, start: fetched, len: 1 << 20 });
      if (seq !== renderSeq || !r.text) return;
      fetched += r.text.length;
      for (let i = 0; i < r.text.length; i += 32_000) pieces.push(r.text.slice(i, i + 32_000));
      setTimeout(step, 0);
    }
  };
  setTimeout(step, 0);
}

function showEmpty() {
  leaveGraph();
  $("empty").hidden = false;
  $("note").hidden = true;
  $("view-title").textContent = "";
  $("outline").innerHTML = `<div class="muted">No note open</div>`;
  $("backlinks").innerHTML = `<div class="muted">No note open</div>`;
  $("backlinks-label").textContent = "Backlinks";
  $("star").classList.remove("on");
  renderTree();
}

let renderSeq = 0;
async function render(rel: string, revealInTree: boolean) {
  const seq = ++renderSeq;
  let n: Note;
  try {
    n = await call<Note>("note", { rel });
  } catch (e) {
    if (seq === renderSeq) {
      leaveGraph();
      $("view-title").textContent = rel.replace(/\.md$/i, "");
      for (const id of ["crumbs", "note-tags", "outline", "backlinks"]) $(id).innerHTML = "";
      $("backlinks-label").textContent = "Backlinks";
      $("empty").hidden = true;
      $("note").hidden = false;
      $("note-title").textContent = nameOf(rel);
      $("note-body").innerHTML = `<div class="notice">${esc(String(e))}</div>`;
    }
    return;
  }
  if (seq !== renderSeq) return;
  leaveGraph();
  $("empty").hidden = true;
  $("note").hidden = false;
  $("view-title").textContent = rel.replace(/\.md$/i, "");
  $("crumbs").textContent = rel.split("/").slice(0, -1).join("  /  ");
  $("note-title").textContent = n.title;
  $("note-tags").innerHTML = n.tags.map((t) => `<span class="tag">#${esc(t)}</span>`).join("");
  $("star").classList.toggle("on", bookmarks.includes(rel));
  const body = stripFrontmatter(n.text).replace(/^\s*#\s+.+\n/, ""); // the title is shown above
  const t0 = performance.now();
  if (n.truncated || body.length > 300_000) {
    renderPlain(rel, body, n, seq);
  } else {
    renderMarkdown(body, seq);
  }
  timing((n._ms ?? 0) + (performance.now() - t0), "open");
  $("center").scrollTop = 0;
  renderTree();

  const outline = n.outline.filter(([lvl, t], i) => !(i === 0 && lvl === 1 && t === n.title));
  $("outline").innerHTML = outline.length
    ? outline.map(([lvl, t], i) => `<a data-h="${i}" style="padding-left:${6 + (lvl - 1) * 12}px">${esc(t)}</a>`).join("")
    : `<div class="muted">No headings</div>`;
  $("outline").onclick = (ev) => {
    const a = (ev.target as HTMLElement).closest("a");
    const heads = [...$("note-body").querySelectorAll("h1,h2,h3,h4,h5,h6")];
    if (a) heads[Number(a.dataset.h)]?.scrollIntoView({ behavior: "smooth", block: "start" });
  };
  loadBacklinks(rel, seq);
  if (revealInTree && !$("app").classList.contains("no-left")) reveal(rel).catch(() => {});
}

async function loadBacklinks(rel: string, seq: number) {
  $("backlinks").innerHTML = `<div class="muted">Loading…</div>`;
  const b = await call<{ notes: number; backlinks: { rel: string; line: number; text: string }[] }>("backlinks", { rel });
  if (seq !== renderSeq) return;
  $("backlinks-label").textContent = `Backlinks · ${b.notes}`;
  $("backlinks").innerHTML = b.backlinks.length
    ? b.backlinks.map((x) => `<div class="bl" data-rel="${esc(x.rel)}"><div class="t">${esc(nameOf(x.rel))}</div><div class="s">${esc(plainLinks(x.text))}</div></div>`).join("")
    : `<div class="muted">No notes link here</div>`;
}

function listClick(el: HTMLElement, ev: MouseEvent) {
  const item = (ev.target as HTMLElement).closest("[data-rel]") as HTMLElement | null;
  if (item?.dataset.rel) open(item.dataset.rel, { newTab: ev.ctrlKey || ev.button === 1 });
  void el;
}
for (const id of ["backlinks", "side-results", "bookmark-list", "recent-list"]) {
  $(id).addEventListener("click", (ev) => listClick($(id), ev));
  $(id).addEventListener("auxclick", (ev) => listClick($(id), ev));
}

async function followLink(ev: MouseEvent) {
  const wl = (ev.target as HTMLElement).closest(".wikilink, a[data-href]") as HTMLElement | null;
  if (!wl) return;
  ev.preventDefault(); // the window itself never leaves Amber
  const href = wl.dataset.href ?? "";
  if (/^(https?|mailto):/i.test(href)) return void call("open_url", { url: href }).catch(() => wl.classList.add("missing"));
  let target = wl.dataset.target ?? href;
  if (!wl.dataset.target) {
    // An ordinary Markdown link to another note, such as [plan](../Old%20plan.md)
    try { target = decodeURIComponent(href); } catch { /* keep it as written */ }
    target = target.replace(/^(\.{0,2}\/)+/, "");
  }
  if (!target || target.startsWith("#")) return;
  const r = await call<{ rel: string | null }>("resolve_link", { target, from: tabs[activeTab].rel ?? "" });
  if (r.rel) open(r.rel, { newTab: ev.ctrlKey || ev.button === 1 });
  else wl.classList.add("missing");
}
$("note-body").addEventListener("click", followLink);
$("note-body").addEventListener("auxclick", (ev) => { if (ev.button === 1) followLink(ev); });

// ------------------------------------------------------------------ bookmarks

let bookmarks: string[] = saved.get("bookmarks", []);
function renderBookmarks() {
  $("bookmark-list").innerHTML = bookmarks.length
    ? bookmarks.map((r) => `<div class="res" data-rel="${esc(r)}"><div class="t">${esc(nameOf(r))}</div><div class="p">${esc(r)}</div></div>`).join("")
    : `<div class="muted">No bookmarks yet. Open a note and press the bookmark button at the top right.</div>`;
}
$("star").addEventListener("click", () => {
  const rel = tabs[activeTab].rel;
  if (!rel) return;
  bookmarks = bookmarks.includes(rel) ? bookmarks.filter((b) => b !== rel) : [rel, ...bookmarks];
  saved.set("bookmarks", bookmarks);
  $("star").classList.toggle("on", bookmarks.includes(rel));
  renderBookmarks();
});

// ------------------------------------------------------------------ sidebar panes

function showPane(name: string) {
  $("app").classList.remove("no-left");
  document.querySelectorAll<HTMLElement>(".tab-ib").forEach((b) => b.classList.toggle("active", b.dataset.pane === name));
  for (const p of ["files", "search", "bookmarks", "recent"]) $(`pane-${p}`).hidden = p !== name;
  saved.set("pane", name);
  if (name === "files") renderTree();
  if (name === "search") $("side-search").focus();
  if (name === "bookmarks") renderBookmarks();
  if (name === "recent") loadRecent();
}
document.querySelectorAll<HTMLElement>(".tab-ib").forEach((b) => b.addEventListener("click", () => showPane(b.dataset.pane!)));
$("rb-toggle-left").addEventListener("click", () => {
  $("app").classList.toggle("no-left");
  saved.set("noLeft", $("app").classList.contains("no-left"));
  renderTree();
});
$("toggle-right").addEventListener("click", () => {
  $("app").classList.toggle("no-right");
  saved.set("noRight", $("app").classList.contains("no-right"));
});

async function loadRecent() {
  const r = await call<{ items: { rel: string; title: string; hours_ago: number }[] }>("recent", { days: 3 });
  $("recent-list").innerHTML = r.items.length
    ? r.items
        .map((x) => {
          const ago = x.hours_ago < 1 ? `${Math.round(x.hours_ago * 60)} min ago` : x.hours_ago < 48 ? `${Math.round(x.hours_ago)} h ago` : `${Math.round(x.hours_ago / 24)} days ago`;
          return `<div class="res" data-rel="${esc(x.rel)}"><div class="t">${esc(x.title)}</div><div class="p">${ago} · ${esc(x.rel)}</div></div>`;
        })
        .join("")
    : `<div class="muted">Nothing changed in the last 3 days</div>`;
}

/** Search on every keystroke without a delay: while one search runs, only the newest text waits. */
function latest(run: () => Promise<void>) {
  let running = false, again = false;
  const go = async () => {
    if (running) return void (again = true);
    running = true;
    try {
      do {
        again = false;
        await run().catch(() => {});
      } while (again);
    } finally {
      running = false;
    }
  };
  return go;
}

function highlight(text: string, words: string[]) {
  let h = esc(text);
  for (const w of words) if (w.length > 1) h = h.replace(new RegExp(`(${w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")})`, "ig"), "<b>$1</b>");
  return h;
}

// Sidebar search: plain words rank notes by topic; "quoted text" finds that exact text.
let sideSeq = 0;
let caseOn = false;
async function sideSearch() {
  const q = $<HTMLInputElement>("side-search").value.trim();
  const seq = ++sideSeq;
  if (!q) {
    $("side-results").innerHTML = "";
    $("side-search-meta").textContent = "";
    return;
  }
  const exact = /^".+"$/.test(q);
  if (exact) {
    const pattern = q.slice(1, -1);
    const r = await call<{ files: number; matches: { rel: string; line: number; text: string }[]; _ms: number }>("grep", { pattern, caseSensitive: caseOn });
    if (seq !== sideSeq) return;
    $("side-search-meta").textContent = `${r.files.toLocaleString()} notes contain this text · ${r._ms.toFixed(1)} ms`;
    $("side-results").innerHTML = r.matches
      .map((m) => `<div class="res" data-rel="${esc(m.rel)}"><div class="t">${esc(nameOf(m.rel))} <span class="p">line ${m.line}</span></div><div class="s">${highlight(m.text, [pattern])}</div></div>`)
      .join("") || `<div class="muted">No matches found.</div>`;
    timing(r._ms, "grep");
    return;
  }
  const r = await call<{ hits: { rel: string; title: string; summary: string }[]; _ms: number }>("search", { q, names: false });
  if (seq !== sideSeq) return;
  const words = q.toLowerCase().split(/\s+/);
  $("side-search-meta").textContent = `${r.hits.length} best notes · ${r._ms.toFixed(1)} ms · use "quotes" for exact text`;
  $("side-results").innerHTML = r.hits
    .map((h) => `<div class="res" data-rel="${esc(h.rel)}"><div class="t">${highlight(h.title, words)}</div><div class="p">${esc(h.rel)}</div><div class="s">${highlight(h.summary.replace(/\n/g, " "), words)}</div></div>`)
    .join("") || `<div class="muted">No matches found.</div>`;
  timing(r._ms, "search");
}
$("side-search").addEventListener("input", latest(sideSearch));
$("case-btn").addEventListener("click", () => {
  caseOn = !caseOn;
  $("case-btn").classList.toggle("on", caseOn);
  sideSearch();
});

// ------------------------------------------------------------------ quick switcher

let results: string[] = [];
let sel = 0;
let palSeq = 0;

function openPalette() {
  $("palette").hidden = false;
  const inp = $<HTMLInputElement>("palette-input");
  inp.value = "";
  inp.focus();
  results = [];
  $("palette-results").innerHTML = `<div class="muted" style="padding:10px">Type a name or a topic</div>`;
  $("palette-ms").textContent = "";
}
const closePalette = () => ($("palette").hidden = true);

async function palSearch(q: string) {
  const seq = ++palSeq;
  if (!q.trim()) return;
  const t0 = performance.now();
  const r = await call<{ hits: { rel: string; title: string; summary: string }[]; names: { rel: string }[]; _ms: number }>("search", { q });
  if (seq !== palSeq) return;
  const words = q.toLowerCase().split(/\s+/).filter(Boolean);
  const seen = new Set<string>();
  results = [];
  const html: string[] = [];
  const add = (rel: string, title: string, summary: string) => {
    if (seen.has(rel)) return;
    seen.add(rel);
    html.push(`<div class="pr" data-i="${results.length}"><div class="t">${highlight(title, words)}</div><div class="p">${esc(rel)}</div>${summary ? `<div class="s">${esc(summary)}</div>` : ""}</div>`);
    results.push(rel);
  };
  if (r.names.length) html.push(`<div class="pr-group">Names</div>`);
  for (const n of r.names) add(n.rel, nameOf(n.rel), "");
  if (r.hits.length) html.push(`<div class="pr-group">Topics</div>`);
  for (const h of r.hits) add(h.rel, h.title, h.summary.replace(/\n/g, " "));
  $("palette-results").innerHTML = html.join("") || `<div class="muted" style="padding:10px">No matches</div>`;
  sel = 0;
  markSel();
  $("palette-ms").textContent = `${r._ms.toFixed(1)} ms in Amber · ${(performance.now() - t0).toFixed(0)} ms total`;
  timing(r._ms, "search");
}
function markSel() {
  document.querySelectorAll(".pr").forEach((el) => el.classList.toggle("sel", Number((el as HTMLElement).dataset.i) === sel));
  document.querySelector(".pr.sel")?.scrollIntoView({ block: "nearest" });
}
$("palette-input").addEventListener("input", latest(() => palSearch($<HTMLInputElement>("palette-input").value)));
$("palette-input").addEventListener("keydown", (ev) => {
  if (ev.key === "ArrowDown") { sel = Math.min(sel + 1, results.length - 1); markSel(); ev.preventDefault(); }
  else if (ev.key === "ArrowUp") { sel = Math.max(sel - 1, 0); markSel(); ev.preventDefault(); }
  else if (ev.key === "Enter" && results[sel]) { closePalette(); open(results[sel], { newTab: ev.ctrlKey }); }
  else if (ev.key === "Escape") closePalette();
});
$("palette-results").addEventListener("click", (ev) => {
  const el = (ev.target as HTMLElement).closest(".pr") as HTMLElement | null;
  if (el) { closePalette(); open(results[Number(el.dataset.i)], { newTab: ev.ctrlKey }); }
});
$("palette").addEventListener("mousedown", (ev) => { if (ev.target === $("palette")) closePalette(); });
$("rb-switcher").addEventListener("click", openPalette);
$("rb-graph").addEventListener("click", openGraph);
$("ea-graph").addEventListener("click", openGraph);
$("ea-switch").addEventListener("click", openPalette);
$("ea-search").addEventListener("click", () => showPane("search"));
$("ea-recent").addEventListener("click", () => showPane("recent"));

window.addEventListener("keydown", (ev) => {
  const ctrl = ev.ctrlKey || ev.metaKey;
  const k = ev.key.toLowerCase();
  if (ctrl && ev.shiftKey && k === "f") { ev.preventDefault(); showPane("search"); }
  else if (ctrl && (k === "o" || k === "k" || k === "p")) { ev.preventDefault(); openPalette(); }
  else if (ctrl && k === "t") { ev.preventDefault(); newTab(); }
  else if (ctrl && k === "g") { ev.preventDefault(); openGraph(); }
  else if (ctrl && k === "w") { ev.preventDefault(); closeTab(activeTab); }
  else if (ev.altKey && ev.key === "ArrowLeft") go("back");
  else if (ev.altKey && ev.key === "ArrowRight") go("fwd");
  else if (ev.key === "Escape") $("stats-pop").hidden = true;
});

// ------------------------------------------------------------------ status

type Stats = { notes: number; folders: number; indexed_at: number; vault_online: boolean };
let stats: Stats | null = null;
let indexMsg = "Opening index…";
let busy = true;

function renderPill() {
  const offline = stats && !stats.vault_online ? `<span>· vault folder not reachable, showing the last index</span>` : "";
  $("status-pill").innerHTML = `<span>${esc(indexMsg)}</span>${lastMs ? `<span>· ${esc(lastMs)}</span>` : ""}${offline}`;
}

async function refreshStats() {
  stats = await call<Stats>("stats");
  $("vault-count").textContent = `${stats.notes.toLocaleString()} notes`;
  if (!busy) indexMsg = `${stats.notes.toLocaleString()} notes`;
  renderPill();
}

$("stats-btn").addEventListener("click", async () => {
  const pop = $("stats-pop");
  if (!pop.hidden) return void (pop.hidden = true);
  await refreshStats();
  const s = stats!;
  pop.innerHTML =
    `<div><b>${s.notes.toLocaleString()}</b> notes in <b>${s.folders.toLocaleString()}</b> folders</div>` +
    `<div>Index updated ${new Date(s.indexed_at * 1000).toLocaleTimeString()}</div>` +
    `<div>${s.vault_online ? "Vault folder is reachable" : "Vault folder is not reachable: showing the last index"}</div>` +
    `<div>Last query: ${esc(lastMs || "–")}</div>`;
  pop.hidden = false;
});

// ------------------------------------------------------------------ window + events (app only)

async function wireApp() {
  if (!IN_TAURI) {
    busy = false;
    indexMsg = "Preview with sample data";
    document.querySelector(".winctl")?.remove();
    return;
  }
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  const { listen } = await import("@tauri-apps/api/event");
  const w = getCurrentWindow();
  $("w-min").addEventListener("click", () => w.minimize());
  $("w-max").addEventListener("click", () => w.toggleMaximize());
  $("w-close").addEventListener("click", () => w.close());
  type Update = { added: number; changed: number; removed: number; seconds: number };
  const onUpdated = async (s: Update) => {
    const n = s.added + s.changed + s.removed;
    busy = false;
    bench.indexed = true;
    if (n) {
      indexMsg = `Indexed ${n.toLocaleString()} changes in ${s.seconds.toFixed(1)} s`;
      folders.clear(); // folder contents changed: reload what is visible
      await folderState("", 0).load(0);
      rebuildRows();
    }
    await refreshStats();
    if (n) setTimeout(() => refreshStats(), 4000);
  };
  const onGraph = () => {
    bench.graphReady = true;
    if (!gv) return prepareGraph();
    if (tabs[activeTab].graph) gv.reload();
    else graphStale = true;
  };
  const onSearchReady = () => {
    bench.searchReady = true;
    if (busy) { busy = false; refreshStats(); }
  };
  const onError = (e: string) => {
    busy = false;
    indexMsg = `Index error: ${e}`;
    renderPill();
  };
  await Promise.all([
    listen<boolean>("index-busy", (e) => {
      busy = e.payload;
      if (busy) indexMsg = "Checking for changes…";
      renderPill();
    }),
    listen<Update>("index-updated", (e) => onUpdated(e.payload)),
    listen("graph-ready", onGraph),
    listen("index-search-ready", onSearchReady),
    listen<string>("index-error", (e) => onError(e.payload)),
  ]);
  // A small vault is indexed before this window is listening: catch up on what already happened.
  const p = await call<{ updated: Update | null; search_ready: boolean; graph_ready: boolean; error: string | null }>("index_progress");
  if (p.error) onError(p.error);
  if (p.updated && !bench.indexed) await onUpdated(p.updated);
  if (p.search_ready) onSearchReady();
  if (p.graph_ready && !bench.graphReady) onGraph();
}

// ------------------------------------------------------------------ start

type VaultInfo = { configured: boolean; path: string; name: string; read_only: string[] };
let vault: VaultInfo = { configured: true, path: "", name: "", read_only: [] };
async function pickVault() {
  $("welcome-error").textContent = "";
  try {
    await call<boolean>("pick_vault"); // starts Amber again when a folder is chosen
  } catch (e) {
    $("welcome-error").textContent = String(e);
  }
}
$("welcome-pick").addEventListener("click", pickVault);
$("vault-pick").addEventListener("click", pickVault);

async function start() {
  fillIcons();
  vault = await call<VaultInfo>("vault_info");
  if (!vault.configured) {
    $("welcome").hidden = false;
    await wireApp();
    return;
  }
  $("vault-name").textContent = vault.name;
  $("vault-pick").title = `${vault.path}\nClick to open another vault`;
  // Tabs and open folders belong to one vault.
  if (saved.get("vault", vault.path) !== vault.path) {
    tabs = [{ rel: null, title: "New tab", back: [], fwd: [] }];
    activeTab = 0;
    expanded.clear();
    expanded.add("");
    saved.set("expanded", [""]);
    bookmarks = [];
    saved.set("bookmarks", bookmarks);
  }
  saved.set("vault", vault.path);
  if (saved.get("noLeft", false)) $("app").classList.add("no-left");
  if (saved.get("noRight", false)) $("app").classList.add("no-right");
  await wireApp();
  renderPill();
  renderTabs();
  showPane(saved.get("pane", "files"));
  await folderState("", 0).load(0);
  rebuildRows();
  refreshStats();
  showTab(activeTab);
  bench.ready = true;
}

// Hooks for speed tests, driven over the WebView debugging port.
const bench = {
  ready: false,
  indexed: !IN_TAURI,
  searchReady: !IN_TAURI,
  graphReady: !IN_TAURI,
  /** Is the graph already drawn out of sight? */
  graphPrepared: () => (gv?.size ?? 0) > 0,
  /** Throw the drawn graph away, to time opening it from nothing. */
  dropGraph() {
    gv?.kill();
    gv = null;
    $("graph").innerHTML = "";
  },
  async open(rel: string) {
    await open(rel, { reveal: false });
  },
  async search(q: string) {
    // Returns when the results are in the page (the test then waits for the paint).
    $<HTMLInputElement>("side-search").value = q;
    const t0 = performance.now();
    await sideSearch();
    return { results: document.querySelectorAll("#side-results .res").length, inDom: performance.now() - t0 };
  },
  backlinks: (rel: string) => call<{ links: number }>("backlinks", { rel }),
  async graph() {
    openGraph();
    await graphShown;
    return document.querySelector(".gv-info")?.textContent ?? "";
  },
};
(window as unknown as { __amber: typeof bench }).__amber = bench;
start();
