import { createBridge } from "./bridge.js";
import { LatexEditor } from "./editor.js";
import { PaperPreview } from "./preview.js";

const bridge = createBridge();

const state = {
  project: null,
  activeFile: null,
  overrides: {},
  mode: "auto",
  diagnostics: [],
  diagFilter: "all",
  rawLog: "",
  building: false,
  queuedBuild: false,
  userPinnedView: false,
};

const el = (id) => document.getElementById(id);

const editor = new LatexEditor(el("editor-mount"), {
  onImeChange: (active) => {
    el("ime-badge").classList.toggle("hidden", !active);
  },
  onCursorChange: (ln, col) => {
    el("editor-cursor").textContent = `Ln ${ln}, Col ${col}`;
  },
  onDirtyChange: (text) => {
    if (state.activeFile) {
      state.overrides[state.activeFile] = text;
    }
  },
  onDebouncedBuild: () => runBuild(),
  onBuildNow: () => runBuild(),
  onSave: async (text) => {
    if (!state.activeFile) return;
    await bridge.saveFile(state.activeFile, text);
    delete state.overrides[state.activeFile];
    await runBuild();
  },
  onForwardSync: async (line) => {
    if (!state.activeFile) return;
    const { rects } = await bridge.forwardSearch(state.activeFile, line);
    if (rects?.length) {
      preview.highlightRect(rects[0]);
    }
  },
});

const preview = new PaperPreview(el("preview-scroll"), el("preview-mount"), {
  onPageChange: (cur, total) => {
    el("page-indicator").textContent = `${cur} / ${total}`;
  },
  onZoomChange: (pct) => {
    el("zoom-label").textContent = `${pct}%`;
  },
  onInverseSync: async (page, xPt, yPt) => {
    const { location } = await bridge.inverseSearch(page, xPt, yPt);
    if (!location) return;
    await openFile(location.file);
    editor.jumpToLine(location.line);
  },
});

async function init() {
  wireChrome();
  const project = await bridge.getProject();
  await applyProject(project);

  bridge.subscribeEvents((event) => {
    if (event.type === "build-completed" && event.telemetry) {
      updateTelemetry(event.telemetry);
    }
  });
}

async function openProjectDialog() {
  const project = await bridge.pickAndOpenProject();
  if (!project) return;
  state.activeFile = null;
  state.overrides = {};
  state.diagnostics = [];
  state.rawLog = "";
  state.userPinnedView = false;
  await applyProject(project);
}

async function applyProject(project) {
  state.project = project;
  el("project-name").textContent = project.name || "project";
  el("tel-offline").textContent = project.offline ? "Offline" : "Online";
  editor.setCompletionData(project.bib || [], project.labels || []);
  renderFiles(project.files || []);
  renderOutline(project.outline || []);
  renderBib(project.bib || []);

  if (project.root_file) {
    await openFile(project.root_file);
  }
  await runBuild("full");
}

async function openFile(path) {
  if (state.activeFile === path && state.overrides[path] !== undefined) {
    return;
  }
  state.activeFile = path;
  el("active-file-label").textContent = path;
  for (const btn of document.querySelectorAll("#rail-files .rail-item")) {
    btn.classList.toggle("active", btn.dataset.path === path);
  }
  if (state.overrides[path] !== undefined) {
    editor.setValue(state.overrides[path]);
  } else {
    const { content } = await bridge.readFile(path);
    editor.setValue(content);
  }
  updateEditorDiagnostics();
}

function setActiveViewButton(view) {
  for (const btn of document.querySelectorAll("[data-view]")) {
    btn.classList.toggle("active", btn.dataset.view === view);
  }
}

async function runBuild(overrideMode) {
  if (state.building) {
    state.queuedBuild = true;
    return;
  }
  state.building = true;
  el("btn-build").textContent = "…";
  try {
    const res = await bridge.build(overrideMode || state.mode, state.overrides);
    if (res.telemetry) {
      updateTelemetry(res.telemetry);
    }
    const pdfUrl = await bridge.getPdfUrl(res.telemetry?.revision ?? 0);
    el("btn-open-pdf").href = pdfUrl || "#";
    preview.setPdfUrl(pdfUrl, res.telemetry?.page_count || 0);
    if (res.preview_pages && res.preview_pages.length > 0) {
      preview.renderPages(res.preview_pages);
    } else if (!state.userPinnedView) {
      setActiveViewButton("pdf");
      preview.setViewMode("pdf");
    }
    state.diagnostics = res.diagnostics || [];
    state.rawLog = res.raw_log || "";
    el("raw-log-content").textContent = state.rawLog;
    renderDiagnostics();
    updateEditorDiagnostics();
  } finally {
    state.building = false;
    el("btn-build").textContent = "Build";
    if (state.queuedBuild) {
      state.queuedBuild = false;
      runBuild();
    }
  }
}

