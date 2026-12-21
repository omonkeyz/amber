// Graph view: every note as a dot, every [[link]] as a line, laid out by a force simulation that
// runs in a Web Worker. Drawn with WebGL (sigma), so tens of thousands of notes stay smooth.
import Graph from "graphology";
import Sigma from "sigma";
import FA2Layout from "graphology-layout-forceatlas2/worker";
import forceAtlas2 from "graphology-layout-forceatlas2";

export type GraphData = {
  rels: string[];
  group: ArrayLike<number>; // per note: index into groups
  degree: ArrayLike<number>;
  edges: ArrayLike<number>; // flat pairs of note positions, each pair once
  groups: string[];
  total_nodes: number;
  total_edges: number;
};

/** Read the compact block made by Graph::to_bytes (src/graph.rs). */
export function decodeGraph(b: ArrayBuffer): GraphData {
  const headLen = new DataView(b).getUint32(0, true);
  const text = new TextDecoder();
  const h = JSON.parse(text.decode(new Uint8Array(b, 4, headLen))) as { nodes: number; links: number; groups: string[]; total_nodes: number; total_edges: number };
  let at = 4 + headLen;
  const take = (n: number) => { const a = new Uint32Array(b, at, n); at += n * 4; return a; };
  const group = take(h.nodes), degree = take(h.nodes), edges = take(h.links * 2);
  const rels = h.nodes ? text.decode(new Uint8Array(b, at)).split("\n") : [];
  return { rels, group, degree, edges, groups: h.groups, total_nodes: h.total_nodes, total_edges: h.total_edges };
}

const titleOf = (rel: string) => rel.slice(rel.lastIndexOf("/") + 1).replace(/\.md$/, "");

function same(a: ArrayLike<number>, b: ArrayLike<number>) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

type Settings = {
  search: string; orphans: boolean; copies: boolean; maxNodes: number;
  colorGroups: boolean; nodeSize: number; linkAlpha: number; labels: number;
  gravity: number; scaling: number; open: Record<string, boolean>;
};
const DEFAULTS: Settings = {
  search: "", orphans: true, copies: false, maxNodes: 20000,
  colorGroups: false, nodeSize: 1, linkAlpha: 0.3, labels: 0.5,
  gravity: 1, scaling: 1, open: { Filters: true },
};

// Muted colours that sit well on dark grey; amber first.
const PALETTE = ["#f6a821", "#7aa2f7", "#9ece6a", "#bb9af7", "#7dcfff", "#e0af68", "#f7768e", "#73daca",
  "#c0caf5", "#ff9e64", "#2ac3de", "#b4f9f8", "#a9b1d6", "#db4b4b", "#41a6b5", "#d4a373"];
const NODE_GREY = "#a3a3a3";

/** Link colour as a solid grey blended over the background (WebGL lines ignore alpha well). */
function linkColor(alpha: number) {
  const c = Math.round(0x1e + (0xa0 - 0x1e) * alpha).toString(16).padStart(2, "0");
  return `#${c}${c}${c}`;
}

const esc = (s: string) => s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);

export class GraphView {
  private sigma?: Sigma;
  private graph?: Graph;
  private layout?: FA2Layout;
  private stopTimer = 0;
  private hovered: string | null = null;
  private neighbors = new Set<string>();
  private s: Settings;
  private data?: GraphData;

  constructor(
    private root: HTMLElement,
    private load: (maxNodes: number) => Promise<GraphData>,
    private openNote: (rel: string, newTab: boolean) => void,
    private save: (s: Settings) => void,
    saved: Partial<Settings>,
    private copyFolders: string[] = [],
  ) {
    this.s = { ...DEFAULTS, ...saved, open: { ...DEFAULTS.open, ...(saved.open ?? {}) } };
    root.innerHTML = `<div class="gv-canvas"></div><div class="gv-panel"></div><div class="gv-info"></div>`;
    this.renderPanel();
  }

  private get canvas() { return this.root.querySelector(".gv-canvas") as HTMLElement; }
  private info(text: string) { (this.root.querySelector(".gv-info") as HTMLElement).textContent = text; }

