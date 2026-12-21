// Stand-in backend with made-up notes, for previewing the window in a plain browser. Never used in the app.
type Any = any; // eslint-disable-line @typescript-eslint/no-explicit-any

const TOP: [string, number][] = [["Archive", 210], ["Guides", 1246], ["Ideas", 58], ["Journal", 365], ["Projects", 40], ["Recipes", 32]];
const NOTES: Record<string, string[]> = {
  "": ["Home", "Reading list"],
  Projects: ["Garden planner", "Home network", "Weather station"],
  Guides: Array.from({ length: 1200 }, (_, i) => `Guide ${String(i + 1).padStart(4, "0")}`),
};
const body = (title: string) => `---
tags: [project, example]
---
# ${title}

A sample note. It links to [[Home]], [[Weather station|the weather station]] and [[Reading list]].

## Status
- Search answers in a few milliseconds.

## Decisions
1. Notes stay plain Markdown files.

> [!tip] Big folders
> The tree only draws the rows you can see.

| Tool | Time |
|---|---|
| Search | 2 ms |
`;

export async function mockInvoke(cmd: string, a: Any): Promise<Any> {
  await new Promise((r) => setTimeout(r, 5));
  switch (cmd) {
    case "vault_info":
      return { configured: !location.search.includes("welcome"), path: "C:\\Notes", name: "Notes", read_only: [] };
    case "pick_vault":
      return false;
    case "stats":
      return { notes: 1953, folders: 24, indexed_at: Date.now() / 1000, vault_online: true, _ms: 0.2 };
    case "list_folder": {
      const path: string = a.path;
      const subs = path === "" ? TOP.map(([n, c]) => ({ kind: "folder", path: n, name: n, notes: c })) : [];
      const notes = (NOTES[path] ?? ["Overview", "Checklist"]).map((n) => ({ kind: "note", rel: `${path ? path + "/" : ""}${n}.md`, name: n }));
      const all = [...subs, ...notes];
      return { path, total: all.length, offset: a.offset, items: all.slice(a.offset, a.offset + a.limit), _ms: 0.4 };
    }
    case "note": {
      const title = a.rel.split("/").pop().replace(/\.md$/, "");
      return { rel: a.rel, path: a.rel, title, text: body(title), truncated: false, chars: 500, size: 500, mtime: 0,
        tags: ["project", "example"], outline: [[1, title], [2, "Status"], [2, "Decisions"]], _ms: 0.6 };
    }
    case "locate":
      return { steps: [{ folder: "", index: 4, child: "Projects" }, { folder: "Projects", index: 0, rel: a.rel }] };
    case "backlinks":
      return { links: 2, notes: 2, _ms: 0.3, backlinks: [
        { rel: "Home.md", line: 7, text: "- [[Garden planner]] and [[Home network]]" },
        { rel: "Projects/Weather station.md", line: 12, text: "Shares sensors with [[Garden planner]]." },
      ] };
    case "resolve_link":
      return { rel: `Projects/${a.target}.md` };
    case "search":
    case "grep": {
      const q = a.q ?? a.pattern;
      return { _ms: 1.8, files: 1, names: [{ rel: "Projects/Weather station.md" }],
        hits: [{ rel: "Projects/Weather station.md", title: "Weather station", summary: `A sample note about ${q}.` }],
        matches: [{ rel: "Projects/Weather station.md", line: 12, text: `... ${q} ...` }] };
    }
    case "graph": {
      // A random clustered graph.
      const groups = TOP.map(([n]) => n);
      const nodes: [string, number, number][] = [];
      const edges: number[] = [];
      const linked = new Set<number>();
      let seed = 7;
      const rnd = () => ((seed = (seed * 16807) % 2147483647) / 2147483647);
      for (let i = 0; i < 2400; i++) {
        const g = Math.floor(Math.pow(rnd(), 1.6) * groups.length);
        nodes.push([`${groups[g]}/Note ${i}.md`, g, 0]);
      }
      for (let i = 0; i < 2400; i++) {
        const k = rnd() < 0.1 ? 0 : 1 + Math.floor(rnd() * 3);
        for (let j = 0; j < k; j++) {
          let t = Math.floor(rnd() * 2400);
          if (rnd() < 0.75) { const same = nodes.findIndex((n, x) => x > t && n[1] === nodes[i][1]); if (same > 0) t = same; }
          if (t !== i && !linked.has(i * 2400 + t)) { linked.add(i * 2400 + t); edges.push(i, t); nodes[i][2]++; nodes[t][2]++; }
        }
      }
      return { rels: nodes.map((n) => n[0]), group: nodes.map((n) => n[1]), degree: nodes.map((n) => n[2]), edges, groups, total_nodes: 2400, total_edges: edges.length / 2 };
    }
    case "recent":
      return { items: [
        { rel: "Projects/Garden planner.md", title: "Garden planner", hours_ago: 0.2 },
        { rel: "Reading list.md", title: "Reading list", hours_ago: 1.6 },
      ] };
  }
  throw new Error(`mock: no ${cmd}`);
}