function updateTelemetry(tel) {
  el("tel-strategy").textContent = tel.strategy || "—";
  el("tel-time").textContent = `${tel.total_ms ?? 0} ms`;
  const hitRate = tel.cache?.hit_rate_percent ?? 0;
  el("tel-cache").textContent = `${hitRate}% cache`;
  el("tel-offline").textContent = tel.offline ? "Offline" : "Online";
}

function renderFiles(files) {
  const host = el("rail-files");
  host.innerHTML = "";
  for (const file of files) {
    const btn = document.createElement("button");
    btn.className = "rail-item" + (file === state.activeFile ? " active" : "");
    btn.dataset.path = file;
    btn.textContent = file;
    btn.addEventListener("click", () => openFile(file));
    host.appendChild(btn);
  }
}

function renderOutline(outline) {
  const host = el("rail-outline");
  host.innerHTML = "";
  for (const item of outline) {
    const btn = document.createElement("button");
    btn.className = `rail-item outline-depth-${item.depth || 1}`;
    btn.textContent = item.title;
    const meta = document.createElement("span");
    meta.className = "rail-item-meta";
    meta.textContent = `${item.file}:${item.line}`;
    btn.appendChild(meta);
    btn.addEventListener("click", async () => {
      await openFile(item.file);
      editor.jumpToLine(item.line);
    });
    host.appendChild(btn);
  }
}

function renderBib(entries, query = "") {
  const host = el("bib-list");
  host.innerHTML = "";
  const q = query.trim().toLowerCase();
  const filtered = entries.filter(
    (e) =>
      !q ||
      e.key.toLowerCase().includes(q) ||
      e.title.toLowerCase().includes(q) ||
      (e.authors || []).some((a) => a.toLowerCase().includes(q)) ||
      (e.year || "").includes(q)
  );
  for (const entry of filtered) {
    const btn = document.createElement("button");
    btn.className = "rail-item";
    const key = document.createElement("span");
    key.style.fontWeight = "600";
    key.textContent = `${entry.key}${entry.year ? ` (${entry.year})` : ""}`;
    const title = document.createElement("span");
    title.className = "rail-item-meta";
    title.textContent = entry.title;
    btn.append(key, title);
    btn.addEventListener("click", () => editor.insertAtCursor(`\\cite{${entry.key}}`));
    host.appendChild(btn);
  }
}

function updateEditorDiagnostics() {
  const fileDiags = state.diagnostics.filter((d) => d.file === state.activeFile);
  editor.setDiagnosticsForFile(fileDiags);
}

function renderDiagnostics() {
  const errors = state.diagnostics.filter((d) => d.severity === "error").length;
  const warnings = state.diagnostics.filter((d) => d.severity === "warning").length;
  el("diag-counts").textContent = `${errors} errors · ${warnings} warnings`;

  const drawer = el("diag-drawer");
  if (state.diagnostics.length === 0) {
    drawer.classList.add("collapsed");
  } else if (errors > 0) {
    drawer.classList.remove("collapsed");
  }

  const host = el("diag-body");
  host.innerHTML = "";
  const list =
    state.diagFilter === "all"
      ? state.diagnostics
      : state.diagnostics.filter((d) => d.severity === state.diagFilter);
  for (const d of list) {
    const row = document.createElement("button");
    row.className = "diag-row";
    const sev = document.createElement("span");
    sev.className = `sev-${d.severity}`;
    sev.textContent = d.severity;
    const loc = document.createElement("span");
    loc.className = "diag-loc";
    loc.textContent = d.line ? `${d.file}:${d.line}` : d.file;
    const msgWrap = document.createElement("span");
    const msg = document.createElement("span");
    msg.textContent = d.message;
    msgWrap.appendChild(msg);
    if (d.hint) {
      const hint = document.createElement("span");
      hint.className = "diag-hint";
      hint.textContent = d.hint;
      msgWrap.appendChild(hint);
    }
    row.append(sev, loc, msgWrap);
    row.addEventListener("click", async () => {
      await openFile(d.file);
      if (d.line) editor.jumpToLine(d.line);
    });
    host.appendChild(row);
  }
}

