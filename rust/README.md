# Doc2Excel, Rust build (both editions)

Both editions of Doc2Excel, ported from the Python code base in `app/`:

* **Doc2Excel** (public, the default build): recognise, review, export to Excel.
* **Doc2Excel Pro** (`--features pro`): also SmartAcc DynaMod (进单整理表 + one
  import file per bill) and "send to AI ERP".

Each serves the same page (`app/web`, embedded at build time) and keeps the
identity of its Python build (folders, credential names, single-instance lock
and update channel: `Doc2ExcelApp` for public, `Doc2Excel` for Pro), so an
installed Python release upgrades in place with its settings, keys and
documents. The public build carries none of the Pro code.

| | Python build (public) | Rust build |
|---|---|---|
| `Doc2Excel.exe` | ~127 MB | ~55 MB |
| Installer | ~120 MB | ~25 MB |
| First start | unpacks Python first (a few seconds) | immediate |

## Pieces

| File | Role | Python counterpart |
|---|---|---|
| `main.rs` | entry point: window, `--process` CLI, `--server-only` | `main.py` |
| `window.rs` | WebView2 window (wry/tao) + the `window.pywebview.api` bridge | pywebview |
| `server.rs` | local HTTP server (axum) with the same routes and security rules | `server.py` |
| `store.rs` | document queue, worker thread, `state.json` (same format) | `store.py` |
| `ocr.rs` | PP-OCRv4 detection / direction / recognition on ONNX Runtime, vision LLM | `ocr.py` + RapidOCR |
| `pages.rs` | images (EXIF, multi-page TIFF, HEIC via Windows), PDFs via PDFium | `ocr.py` |
| `enhance.rs` | page crop + lighting clean-up (imageproc) | `enhance.py`, `layout.py` |
| `layout.rs`, `structure.rs`, `table.rs` | offline table rules, AI table building | `layout.py`, `structure.py` |
| `exporter.rs` | formatted `.xlsx` (rust_xlsxwriter) | `exporter.py` |
| `config.rs`, `keystore.rs` | `.env` settings, keys in Windows Credential Manager | `config.py`, `keystore.py` |
| `edition.rs` | which edition: name, folders, update repo, destinations | `edition.py` |
| `dynamod.rs` (Pro) | SmartAcc DynaMod: bills, 进单整理表, import files | `dynamod.py`, `destinations/dynamod.py` |
| `xlsxedit.rs` (Pro) | fills the user's own 进单整理模板 in place, formulas and formats kept | openpyxl |
| `erp.rs` (Pro) | AI ERP client (scan-queue upload) | `erp.py`, `destinations/erp.py` |
| `sources.rs`, `updater.rs` | watched folder, WIA scanner, LAN addresses, self-update | `sources.py`, `updater.py` |

The OCR models are RapidOCR's (`models/`, PaddleOCR PP-OCRv4, Apache-2.0) and
are compiled into the exe, as are Microsoft's `onnxruntime.dll`
(`fetch-onnxruntime.ps1`) and `pdfium.dll` (`fetch-pdfium.ps1`), both unpacked
once into `%LOCALAPPDATA%\<id>\bin` and loaded at run time.

ONNX Runtime is NOT linked statically: the static library the `ort` crate
downloads is compiled for AVX CPUs, and 1.5.0-1.5.3 crashed at start-up
(0xC000001D) on PCs without AVX (Intel Pentium G3260). Microsoft's DLL picks
its AVX kernels at run time. `tests/cpu_compat_check.py` (release workflow)
fails any build whose start-up code uses AVX.

## Build and test

Needs Rust (stable, 1.92+) and, for the installer, NSIS.

```powershell
powershell -ExecutionPolicy Bypass -File rust\fetch-pdfium.ps1     # once: PDFium into rust\vendor
cd rust; cargo test --release; cargo test --release --features pro; cd ..   # unit tests, both editions
powershell -ExecutionPolicy Bypass -File rust\build.ps1 -Version 1.1.0 [-Edition internal]   # dist\Doc2Excel.exe + installer
.\.venv\Scripts\python tests\rust_server_test.py dist\Doc2Excel.exe  # security + API, over HTTP
.\.venv\Scripts\python tests\real_docs_eval.py --rust                # OCR accuracy vs the Python build
```

`D2X_WEB_DIR=app\web` serves the page from disk while developing;
`Doc2Excel.exe --server-only` runs without a window.