  private loadMs = 0;
  private visible = false;
  private settled = false;

  /** Fetch and draw the graph without showing it or moving anything, so opening it is instant. */
  async prepare() {
    if (this.sigma) return;
    await this.fetch();
    if (!this.sigma) this.build();
  }

  /** The view is on screen: draw it now if that has not happened yet, then let it settle. */
  async show() {
    this.visible = true;
    if (!this.sigma) {
      if (!this.data) this.info("Loading links…");
      await this.prepare();
    } else {
      this.sigma.resize();
      this.sigma.scheduleRender();
    }
    if (this.visible && !this.settled && !this.layout?.isRunning()) this.startLayout();
  }

  /** Another tab is in front: stop moving, keep the drawing. */
  hide() {
    this.visible = false;
    clearTimeout(this.stopTimer);
    this.layout?.stop();
  }

  /** The vault changed: redraw only if the graph did, with every note staying where it was. */
  async reload() {
    const old = this.data;
    await this.fetch();
    const d = this.data!;
    if (old && same(old.edges, d.edges) && old.rels.length === d.rels.length && old.rels.every((r, i) => r === d.rels[i])) return;
    this.build();
    if (this.visible) this.startLayout();
  }

  get size() { return this.graph?.order ?? 0; }

  private async fetch() {
    const t0 = performance.now();
    this.data = await this.load(this.s.maxNodes);
    this.loadMs = performance.now() - t0;
  }

  private build() {
    const d = this.data!;
    const before = this.graph;
    this.stopWorker();
    this.hovered = null;
    this.neighbors.clear();
    this.settled = false;
    const g = new Graph({ type: "directed", multi: false, allowSelfLoops: false });
    const q = this.s.search.trim().toLowerCase();
    const count = d.rels.length;
    const keep = new Uint8Array(count);
    // Start each folder in its own wedge of a circle so the layout settles quickly into clusters.
    const n = d.groups.length || 1;
    for (let i = 0; i < count; i++) {
      const rel = d.rels[i], grp = d.group[i], deg = d.degree[i];
      if (!((this.s.orphans || deg > 0) && (this.s.copies || !this.copyFolders.some((f) => rel.startsWith(f + "/"))) && (!q || rel.toLowerCase().includes(q)))) continue;
      keep[i] = 1;
      let x: number, y: number;
      if (before?.hasNode(rel)) {
        ({ x, y } = before.getNodeAttributes(rel) as { x: number; y: number });
      } else {
        const a = (grp / n) * Math.PI * 2 + (Math.random() - 0.5) * (Math.PI / n);
        const r = 50 + Math.random() * 300;
        x = Math.cos(a) * r;
        y = Math.sin(a) * r;
      }
      g.addNode(rel, {
        x, y, label: titleOf(rel), grp, deg,
        size: (1.6 + Math.sqrt(deg) * 1.1) * this.s.nodeSize,
        color: this.s.colorGroups ? PALETTE[grp % PALETTE.length] : NODE_GREY,
      });
    }
    // Amber sends each link once and never a note linking to itself, so no checks are needed.
    for (let i = 0; i < d.edges.length; i += 2) {
      const a = d.edges[i], b = d.edges[i + 1];
      if (keep[a] && keep[b]) g.addEdgeWithKey(i, d.rels[a], d.rels[b]);
    }
    this.graph = g;
    if (this.sigma) this.sigma.setGraph(g); // keeps the WebGL canvas and compiled shaders
    else this.sigma = this.createSigma(g);
    const capped = d.total_nodes > count ? ` (the ${count.toLocaleString()} most-linked of ${d.total_nodes.toLocaleString()})` : "";
    this.info(`${g.order.toLocaleString()} notes · ${g.size.toLocaleString()} links${capped} · loaded in ${this.loadMs.toFixed(0)} ms`);
    this.renderPanel();
  }