function wireChrome() {
  el("btn-rail").addEventListener("click", () => {
    el("left-rail").classList.toggle("collapsed");
  });

  for (const tab of document.querySelectorAll(".rail-tab")) {
    tab.addEventListener("click", () => {
      const target = tab.dataset.tab;
      for (const t of document.querySelectorAll(".rail-tab")) {
        t.classList.toggle("active", t === tab);
      }
      for (const p of document.querySelectorAll(".rail-panel")) {
        p.classList.toggle("active", p.id === `rail-${target}`);
      }
    });
  }

  el("bib-search").addEventListener("input", (ev) => {
    renderBib(state.project?.bib || [], ev.target.value);
  });

  for (const btn of document.querySelectorAll(".seg-btn")) {
    btn.addEventListener("click", () => {
      state.mode = btn.dataset.mode;
      for (const b of document.querySelectorAll(".seg-btn")) {
        b.classList.toggle("active", b === btn);
      }
      runBuild(state.mode);
    });
  }

  el("btn-build").addEventListener("click", () => runBuild());

  if (bridge.canOpenProject) {
    el("btn-open").classList.remove("hidden");
    el("btn-open").addEventListener("click", () => {
      openProjectDialog().catch((err) => {
        el("raw-log-content").textContent = String(err);
        el("log-modal").classList.remove("hidden");
      });
    });
  }

  el("btn-theme").addEventListener("click", () => {
    const html = document.documentElement;
    const next = html.dataset.theme === "dark" ? "light" : "dark";
    html.dataset.theme = next;
    el("btn-theme").textContent = next === "dark" ? "Light" : "Dark";
  });

  el("btn-accent").addEventListener("click", () => {
    const html = document.documentElement;
    html.dataset.accent = html.dataset.accent === "cobalt" ? "red" : "cobalt";
  });

  const toggleFocus = () => el("app").classList.toggle("focus-mode");
  el("btn-focus").addEventListener("click", toggleFocus);

  el("btn-zoom-in").addEventListener("click", () => preview.setZoom(preview.zoom + 0.1));
  el("btn-zoom-out").addEventListener("click", () => preview.setZoom(preview.zoom - 0.1));

  for (const btn of document.querySelectorAll("[data-view]")) {
    btn.addEventListener("click", () => {
      state.userPinnedView = true;
      const view = btn.dataset.view;
      setActiveViewButton(view);
      preview.setViewMode(view);
    });
  }

  el("btn-diag-toggle").addEventListener("click", () => {
    el("diag-drawer").classList.toggle("collapsed");
  });

  for (const btn of document.querySelectorAll(".filter-btn[data-sev]")) {
    btn.addEventListener("click", () => {
      state.diagFilter = btn.dataset.sev;
      for (const b of document.querySelectorAll(".filter-btn[data-sev]")) {
        b.classList.toggle("active", b === btn);
      }
      renderDiagnostics();
    });
  }

  el("btn-raw-log").addEventListener("click", () => el("log-modal").classList.remove("hidden"));
  el("btn-close-log").addEventListener("click", () => el("log-modal").classList.add("hidden"));

  // Draggable split divider
  const divider = el("divider");
  const editorPane = el("editor-pane");
  let dragging = false;
  divider.addEventListener("mousedown", () => {
    dragging = true;
    document.body.style.cursor = "col-resize";
  });
  window.addEventListener("mousemove", (ev) => {
    if (!dragging) return;
    const railWidth = el("left-rail").classList.contains("collapsed") ? 0 : 240;
    const pct = ((ev.clientX - railWidth) / (window.innerWidth - railWidth)) * 100;
    editorPane.style.width = `${Math.max(25, Math.min(75, pct))}%`;
  });
  window.addEventListener("mouseup", () => {
    dragging = false;
    document.body.style.cursor = "";
  });

  window.addEventListener("keydown", (ev) => {
    if ((ev.metaKey || ev.ctrlKey) && ev.shiftKey && ev.key.toLowerCase() === "f") {
      ev.preventDefault();
      toggleFocus();
    } else if (bridge.canOpenProject && (ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === "o") {
      ev.preventDefault();
      el("btn-open").click();
    } else if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === "b") {
      ev.preventDefault();
      el("left-rail").classList.toggle("collapsed");
    }
  });
}

init().catch((err) => {
  console.error("Failed to initialize lrc:", err);
  el("raw-log-content").textContent = String(err);
  el("log-modal").classList.remove("hidden");
});
