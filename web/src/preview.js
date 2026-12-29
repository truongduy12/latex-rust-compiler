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

    this.scrollEl.addEventListener("scroll", () => this.updatePageIndicator());
  }

  setZoom(nextZoom) {
    this.zoom = Math.max(0.6, Math.min(1.6, nextZoom));
    this.mountEl.style.transform = `scale(${this.zoom})`;
    this.callbacks.onZoomChange?.(Math.round(this.zoom * 100));
  }

  renderPages(pages) {
    const savedScrollTop = this.scrollEl.scrollTop;
    this.pages = pages || [];

    const frag = document.createDocumentFragment();
    for (const page of this.pages) {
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