  private createSigma(g: Graph): Sigma {
    const sigma = new Sigma(g, this.canvas, {
      renderEdgeLabels: false,
      allowInvalidContainer: true,
      defaultEdgeColor: linkColor(this.s.linkAlpha),
      defaultEdgeType: "line",
      labelColor: { color: "#cfcfcf" },
      labelFont: "Segoe UI, sans-serif",
      labelSize: 12,
      labelDensity: 0.6,
      labelGridCellSize: 120,
      labelRenderedSizeThreshold: 14 - this.s.labels * 10,
      minCameraRatio: 0.02,
      maxCameraRatio: 20,
      zIndex: true,
      nodeReducer: (node, attr) => {
        if (!this.hovered) return attr;
        if (node === this.hovered) return { ...attr, highlighted: true, zIndex: 2, forceLabel: true };
        if (this.neighbors.has(node)) return { ...attr, zIndex: 1, forceLabel: true };
        return { ...attr, color: "#3c3c3c", label: "", zIndex: 0 };
      },
      edgeReducer: (edge, attr) => {
        if (!this.hovered) return attr;
        const [a, b] = this.graph!.extremities(edge);
        return a === this.hovered || b === this.hovered ? { ...attr, color: "#f6a821", size: 1.5 } : { ...attr, hidden: true };
      },
    });
    sigma.on("enterNode", ({ node }) => {
      this.hovered = node;
      this.neighbors = new Set(this.graph!.neighbors(node));
      this.canvas.style.cursor = "pointer";
      sigma.refresh({ skipIndexation: true });
    });
    sigma.on("leaveNode", () => {
      this.hovered = null;
      this.neighbors.clear();
      this.canvas.style.cursor = "";
      sigma.refresh({ skipIndexation: true });
    });
    sigma.on("clickNode", ({ node, event }) => this.openNote(node, !(event.original as MouseEvent).ctrlKey));
    return sigma;
  }

  private startLayout() {
    const g = this.graph!;
    this.stopWorker();
    if (!g.order) return;
    const base = forceAtlas2.inferSettings(g);
    this.layout = new FA2Layout(g, {
      settings: { ...base, gravity: this.s.gravity, scalingRatio: (base.scalingRatio ?? 10) * this.s.scaling, barnesHutOptimize: g.order > 1500, slowDown: 2 + Math.log10(g.order) },
    });
    this.layout.start();
    // Big graphs get longer to settle; the user can always restart it from Forces.
    clearTimeout(this.stopTimer);
    this.stopTimer = window.setTimeout(() => this.stopLayout(), Math.min(4000 + g.order / 4, 20000));
    this.renderPanel();
  }
  private stopLayout() {
    this.settled = true;
    this.layout?.stop();
    this.renderPanel();
  }

  private stopWorker() {
    clearTimeout(this.stopTimer);
    this.layout?.kill();
    this.layout = undefined;
  }

  kill() {
    this.stopWorker();
    this.sigma?.kill();
    this.sigma = undefined;
  }

  // ---------------------------------------------------------------- settings panel

