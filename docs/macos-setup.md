# macOS Setup Guide (`lrc` — `latex-rust-compiler`)

Hướng dẫn thiết lập môi trường phát triển, tạo Offline Academic Bundle, chạy Swiss Minimalist UI và đóng gói ứng dụng `.app`/`.dmg` trên **macOS** (Apple Silicon `aarch64-apple-darwin` và Intel `x86_64-apple-darwin`).

## 1. Yêu cầu hệ thống

- Rust stable `>= 1.85` (Edition 2024): `rustup update stable`
- Homebrew dependencies cho embedded Tectonic (XeTeX + HarfBuzz + CoreText):

```sh
brew install pkg-config freetype graphite2 harfbuzz icu4c libpng openssl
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

## 4. Build `tex-backend-tectonic` (Embedded XeTeX + BibTeX + SyncTeX)

```sh
cargo check --manifest-path crates/tex-backend-tectonic/Cargo.toml
```

## 5. Đóng gói Desktop App macOS (`.app` / `.dmg` với Tauri v2)

```sh
cargo install tauri-cli --version "^2"
cd crates/tex-tauri
cargo tauri build --features bundled-tectonic
```

Sản phẩm `.app` và `.dmg` sẽ nằm trong `crates/tex-tauri/target/release/bundle/`, đã nhúng sẵn giao diện Swiss Minimalist (`web/`), `academic.ttb`/`academic.zip` và sidecar `biber` để chạy offline không cần cài TeX Live.
