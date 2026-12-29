// Transport abstraction shared between Local Axum/HTTP Server and Tauri v2 Desktop App.

class HttpSseBridge {
  constructor() {
    this.eventSource = null;
  }

  async getProject() {
    const res = await fetch("/api/project");
    if (!res.ok) throw new Error(`HTTP ${res.status} loading project`);
    return res.json();
  }

  async readFile(path) {
    const res = await fetch(`/api/file?path=${encodeURIComponent(path)}`);
    if (!res.ok) throw new Error(`HTTP ${res.status} reading ${path}`);
    return res.json();
  }

  async saveFile(path, content) {
    const res = await fetch("/api/file", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path, content }),
    });
    if (!res.ok) throw new Error(`HTTP ${res.status} saving ${path}`);
    return res.json();
  }

  async build(mode, overrides) {
    const res = await fetch("/api/build", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ mode, overrides }),
    });
    if (!res.ok) throw new Error(`HTTP ${res.status} building project`);
    return res.json();
  }

  async forwardSearch(file, line) {
    const res = await fetch("/api/synctex/forward", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ file, line }),
    });
    if (!res.ok) return { rects: [] };
    return res.json();
  }

  async inverseSearch(page, xPt, yPt) {
    const res = await fetch("/api/synctex/inverse", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ page, x_pt: xPt, y_pt: yPt }),
    });
    if (!res.ok) return { location: null };
    return res.json();
  }

  subscribeEvents(onEvent) {
    if (this.eventSource) this.eventSource.close();
    const es = new EventSource("/api/events");
    es.onmessage = (ev) => {
      try {
        onEvent(JSON.parse(ev.data));
      } catch {
        // Ignore keep-alive comments or malformed chunks
      }
    };
    this.eventSource = es;
    return () => es.close();
  }
}

class TauriIpcBridge extends HttpSseBridge {
  async build(mode, overrides) {
    const invoke = window.__TAURI__?.core?.invoke;
    if (!invoke) return super.build(mode, overrides);
    const raw = await invoke("build_project", { mode, overrides });
    return typeof raw === "string" ? JSON.parse(raw) : raw;
  }

  async inverseSearch(page, xPt, yPt) {
    const invoke = window.__TAURI__?.core?.invoke;
    if (!invoke) return super.inverseSearch(page, xPt, yPt);
    const result = await invoke("synctex_inverse", { page, xPt, yPt });
    return { location: result ? { file: result[0], line: result[1], column: 1 } : null };
  }
}

export function createBridge() {
  if (typeof window !== "undefined" && window.__TAURI__) {
    return new TauriIpcBridge();
  }
  return new HttpSseBridge();
}
