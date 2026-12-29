// Zero-flash Swiss paper preview viewer with scroll preservation,
// double-click SyncTeX inverse search, and forward highlight bands.

export class PaperPreview {
  constructor(scrollEl, mountEl, callbacks) {
    this.scrollEl = scrollEl;
    this.mountEl = mountEl;
    this.callbacks = callbacks;
    this.pages = [];
    this.zoom = 1.0;
    this.highlight = null;
    this.viewMode = "paper";
    this.pdfUrl = "";
    this.pdfPageCount = 0;
    this.pdfIframe = null;

    this.scrollEl.addEventListener("scroll", () => this.updatePageIndicator());
  }

  setZoom(nextZoom) {
    this.zoom = Math.max(0.6, Math.min(1.6, nextZoom));
    if (this.viewMode === "paper") {
      this.mountEl.style.transform = `scale(${this.zoom})`;
    }
    this.callbacks.onZoomChange?.(Math.round(this.zoom * 100));
  }

  setViewMode(mode) {
    const next = mode === "pdf" ? "pdf" : "paper";
    this.viewMode = next;
    const isPdf = next === "pdf";
    this.scrollEl.classList.toggle("pdf-mode", isPdf);
    this.mountEl.classList.toggle("pdf-mode", isPdf);
    if (isPdf) {
      this.mountEl.style.transform = "";
      this.renderPdfFrame();
    } else {
      this.pdfIframe = null;
      this.mountEl.style.transform = `scale(${this.zoom})`;
      this.renderPaperDom(this.pages);
    }
    this.updatePageIndicator();
  }

  setPdfUrl(url, pageCount = 0) {
    this.pdfUrl = url || "";
    this.pdfPageCount = pageCount || 0;
    if (this.viewMode === "pdf") {
      this.renderPdfFrame();
      this.updatePageIndicator();
    }
  }

  renderPdfFrame() {
    if (!this.pdfIframe) {
      this.mountEl.innerHTML = "";
      const iframe = document.createElement("iframe");
      iframe.className = "pdf-embed";
      iframe.title = "Compiled PDF Preview";
      this.pdfIframe = iframe;
      this.mountEl.appendChild(iframe);
    }
    const target = this.pdfUrl ? `${this.pdfUrl}#toolbar=0&navpanes=0` : "about:blank";
    if (this.pdfIframe.getAttribute("src") !== target) {
      this.pdfIframe.setAttribute("src", target);
    }
  }

  renderPages(pages) {
    this.pages = pages || [];
    if (this.viewMode !== "paper") {
      return;
    }
    this.renderPaperDom(this.pages);
  }

  renderPaperDom(pages) {
    const savedScrollTop = this.scrollEl.scrollTop;

    const frag = document.createDocumentFragment();
    for (const page of pages) {
      const sheet = document.createElement("article");
      sheet.className = "paper-page";
      sheet.dataset.page = String(page.page);

      const head = document.createElement("div");
      head.className = "paper-running-head";
      const hTitle = document.createElement("span");
      hTitle.textContent = page.header || "lrc preview";
      const hNum = document.createElement("span");
      hNum.className = "tabular";
      hNum.textContent = String(page.page);
      head.append(hTitle, hNum);
      sheet.appendChild(head);

      for (const block of page.blocks || []) {
        const el = document.createElement("div");
        el.className = `paper-block pb-${block.kind}`;
        el.dataset.file = block.file;
        el.dataset.line = String(block.line);
        el.dataset.yPt = String(block.y_pt);

        if (block.kind === "tikz" || block.kind === "table") {
          const label = document.createElement("span");
          label.textContent = block.text;
          el.appendChild(label);
          if (block.cached) {
            const tag = document.createElement("span");
            tag.className = "cache-tag";
            tag.textContent = "CACHE HIT";
            el.appendChild(tag);
          }
        } else {
          el.textContent = block.text;
        }

        if (
          this.highlight &&
          this.highlight.page === page.page &&
          Math.abs(this.highlight.y_pt - block.y_pt) < 12
        ) {
          el.classList.add("synctex-highlight");
        }

        el.addEventListener("dblclick", (ev) => {
          ev.stopPropagation();
          this.callbacks.onInverseSync?.(page.page, 80, block.y_pt + 4);
        });

        sheet.appendChild(el);
      }

      sheet.addEventListener("dblclick", (ev) => {
        const rect = sheet.getBoundingClientRect();
        const xPt = (ev.clientX - rect.left) / this.zoom;
        const yPt = (ev.clientY - rect.top) / this.zoom;
        this.callbacks.onInverseSync?.(page.page, xPt, yPt);
      });

      frag.appendChild(sheet);
    }

    this.mountEl.innerHTML = "";
    this.mountEl.appendChild(frag);
    this.scrollEl.scrollTop = savedScrollTop;
    this.updatePageIndicator();
  }

  highlightRect(rect) {
    this.highlight = rect;
    if (this.viewMode !== "paper") return;
    for (const el of this.mountEl.querySelectorAll(".synctex-highlight")) {
      el.classList.remove("synctex-highlight");
    }
    const pageEl = this.mountEl.querySelector(`[data-page="${rect.page}"]`);
    if (!pageEl) return;

    let best = null;
    let bestDist = Infinity;
    for (const block of pageEl.querySelectorAll(".paper-block")) {
      const y = Number(block.dataset.yPt || 0);
      const dist = Math.abs(y - rect.y_pt);
      if (dist < bestDist) {
        bestDist = dist;
        best = block;
      }
    }
    if (best) {
      best.classList.add("synctex-highlight");
      best.scrollIntoView({ behavior: "smooth", block: "center" });
    } else {
      pageEl.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  }

  updatePageIndicator() {
    if (this.viewMode === "pdf") {
      if (this.pdfPageCount > 0) {
        this.callbacks.onPageChange?.(1, this.pdfPageCount);
      } else {
        this.callbacks.onPageChange?.(0, 0);
      }
      return;
    }
    const total = this.pages.length;
    if (!total) {
      this.callbacks.onPageChange?.(0, 0);
      return;
    }
    const viewMid = this.scrollEl.scrollTop + this.scrollEl.clientHeight * 0.35;
    let current = 1;
    const sheets = this.mountEl.querySelectorAll(".paper-page");
    for (const sheet of sheets) {
      if (sheet.offsetTop * this.zoom <= viewMid) {
        current = Number(sheet.dataset.page || 1);
      }
    }
    this.callbacks.onPageChange?.(current, total);
  }
}
