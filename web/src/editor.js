// Line-numbered LaTeX editor with Vietnamese IME composition guard,
// \cite{}/\ref{} autocomplete, error gutter markers, and SyncTeX forward jump.

export class LatexEditor {
  constructor(mount, callbacks) {
    this.mount = mount;
    this.callbacks = callbacks;
    this.isComposing = false;
    this.debounceTimer = null;
    this.markers = new Map();
    this.bibEntries = [];
    this.labels = [];
    this.acItems = [];
    this.acIndex = 0;
    this.acReplaceStart = 0;

    this.gutter = document.createElement("div");
    this.gutter.className = "editor-gutter";

    this.textarea = document.createElement("textarea");
    this.textarea.className = "editor-textarea";
    this.textarea.spellcheck = false;
    this.textarea.autocapitalize = "off";
    this.textarea.autocomplete = "off";
    this.textarea.setAttribute("aria-label", "LaTeX source editor");

    this.popup = document.createElement("div");
    this.popup.className = "autocomplete-popup hidden";

    this.mount.append(this.gutter, this.textarea, this.popup);
    this.bindEvents();
    this.renderGutter();
  }

  setValue(text) {
    this.textarea.value = text;
    this.renderGutter();
    this.updateCursorLabel();
  }

  getValue() {
    return this.textarea.value;
  }

  setCompletionData(bibEntries, labels) {
    this.bibEntries = bibEntries || [];
    this.labels = labels || [];
  }

  setDiagnosticsForFile(diagnostics) {
    this.markers.clear();
    for (const d of diagnostics) {
      if (!d.line) continue;
      const existing = this.markers.get(d.line);
      if (!existing || d.severity === "error") {
        this.markers.set(d.line, d.severity);
      }
    }
    this.renderGutter();
  }

  jumpToLine(line) {
    const lines = this.textarea.value.split("\n");
    const target = Math.max(1, Math.min(line, lines.length));
    let offset = 0;
    for (let i = 0; i < target - 1; i++) {
      offset += lines[i].length + 1;
    }
    this.textarea.focus();
    this.textarea.setSelectionRange(offset, offset + (lines[target - 1]?.length || 0));
    const lineHeight = 12.5 * 1.65;
    this.textarea.scrollTop = Math.max(0, (target - 6) * lineHeight);
    this.updateCursorLabel();
  }

  insertAtCursor(text) {
    const start = this.textarea.selectionStart;
    const end = this.textarea.selectionEnd;
    const val = this.textarea.value;
    this.textarea.value = val.slice(0, start) + text + val.slice(end);
    const pos = start + text.length;
    this.textarea.setSelectionRange(pos, pos);
    this.textarea.focus();
    this.renderGutter();
    this.scheduleChange();
  }

  currentLine() {
    const upTo = this.textarea.value.slice(0, this.textarea.selectionStart);
    return upTo.split("\n").length;
  }

