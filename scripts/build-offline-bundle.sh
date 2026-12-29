#!/usr/bin/env bash
set -euo pipefail

# Build the Curated Offline Academic Bundle (academic.zip) and stage a
# version-matched macOS biber sidecar for `lrc` (.app/Contents/Resources/).
#
# Usage (on macOS with Tectonic + Homebrew installed):
#   ./scripts/build-offline-bundle.sh [output_dir]
#
# Requirements on the build machine:
#   brew install tectonic
#   Optional: biber matching Tectonic's bundled biblatex version (e.g. 2.17)

OUT_DIR="${1:-crates/tex-tauri/resources}"
BUNDLE_STAGE="$(mktemp -d "${TMPDIR:-/tmp}/lrc-bundle-stage.XXXXXX")"
FIXTURE_DIR="tests/fixtures/thesis-vi"
BUNDLE_OUT="${OUT_DIR}/bundles/academic.zip"
BIN_OUT="${OUT_DIR}/bin"

cleanup() {
  rm -rf "${BUNDLE_STAGE}"
}
trap cleanup EXIT

echo "==> Staging offline academic bundle directory: ${BUNDLE_STAGE}"
mkdir -p "${OUT_DIR}/bundles" "${BIN_OUT}" "${BUNDLE_STAGE}/cache"

if ! command -v tectonic >/dev/null 2>&1; then
  echo "error: tectonic is not installed. Run: brew install tectonic" >&2
  exit 1
fi

echo "==> Warming Tectonic cache with thesis-vi (Vietnamese UTF-8, TikZ, PGFPlots, BibTeX)..."
XDG_CACHE_HOME="${BUNDLE_STAGE}/cache" tectonic -X compile \
  --outdir "${BUNDLE_STAGE}/out" \
  "${FIXTURE_DIR}/main.tex"

echo "==> Packaging warmed cache into ${BUNDLE_OUT}..."
(
  cd "${BUNDLE_STAGE}/cache/Tectonic"
  zip -qr - .
) > "${BUNDLE_OUT}"

echo "==> Created offline bundle: ${BUNDLE_OUT}"
ls -lh "${BUNDLE_OUT}"

if command -v biber >/dev/null 2>&1; then
  cp "$(command -v biber)" "${BIN_OUT}/biber"
  chmod +x "${BIN_OUT}/biber"
  echo "==> Staged biber sidecar: ${BIN_OUT}/biber"
  "${BIN_OUT}/biber" --version || true
else
  echo "note: biber not found on PATH; BibTeX works offline natively without it."
  echo "      For BibLaTeX (backend=biber), place the version-matched macOS biber binary at ${BIN_OUT}/biber."
fi

echo "==> Done! Test offline with:"
echo "    LRC_BUNDLE_PATH=\"$(pwd)/${BUNDLE_OUT}\" lrc build \"${FIXTURE_DIR}\" --offline"
