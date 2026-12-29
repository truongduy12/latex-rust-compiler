// Transport abstraction shared between Local Axum/HTTP Server and Tauri v2 Desktop App.

class HttpSseBridge {
  constructor() {
    this.eventSource = null;
    this.canOpenProject = false;
  }

  // Folder switching is only available in the desktop app.
  async pickAndOpenProject() {
    return null;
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

  async getPdfUrl(revision) {
    return `/api/pdf/${revision}`;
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
  constructor() {
    super();
    this.pdfBlobUrl = null;
    this.canOpenProject = true;
  }

  // Returns the new project JSON, or null if the user cancelled the dialog.
  async pickAndOpenProject() {
    const invoke = window.__TAURI__?.core?.invoke;
    if (!invoke) return null;
    const folder = await invoke("pick_folder");
    if (!folder) return null;
    const raw = await invoke("open_project", { path: folder });
    return typeof raw === "string" ? JSON.parse(raw) : raw;
  }

  async invokeJson(cmd, args) {
    const invoke = window.__TAURI__?.core?.invoke;
    if (!invoke) return null;
    const raw = await invoke(cmd, args);
    return typeof raw === "string" ? JSON.parse(raw) : raw;
  }

  async getProject() {
    const res = await this.invokeJson("get_project");
    return res ?? super.getProject();
  }

  async readFile(path) {
    const res = await this.invokeJson("read_file", { path });
    return res ?? super.readFile(path);
  }

  async saveFile(path, content) {
    const res = await this.invokeJson("save_file", { path, content });
    return res ?? super.saveFile(path, content);
  }

  async build(mode, overrides) {
    const res = await this.invokeJson("build_project", { mode, overrides });
    return res ?? super.build(mode, overrides);
  }

  async forwardSearch(file, line) {
    const res = await this.invokeJson("synctex_forward", { file, line });
    return res ?? super.forwardSearch(file, line);
  }

  async inverseSearch(page, xPt, yPt) {
    const res = await this.invokeJson("synctex_inverse", { page, xPt, yPt });
    return res ?? super.inverseSearch(page, xPt, yPt);
  }

  async getPdfUrl(revision) {
    const invoke = window.__TAURI__?.core?.invoke;
    if (!invoke) return super.getPdfUrl(revision);
    const b64 = await invoke("get_pdf_base64");
    if (!b64) return "";
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) {
      bytes[i] = bin.charCodeAt(i);
    }
    if (this.pdfBlobUrl) {
      URL.revokeObjectURL(this.pdfBlobUrl);
    }
    this.pdfBlobUrl = URL.createObjectURL(new Blob([bytes], { type: "application/pdf" }));
    return this.pdfBlobUrl;
  }

  subscribeEvents(onEvent) {
    const listen = window.__TAURI__?.event?.listen;
    if (!listen) return super.subscribeEvents(onEvent);
    let disposed = false;
    let unlisten = null;
    listen("build-completed", (ev) => {
      try {
        const payload = typeof ev.payload === "string" ? JSON.parse(ev.payload) : ev.payload;
        onEvent(payload);
      } catch {
        // Ignore malformed event payloads
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }
}

export function createBridge() {
  if (typeof window !== "undefined" && window.__TAURI__) {
    return new TauriIpcBridge();
  }
  return new HttpSseBridge();
}