  bindEvents() {
    this.textarea.addEventListener("scroll", () => {
      this.gutter.scrollTop = this.textarea.scrollTop;
    });

    // Strict macOS Vietnamese IME composition guard (Telex/VNI)
    this.textarea.addEventListener("compositionstart", () => {
      this.isComposing = true;
      clearTimeout(this.debounceTimer);
      this.callbacks.onImeChange?.(true);
    });

    this.textarea.addEventListener("compositionend", () => {
      this.isComposing = false;
      this.callbacks.onImeChange?.(false);
      this.renderGutter();
      this.updateAutocomplete();
      this.scheduleChange();
    });

    this.textarea.addEventListener("input", () => {
      if (this.isComposing) return;
      this.renderGutter();
      this.updateCursorLabel();
      this.updateAutocomplete();
      this.scheduleChange();
    });

    this.textarea.addEventListener("click", (ev) => {
      this.updateCursorLabel();
      if (ev.metaKey || ev.ctrlKey) {
        this.callbacks.onForwardSync?.(this.currentLine());
      }
    });

    this.textarea.addEventListener("keyup", () => {
      this.updateCursorLabel();
    });

    this.textarea.addEventListener("keydown", (ev) => {
      if (!this.popup.classList.contains("hidden")) {
        if (ev.key === "ArrowDown") {
          ev.preventDefault();
          this.acIndex = (this.acIndex + 1) % this.acItems.length;
          this.renderPopup();
          return;
        }
        if (ev.key === "ArrowUp") {
          ev.preventDefault();
          this.acIndex = (this.acIndex - 1 + this.acItems.length) % this.acItems.length;
          this.renderPopup();
          return;
        }
        if (ev.key === "Enter" || ev.key === "Tab") {
          ev.preventDefault();
          this.applyAutocomplete(this.acItems[this.acIndex]);
          return;
        }
        if (ev.key === "Escape") {
          this.hidePopup();
          return;
        }
      }

      if (ev.key === "Tab") {
        ev.preventDefault();
        this.insertAtCursor("  ");
      } else if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === "s") {
        ev.preventDefault();
        this.callbacks.onSave?.(this.textarea.value);
      } else if ((ev.metaKey || ev.ctrlKey) && ev.key === "Enter") {
        ev.preventDefault();
        this.callbacks.onBuildNow?.();
      }
    });
  }

  scheduleChange() {
    this.callbacks.onDirtyChange?.(this.textarea.value);
    clearTimeout(this.debounceTimer);
    this.debounceTimer = setTimeout(() => {
      if (!this.isComposing) {
        this.callbacks.onDebouncedBuild?.();
      }
    }, 250);
  }

  renderGutter() {
    const count = Math.max(1, this.textarea.value.split("\n").length);
    const frag = document.createDocumentFragment();
    for (let i = 1; i <= count; i++) {
      const div = document.createElement("div");
      const sev = this.markers.get(i);
      div.className = "gutter-line" + (sev === "error" ? " has-error" : sev === "warning" ? " has-warning" : "");
      div.textContent = String(i);
      frag.appendChild(div);
    }
    this.gutter.innerHTML = "";
    this.gutter.appendChild(frag);
    this.gutter.scrollTop = this.textarea.scrollTop;
  }

  updateCursorLabel() {
    const before = this.textarea.value.slice(0, this.textarea.selectionStart);
    const lines = before.split("\n");
    const ln = lines.length;
    const col = lines[lines.length - 1].length + 1;
    this.callbacks.onCursorChange?.(ln, col);
  }

  updateAutocomplete() {
    const pos = this.textarea.selectionStart;
    const before = this.textarea.value.slice(0, pos);
    const citeMatch = before.match(/\\(?:cite|parencite|textcite|citep|citet)\{([^}]*)$/);
    if (citeMatch) {
      const raw = citeMatch[1];
      const parts = raw.split(",");
      const query = parts[parts.length - 1].trim().toLowerCase();
      this.acReplaceStart = pos - parts[parts.length - 1].trimStart().length;
      this.acItems = this.bibEntries
        .filter((e) => !query || e.key.toLowerCase().includes(query) || e.title.toLowerCase().includes(query))
        .slice(0, 12)
        .map((e) => ({ key: e.key, detail: `${e.year || ""} ${e.title}` }));
      this.acIndex = 0;
      return this.acItems.length ? this.renderPopup() : this.hidePopup();
    }

    const refMatch = before.match(/\\(?:ref|eqref|autoref|cref)\{([^}]*)$/);
    if (refMatch) {
      const query = refMatch[1].trim().toLowerCase();
      this.acReplaceStart = pos - refMatch[1].length;
      this.acItems = this.labels
        .filter((l) => !query || l.key.toLowerCase().includes(query))
        .slice(0, 12)
        .map((l) => ({ key: l.key, detail: `${l.file}:${l.line}` }));
      this.acIndex = 0;
      return this.acItems.length ? this.renderPopup() : this.hidePopup();
    }

    this.hidePopup();
  }

  renderPopup() {
    this.popup.innerHTML = "";
    this.acItems.forEach((item, idx) => {
      const btn = document.createElement("button");
      btn.className = "ac-item" + (idx === this.acIndex ? " selected" : "");
      const k = document.createElement("span");
      k.className = "ac-key";
      k.textContent = item.key;
      const d = document.createElement("span");
      d.className = "ac-detail";
      d.textContent = item.detail;
      btn.append(k, d);
      btn.addEventListener("mousedown", (ev) => {
        ev.preventDefault();
        this.applyAutocomplete(item);
      });
      this.popup.appendChild(btn);
    });
    this.popup.classList.remove("hidden");
  }

  applyAutocomplete(item) {
    if (!item) return;
    const pos = this.textarea.selectionStart;
    const val = this.textarea.value;
    this.textarea.value = val.slice(0, this.acReplaceStart) + item.key + val.slice(pos);
    const nextPos = this.acReplaceStart + item.key.length;
    this.textarea.setSelectionRange(nextPos, nextPos);
    this.hidePopup();
    this.renderGutter();
    this.scheduleChange();
  }

  hidePopup() {
    this.popup.classList.add("hidden");
  }
}
