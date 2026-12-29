# macOS Setup Guide (`lrc` — `latex-rust-compiler`)

Hướng dẫn thiết lập môi trường phát triển, tạo Offline Academic Bundle, chạy Swiss Minimalist UI và đóng gói ứng dụng `.app`/`.dmg` trên **macOS** (Apple Silicon `aarch64-apple-darwin` và Intel `x86_64-apple-darwin`).

## 1. Yêu cầu hệ thống

- Rust stable `>= 1.85` (Edition 2024): `rustup update stable`
- Homebrew dependencies cho embedded Tectonic (XeTeX + HarfBuzz + CoreText):

```sh
brew install pkg-config freetype graphite2 harfbuzz icu4c libpng openssl
```

Trên macOS, `icu4c` và `openssl@3` là keg-only nên cần khai báo `PKG_CONFIG_PATH` trước khi build `tex-backend-tectonic` hoặc `tex-tauri`:

```sh
export PKG_CONFIG_PATH="$(brew --prefix icu4c)/lib/pkgconfig:$(brew --prefix openssl@3)/lib/pkgconfig:${PKG_CONFIG_PATH:-}"
```

## 2. Chạy Core Workspace (Pure Rust, zero external deps)

Các crate lõi (`tex-ast`, `tex-bib`, `tex-cache`, `tex-graph`, `tex-slicer`, `tex-diagnostics`, `tex-synctex`, `tex-engine`, `tex-server`) không phụ thuộc crate bên ngoài và chạy ngay:

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p tex-server -- open tests/fixtures/thesis-vi --port 4173 --offline
```

Các lệnh CLI của `lrc`:

```sh
# Kiểm tra cú pháp, chu trình \input/\include và trích dẫn .bib còn thiếu
lrc check tests/fixtures/thesis-vi

# Biên dịch CLI offline (xuất PDF + telemetry thời gian & cache hit)
lrc build tests/fixtures/thesis-vi --offline --out thesis.pdf

# Đo benchmark: cold full build vs warm no-op vs chapter-fast build
lrc bench tests/fixtures/thesis-vi --offline

# Khởi chạy Swiss Minimalist Web UI tại http://127.0.0.1:4173
lrc open tests/fixtures/thesis-vi --port 4173 --offline
```

Giao diện Web/Desktop hỗ trợ **Dual Preview (`Paper | PDF`)**:
- `Paper`: renderer HTML/CSS Swiss sắc nét trên Retina cho `MockBackend` (hoặc chế độ đọc nhanh), giữ SyncTeX click hai chiều.
- `PDF`: nhúng PDF thật (`<iframe>` qua `/api/pdf/{rev}` trên HTTP hoặc `blob:` Base64 trên Tauri IPC), tự động bật khi backend trả về PDF nhị phân (`SystemTexBackend` / `TectonicBackend`).
- Biến môi trường tùy chọn cho backend thật:
  - `LRC_BUNDLE_PATH`: đường dẫn tới `academic.ttb`, `academic.zip` hoặc thư mục bundle offline.
  - `LRC_BIBER_PATH`: đường dẫn tới binary `biber` khớp phiên bản `biblatex` (cho `SystemTexBackend` và `TectonicBackend`).
  - `LRC_BIBTEX_PATH`: đường dẫn tùy chỉnh tới `bibtex` (cho `SystemTexBackend` dùng `xelatex`).

## 3. Tạo Curated Offline Academic Bundle (100% offline trên macOS)

```sh
brew install tectonic
./scripts/build-offline-bundle.sh crates/tex-tauri/resources
```

Script này sẽ:
1. Biên dịch bộ luận văn mẫu tiếng Việt (`tests/fixtures/thesis-vi/main.tex` gồm `fontspec`, `polyglossia`, `amsmath`, `booktabs`, `tikz`, `pgfplots`, `hyperref`, `BibTeX`) để gom đúng các gói cần thiết.
2. Đóng gói vào `crates/tex-tauri/resources/bundles/academic.zip`.
3. Sao chép binary `biber` (nếu có) vào `crates/tex-tauri/resources/bin/biber` cho các luận văn dùng `\usepackage[backend=biber]{biblatex}`.

Kiểm thử chạy offline hoàn toàn (có thể tắt Wi-Fi):

```sh
LRC_BUNDLE_PATH="$(pwd)/crates/tex-tauri/resources/bundles/academic.zip" \
  cargo run -p tex-server -- build tests/fixtures/thesis-vi --offline --out /tmp/thesis.pdf
```

## 4. Build & Test `tex-backend-tectonic` (Embedded XeTeX + BibTeX + SyncTeX + `lopdf`)

Crate này tích hợp:
- `OfflineFirstBundle` (`TTBFsBundle` / `ZipBundle` / `DirBundle`) không chạm mạng khi `strict_offline = true`.
- `BiberSidecar::run_on_bcf` cho luận văn `biblatex`.
- Giải nén `.synctex.gz` qua `tex_synctex::decompress_maybe_gzip`.
- `stitch_binary_pdf` (`lopdf`, feature `pdf-stitch`) cho phép `BuildOrchestrator` ghép nhanh các trang chương mới vào master PDF nhị phân và tự động dịch trang SyncTeX.

```sh
cargo clippy --manifest-path crates/tex-backend-tectonic/Cargo.toml --all-targets --all-features -- -D warnings
cargo test --manifest-path crates/tex-backend-tectonic/Cargo.toml --all-features
```

## 5. Đóng gói Desktop App macOS (`.app` / `.dmg` với Tauri v2)

`crates/tex-tauri` tái sử dụng trực tiếp `tex_server::rpc::RpcService` với đủ 7 lệnh IPC (`get_project`, `read_file`, `save_file`, `build_project`, `get_pdf_base64`, `synctex_forward`, `synctex_inverse`) và sự kiện `build-completed`.

```sh
cargo install tauri-cli --version "^2"
cd crates/tex-tauri
cargo tauri build --features bundled-tectonic
```

Sản phẩm `.app` và `.dmg` sẽ nằm trong `crates/tex-tauri/target/release/bundle/`, đã nhúng sẵn giao diện Swiss Minimalist (`web/`), `academic.ttb`/`academic.zip` và sidecar `biber` để chạy offline không cần cài TeX Live.

## 6. GitHub Actions CI

Workflow `.github/workflows/ci.yml` tự động chạy:
- `core-ci` trên `ubuntu-latest` và `macos-latest`: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `node --check web/src/*.js`, `bash -n scripts/build-offline-bundle.sh`.
- `macos-desktop-check` trên `macos-latest`: cài Homebrew deps (`icu4c`, `harfbuzz`, `openssl`, ...), kiểm tra `clippy` + `test` cho `tex-backend-tectonic --all-features`, và `clippy` cho `tex-tauri --features bundled-tectonic`.