  private renderPanel() {
    const s = this.s;
    // Redrawing the panel must not interrupt typing in its search box.
    const typing = document.activeElement as HTMLInputElement | null;
    const caret = typing?.classList.contains("gv-search") && this.root.contains(typing) ? typing.selectionStart : null;
    const running = this.layout?.isRunning() ?? false;
    const sec = (name: string, body: string) =>
      `<div class="gv-sec${s.open[name] ? " open" : ""}"><div class="gv-head" data-sec="${name}"><span class="gv-chev">›</span>${name}</div>` +
      `<div class="gv-body">${body}</div></div>`;
    const toggle = (key: keyof Settings, label: string) =>
      `<label class="gv-row"><span>${label}</span><input type="checkbox" data-k="${key}" ${s[key] ? "checked" : ""}/></label>`;
    const slider = (key: keyof Settings, label: string, min: number, max: number, step: number) =>
      `<label class="gv-row col"><span>${label}</span><input type="range" data-k="${key}" min="${min}" max="${max}" step="${step}" value="${s[key]}"/></label>`;
    const groups = (this.data?.groups ?? []).map((g, i) =>
      `<div class="gv-group"><span class="sw" style="background:${PALETTE[i % PALETTE.length]}"></span>${esc(g || "(vault root)")}</div>`).join("");
    (this.root.querySelector(".gv-panel") as HTMLElement).innerHTML =
      sec("Filters",
        `<input class="gv-search" data-k="search" placeholder="Search notes..." value="${esc(s.search)}"/>` +
        toggle("orphans", "Orphans") + (this.copyFolders.length ? toggle("copies", `${esc(this.copyFolders.join(", "))} copies`) : "") +
        `<label class="gv-row"><span>Max notes</span><select data-k="maxNodes">${[2000, 5000, 20000, 50000, 100000, 1000000]
          .map((v) => `<option value="${v}" ${v === s.maxNodes ? "selected" : ""}>${v === 1000000 ? "All" : v.toLocaleString()}</option>`).join("")}</select></label>`) +
      sec("Groups", toggle("colorGroups", "Colour by top folder") + (s.colorGroups ? `<div class="gv-groups">${groups}</div>` : "")) +
      sec("Display", slider("nodeSize", "Node size", 0.4, 3, 0.1) + slider("linkAlpha", "Link visibility", 0.05, 1, 0.05) + slider("labels", "Text fade threshold", 0, 1, 0.05)) +
      sec("Forces", slider("gravity", "Center force", 0.1, 5, 0.1) + slider("scaling", "Repel force", 0.2, 5, 0.1) +
        `<button class="gv-btn" data-act="${running ? "stop" : "start"}">${running ? "Stop animation" : "Animate again"}</button>`);
    this.wirePanel();
    if (caret !== null) {
      const box = this.root.querySelector(".gv-search") as HTMLInputElement;
      box.focus();
      box.setSelectionRange(caret, caret);
    }
  }

  private wirePanel() {
    const panel = this.root.querySelector(".gv-panel") as HTMLElement;
    panel.querySelectorAll<HTMLElement>(".gv-head").forEach((h) =>
      h.addEventListener("click", () => {
        this.s.open[h.dataset.sec!] = !this.s.open[h.dataset.sec!];
        this.save(this.s);
        this.renderPanel();
      }));
    let t = 0;
    const rebuild = () => { this.build(); this.startLayout(); };
    panel.querySelectorAll<HTMLInputElement | HTMLSelectElement>("[data-k]").forEach((el) => {
      const ev = el instanceof HTMLInputElement && (el.type === "range" || el.type === "text" || el.classList.contains("gv-search")) ? "input" : "change";
      el.addEventListener(ev, () => {
        const k = el.dataset.k as keyof Settings;
        const v = el instanceof HTMLInputElement && el.type === "checkbox" ? el.checked : el.value;
        (this.s as Record<string, unknown>)[k] = typeof DEFAULTS[k] === "number" ? Number(v) : v;
        this.save(this.s);
        clearTimeout(t);
        if (k === "maxNodes") return void this.fetch().then(rebuild);
        if (k === "linkAlpha" || k === "nodeSize" || k === "labels") return void this.restyle();
        t = window.setTimeout(rebuild, k === "search" ? 120 : 0);
      });
    });
    panel.querySelector<HTMLElement>("[data-act]")?.addEventListener("click", (e) => {
      if ((e.currentTarget as HTMLElement).dataset.act === "stop") this.stopLayout();
      else this.startLayout();
    });
  }

  /** Display-only changes: update in place, keep the layout. */
  private restyle() {
    if (!this.graph || !this.sigma) return;
    this.graph.forEachNode((n, a) => this.graph!.setNodeAttribute(n, "size", (1.6 + Math.sqrt(a.deg) * 1.1) * this.s.nodeSize));
    this.sigma.setSetting("defaultEdgeColor", linkColor(this.s.linkAlpha));
    this.sigma.setSetting("labelRenderedSizeThreshold", 14 - this.s.labels * 10);
    this.sigma.refresh();
  }
}
