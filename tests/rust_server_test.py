"""Black-box tests for the Rust build (rust/): starts Doc2Excel.exe --server-only
with throw-away folders and an in-memory key store, then checks the security
rules and the API the page uses, over HTTP only. Works for both editions: the
public "Doc2Excel" and "Doc2Excel Pro" (cargo build --features pro), which
also gets its SmartAcc DynaMod and AI ERP flows checked (the ERP is a fake one
on this PC).

    cd rust && cargo build --release [--features pro]
    .venv\\Scripts\\python tests\\rust_server_test.py [path\\to\\Doc2Excel.exe]
"""
from __future__ import annotations

import http.client
import io
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXE = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "target" / "release" / "Doc2Excel.exe"
TMP = Path(tempfile.mkdtemp(prefix="d2x_rs_"))
PORT = 18900 + os.getpid() % 80
FAKE_KEY = "sk-test-" + uuid.uuid4().hex

SETTINGS = TMP / "settings.env"  # the per-user settings file (D2X_SETTINGS_DIR)
SETTINGS.write_text(
    f"LLM_BASE_URL=https://api.deepseek.com\nLLM_API_KEY={FAKE_KEY}\nLLM_MODEL=deepseek-chat\n", encoding="utf-8")
env = dict(os.environ, LOCALAPPDATA=str(TMP / "appdata"), D2X_BASE_DIR=str(TMP), D2X_SETTINGS_DIR=str(TMP), D2X_KEYSTORE="memory",
           D2X_AI_MODE="offline", D2X_SERVER_PORT=str(PORT), D2X_WATCH_DIR=str(TMP / "watch"), USERPROFILE=str(TMP))
proc = subprocess.Popen([str(EXE), "--server-only"], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                        encoding="utf-8")
line = proc.stdout.readline()
m = re.search(r"serving on (\d+) \[(.*)\]", line)
if not m:
    print("server did not start:", line, proc.stdout.read())
    sys.exit(1)
PORT = int(m.group(1))
TOKEN = re.search(r"/m/([\w-]+)", m.group(2)).group(1)
LAN = next((ip for ip in re.findall(r"//([\d.]+):", m.group(2)) if not ip.startswith("127.")), None)

results: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = ""):
    results.append((name, bool(ok), detail))


def req(method, path, *, host=None, headers=None, body=None, ip="127.0.0.1"):
    conn = http.client.HTTPConnection(ip, PORT, timeout=60)
    h = {"Host": host or f"127.0.0.1:{PORT}"}
    h.update(headers or {})
    conn.request(method, path, body=body, headers=h)
    r = conn.getresponse()
    data = r.read()
    conn.close()
    return r.status, {k.lower(): v for k, v in r.getheaders()}, data  # header names are case-insensitive


def multipart(files: list[tuple[str, bytes, str]]):
    b = "----d2x" + uuid.uuid4().hex
    out = io.BytesIO()
    for name, data, ctype in files:
        out.write(f'--{b}\r\nContent-Disposition: form-data; name="files"; filename="{name}"\r\n'
                  f"Content-Type: {ctype}\r\n\r\n".encode())
        out.write(data + b"\r\n")
    out.write(f"--{b}--\r\n".encode())
    return out.getvalue(), {"Content-Type": f"multipart/form-data; boundary={b}"}


def fake_erp():
    """A stand-in AI ERP on this PC: token "good" works, anything else is 401."""
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    seen = []

    class H(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def _send(self, code, obj):
            b = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(b)))
            self.end_headers()
            self.wfile.write(b)

        def do_GET(self):
            if self.headers.get("Authorization") != "Bearer good":
                return self._send(401, {"error": {"code": "unauthorized", "message": "no"}})
            self._send(200, {"ok": True, "user": "tester", "company_id": 7, "queue": 3})

        def do_POST(self):
            body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
            if self.headers.get("Authorization") != "Bearer good":
                return self._send(401, {"error": {"code": "unauthorized", "message": "no"}})
            seen.append(body)
            if len(seen) > 1:  # the same document again
                return self._send(200, {"already_uploaded": True, "id": 41})
            self._send(201, {"id": 40 + len(seen)})

    srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, seen


def dm_template(path: Path):
    """The stand-in 进单整理模板 of tests/dynamod_test.py."""
    from openpyxl import Workbook
    wb = Workbook()
    h = wb.active
    h.title = "表头"
    h.append(["单据ID", "类型", "供应商名称", "Supplier ID", "供应商单号", "日期", "Terms", "小计", "SST",
              "Rounding", "总额", "明细合计", "差额", "Cent Adj", "状态", "备注"])
    d = wb.create_sheet("明细")
    d.append(["Supplier ID", "Location ID", "Barcode", "Unit Price", "Quantity", "单据ID", "行号", "货号", "品名",
              "印刷条码", "手写条码", "系统条码", "单位", "数量", "每单位PCS", "PCS", "行金额", "售价", "标记", "检查"])
    d.append(["=IF(F2=\"\",\"\",\"S\")", None, None, None, None, None, None, None, None, None, None, None, None,
              None, None, "=IF(N2=\"\",\"\",N2*IF(O2=\"\",1,O2))"])
    s = wb.create_sheet("供应商")
    s.append(["关键字", "Supplier ID"])
    s.append(["SINAR JAYA TRADING", "SJT1"])
    b = wb.create_sheet("条码对照")
    b.append(["KEY", "Supplier ID", "货号", "单据品名", "系统条码", "系统品名", "每单位PCS", "备注"])
    wb.save(path)


def pro_checks(ids):
    from openpyxl import load_workbook
    # ---- AI ERP ----
    st, _, body = req("POST", "/api/erp/ping", headers=K, body=b"{}")
    check("ERP ping, not set up: not_configured", st == 200 and json.loads(body).get("code") == "not_configured")
    st, _, body = req("POST", "/api/destinations/erp/send", headers=K, body=json.dumps({"ids": ids}))
    r = json.loads(body)
    check("ERP send, not set up: stops at the first file", st == 200 and len(r["results"]) == 1
          and r["results"][0]["code"] == "not_configured" and r["results"][0]["state"] == "failed")
    srv, seen = fake_erp()
    url = f"http://127.0.0.1:{srv.server_address[1]}"
    st, _, body = req("POST", "/api/settings", headers=K, body=json.dumps({"ERP_URL": url, "ERP_TOKEN": "bad"}))
    check("ERP token is a secret", st == 200 and json.loads(body).get("ERP_TOKEN_SET") is True and "bad" not in body.decode()
          and "ERP_TOKEN=bad" not in SETTINGS.read_text(encoding="utf-8"))
    st, _, body = req("POST", "/api/settings", headers=K, body=json.dumps({"ERP_URL": "https://evil.example"}))
    check("moving the ERP host needs the token again", st == 400 and json.loads(body)["field"] == "ERP_TOKEN")
    st, _, body = req("POST", "/api/destinations/erp/test", headers=K, body=b"{}")
    check("ERP test: revoked token -> unauthorized", st == 200 and json.loads(body).get("code") == "unauthorized")
    st, _, body = req("POST", f"/api/doc/{ids[0]}/erp", headers=K, body=b"{}")
    check("ERP send: bad token reported", st == 200 and json.loads(body).get("code") == "unauthorized")
    req("POST", "/api/settings", headers=K, body=json.dumps({"ERP_URL": url, "ERP_TOKEN": "good"}))
    st, _, body = req("POST", "/api/erp/ping", headers=K, body=b"{}")
    p = json.loads(body)
    check("ERP ping: user and queue", p.get("ok") is True and p.get("user") == "tester" and p.get("queue") == 3)
    st, _, body = req("POST", f"/api/doc/{ids[0]}/erp", headers=K, body=b"{}")
    r = json.loads(body)
    check("ERP send: the original file goes", st == 200 and r.get("state") == "sent" and r.get("erp_id") == 41
          and seen and b'name="file"' in seen[0])
    st, _, body = req("POST", f"/api/doc/{ids[0]}/erp", headers=K, body=b"{}")
    check("ERP send twice: already there", json.loads(body).get("state") == "already")
    docs = {d["id"]: d for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"]}
    check("ERP result kept per document", docs[ids[0]]["erp_state"] == "already"
          and docs[ids[0]]["deliveries"]["erp"]["state"] == "already" and json.loads(req("GET", "/api/state", headers=K)[2])["erp_ready"])
    srv.shutdown()

    # ---- SmartAcc DynaMod ----
    st, _, body = req("POST", "/api/dynamod/export", headers=K, body=json.dumps({"ids": ids, "path": str(TMP / "z.xlsx")}))
    check("DynaMod without a work sheet template", st == 400 and json.loads(body)["error"] == "dm_workbook_missing")
    tpl = TMP / "模板.xlsx"
    dm_template(tpl)
    opp = TMP / "opp"
    req("POST", "/api/settings", headers=K, body=json.dumps({"DYNAMOD_WORKBOOK": str(tpl), "DYNAMOD_OUT_DIR": str(opp)}))
    s = json.loads(req("GET", "/api/state", headers=K)[2])
    check("DynaMod ready once the template is set", [d["ready"] for d in s["destinations"] if d["id"] == "dynamod"] == [True])
    st, _, body = req("POST", "/api/dynamod/export", headers=K, body=json.dumps({"ids": ids}))
    check("DynaMod export: path required", st == 400 and json.loads(body)["error"] == "path_required")
    out = TMP / "整理.xlsx"
    st, _, body = req("POST", "/api/dynamod/export", headers=K, body=json.dumps({"ids": ids, "path": str(out)}))
    r = json.loads(body)
    check("DynaMod export: 整理表 written", st == 200 and r["ok"] and out.exists() and len(r["results"]) == len(ids),
          body.decode()[:300])
    wb = load_workbook(out)
    det = wb["明细"]
    check("DynaMod 整理表: bills in 明细, formulas kept", det["F2"].value and str(det["P2"].value).startswith("=")
          and str(det["A2"].value).startswith("="))
    docs = {d["id"]: d for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"]}
    check("DynaMod result kept per document", all(docs[i]["deliveries"]["dynamod"]["state"] in ("made", "check") for i in ids))
    st, _, body = req("POST", "/api/dynamod/from_workbook", headers=K, body=json.dumps({"path": str(TMP / "nope.xlsx")}))
    check("DynaMod read-back: bad path", st == 400 and json.loads(body)["error"] == "bad_path")
    st, _, body = req("POST", "/api/dynamod/from_workbook", headers=K, body=json.dumps({"path": str(out)}))
    r = json.loads(body)
    check("DynaMod read-back: uncalculated -> note, no files", st == 200 and r["notes"] and not any(x["ok"] for x in r["results"]))
    st, _, body = req("POST", "/api/destinations/dynamod/send", headers=K, body=json.dumps({"ids": ids, "options": {}}))
    check("generic DynaMod send: path required", st == 400 and json.loads(body)["error"] == "path_required")

    # ---- DynaMod barcode export (Stock Maintenance -> Excel) ----
    r = json.loads(req("GET", "/api/dynamod/stock", headers=K)[2])
    check("stock export: not set", r["set"] is False and r["learned"] == 0, str(r))
    from openpyxl import Workbook
    stock = TMP / "stock.xlsx"
    wb = Workbook()
    ws = wb.active
    ws.append(["Stock ID", "Description", "Bar Code", "Main Supplier"])
    ws.append(["12-08-015-0", "MW 1PC TUNA BUN", 955699622233, "MIGHTY BAKERY SDN BHD"])
    ws.append(["955699611128", "1PC C/CAKE CHOCOLATE", None, "MIGHTY BAKERY SDN BHD"])
    wb.save(stock)
    req("POST", "/api/settings", headers=K, body=json.dumps({"DYNAMOD_STOCK_FILE": str(stock)}))
    r = json.loads(req("GET", "/api/dynamod/stock", headers=K)[2])
    check("stock export: read", r.get("ok") and r["items"] == 2 and r["barcodes"] == 2 and r["suppliers"] == 1, str(r))
    # a confirmed table teaches its barcodes (only ones in the export)
    t = {"title": "MIGHTY BAKERY SDN BHD", "fields": [], "columns": ["Barcode", "Product", "Qty"],
         "rows": [["955699622233", "#MW 1PC TUNA", "2"], ["955000000000", "NOT IN DYNAMOD", "1"]]}
    st, _, _ = req("PUT", f"/api/doc/{ids[1]}/table", headers=K, body=json.dumps({"table": t, "confirmed": True}))
    r = json.loads(req("GET", "/api/dynamod/stock", headers=K)[2])
    learned = list(TMP.rglob("learned_barcodes.json"))
    saved = json.loads(learned[0].read_text(encoding="utf-8")) if learned else []
    check("confirmed barcodes learned", st == 200 and r.get("learned") == 1 and len(saved) == 1
          and saved[0]["barcode"] == "955699622233" and saved[0]["name"] == "MW1PCTUNA", str((r, saved)))
    st, _, body = req("POST", "/api/dynamod/learned/clear", headers=K, body=b"{}")
    r = json.loads(req("GET", "/api/dynamod/stock", headers=K)[2])
    check("learned barcodes cleared", st == 200 and json.loads(body)["cleared"] == 1 and r["learned"] == 0
          and json.loads(learned[0].read_text(encoding="utf-8")) == [], body)
    st, _, _ = req("POST", "/api/dynamod/learned/clear", body=b"{}")
    check("clearing needs the key", st == 403)
    req("POST", "/api/settings", headers=K, body=json.dumps({"DYNAMOD_STOCK_FILE": str(TMP / "gone.xlsx")}))
    r = json.loads(req("GET", "/api/dynamod/stock", headers=K)[2])
    check("stock export: missing file reported", r.get("set") and r.get("ok") is False and r.get("error"), str(r))
    req("POST", "/api/settings", headers=K, body=json.dumps({"DYNAMOD_STOCK_FILE": ""}))


try:
    # ---------------- the page and its key ----------------
    st, hd, page = req("GET", "/")
    check("page loads from this PC", st == 200)
    KEY = re.search(rb'name="d2x-key" content="([^"]+)"', page).group(1).decode()
    check("page carries a per-launch key", len(KEY) >= 30 and b"__D2X_KEY__" not in page)
    check("CSP on every response", "default-src 'self'" in hd.get("content-security-policy", ""))
    check("no-referrer + nosniff + DENY",
          hd.get("referrer-policy") == "no-referrer" and hd.get("x-content-type-options") == "nosniff"
          and hd.get("x-frame-options") == "DENY")
    K = {"X-D2X-Key": KEY, "Content-Type": "application/json"}

    st, _, _ = req("GET", "/", host="evil.example")
    check("DNS rebinding: foreign Host header refused (page)", st == 403)
    st, _, _ = req("GET", "/api/state", host=f"evil.example:{PORT}", headers=K)
    check("DNS rebinding: foreign Host refused (API, even with key)", st == 403)
    st, _, _ = req("GET", "/api/state")
    check("API without key refused", st == 403)
    st, _, _ = req("GET", "/api/state", headers={"X-D2X-Key": "wrong" + KEY[5:]})
    check("API with wrong key refused", st == 403)
    st, _, _ = req("GET", f"/api/state?k={KEY}")
    check("?k= works for GET", st == 200)
    st, _, _ = req("POST", f"/api/settings?k={KEY}", body=b"{}", headers={"Content-Type": "application/json"})
    check("?k= is not accepted for POST", st == 403)
    st, _, _ = req("GET", "/static/../app.js")
    st2, _, _ = req("GET", "/static/..%2fapp.js")
    check("static: no path traversal", st == 404 and st2 == 404)
    st, hd, _ = req("GET", "/static/app.js")
    check("static files served with their type", st == 200 and "javascript" in hd.get("content-type", ""))
    if LAN:
        st, _, _ = req("GET", "/", ip=LAN, host=f"127.0.0.1:{PORT}")
        check("page refused from the LAN", st == 403)
        st, _, _ = req("GET", "/api/state", ip=LAN, host=f"127.0.0.1:{PORT}", headers=K)
        check("API refused from the LAN even with the key", st == 403)

    st, _, body = req("GET", "/api/state", headers=K)
    s = json.loads(body)
    PRO = s["edition"] == "internal"
    APP_ID = "Doc2Excel" if PRO else "Doc2ExcelApp"
    if PRO:
        check("state: Pro edition", s["app_name"] == "Doc2Excel Pro"
              and [d["id"] for d in s["destinations"]] == ["excel", "dynamod", "erp"] and s["erp_ready"] is False
              and [d["needs_path"] for d in s["destinations"]] == [True, True, False])
    else:
        check("state: public edition", s["edition"] == "public" and s["app_name"] == "Doc2Excel"
              and [d["id"] for d in s["destinations"]] == ["excel"] and s["erp_ready"] is False)
    check("data folder is the edition's", (TMP / "appdata" / APP_ID).is_dir())
    check("state: phone URL carries the token", all(TOKEN in u for u in s["phone_urls"]))

    # ---------------- settings: secrets never come back ----------------
    st, _, body = req("GET", "/api/settings", headers=K)
    sv = json.loads(body)
    check("settings never return a key", FAKE_KEY not in body.decode() and sv.get("LLM_API_KEY_SET") is True
          and "LLM_API_KEY" not in sv)
    check("plain-text key moved out of .env", FAKE_KEY not in SETTINGS.read_text(encoding="utf-8"))
    st, _, body = req("POST", "/api/settings", headers=K,
                      body=json.dumps({"LLM_BASE_URL": "https://evil.example/v1", "LLM_API_KEY": ""}))
    check("moving the AI host needs the key again", st == 400 and json.loads(body)["error"] == "key_required")
    st, _, body = req("POST", "/api/settings", headers=K, body=json.dumps({"LLM_MODEL": "Gemini 2.5 Flash"}))
    check("display names refused as model IDs", st == 400 and json.loads(body)["error"] == "bad_model")
    st, _, body = req("POST", "/api/settings", headers=K, body=json.dumps({"UI_LANG": "en", "BOGUS": "x"}))
    check("settings save known keys only", st == 200 and json.loads(body)["UI_LANG"] == "en"
          and "BOGUS" not in SETTINGS.read_text(encoding="utf-8"))
    st, _, body = req("POST", "/api/settings", headers=K, body=json.dumps({"ERP_URL": "http://x", "DYNAMOD_OUT_DIR": "C:\\x"}))
    env_text = SETTINGS.read_text(encoding="utf-8")
    if PRO:
        check("Pro settings: DynaMod + ERP keys", st == 200 and "DYNAMOD_OUT_DIR=C:\\x" in env_text and "ERP_URL=http://x" in env_text
              and json.loads(body).get("ERP_TOKEN_SET") is False and json.loads(body).get("DYNAMOD_LOCATION") == "HQ")
    else:
        check("public settings: no Pro keys", st == 200 and "ERP_URL" not in env_text and "DYNAMOD" not in env_text
              and "ERP_TOKEN_SET" not in json.loads(body))

    # ---------------- phone ----------------
    st, _, _ = req("GET", "/m/wrongtoken", ip=LAN or "127.0.0.1", host=f"{LAN or '127.0.0.1'}:{PORT}")
    check("phone page: wrong token 404", st == 404)
    st, _, body = req("GET", f"/m/{TOKEN}", ip=LAN or "127.0.0.1", host=f"{LAN or '127.0.0.1'}:{PORT}")
    check("phone page: right token from the LAN", st == 200 and b"<html" in body.lower())
    st, hd, _ = req("GET", f"/m/{TOKEN}/font/atkinson-next-latin.woff2", ip=LAN or "127.0.0.1",
                    host=f"{LAN or '127.0.0.1'}:{PORT}")
    check("phone font", st == 200 and hd.get("content-type") == "font/woff2")
    st, _, _ = req("GET", f"/m/{TOKEN}/font/..%5c..%5capp.js")
    check("phone font: nothing else", st == 404)
    png = (ROOT / "samples" / "sample_invoice.png").read_bytes()
    data, h = multipart([("image.png", png, "image/png"), ("evil.exe", b"MZ", "application/octet-stream")])
    st, _, body = req("POST", f"/m/{TOKEN}/upload", body=data, headers=h, ip=LAN or "127.0.0.1",
                      host=f"{LAN or '127.0.0.1'}:{PORT}")
    up = json.loads(body)
    check("phone upload: image accepted, .exe rejected", st == 200 and len(up["added"]) == 1
          and up["rejected"] == ["evil.exe"])
    st, _, _ = req("POST", "/m/wrong/upload", body=data, headers=h)
    check("phone upload: wrong token 404", st == 404)
    phone_id = up["added"][0]

    st, hd, body = req("GET", f"/api/qr.png?u=http://evil.example/x", headers=K)
    check("QR only for this app's phone link", st == 400)
    st, hd, body = req("GET", "/api/qr.png", headers=K)
    check("QR code PNG", st == 200 and body[:4] == b"\x89PNG")

    # ---------------- documents ----------------
    data, h = multipart([("receipt.jpg", (ROOT / "samples" / "sample_receipt.jpg").read_bytes(), "image/jpeg"),
                         ("invoice.pdf", (ROOT / "samples" / "sample_invoice.pdf").read_bytes(), "application/pdf")])
    st, _, body = req("POST", "/api/upload", body=data, headers={"X-D2X-Key": KEY, **h})
    ids = json.loads(body)["added"] + [phone_id]
    check("desktop upload", st == 200 and len(ids) == 3)
    deadline = time.time() + 240
    while time.time() < deadline:
        docs = {d["id"]: d for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"]}
        if all(docs[i]["status"] in ("ready", "error") for i in ids):
            break
        time.sleep(1)
    check("documents processed", all(docs[i]["status"] == "ready" for i in ids),
          str([(docs[i]["name"], docs[i]["status"], docs[i]["error"]) for i in ids]))
    check("inbox shows ref and total", any(docs[i]["total"] for i in ids))
    check("phone photo renamed", docs[phone_id]["name"].startswith("phone_"))
    st, _, body = req("GET", f"/api/doc/{phone_id}", headers=K)
    d = json.loads(body)
    check("doc: table with rows, no ocr_pages", st == 200 and d["table"]["rows"] and "ocr_pages" not in d)
    st, hd, body = req("GET", f"/api/doc/{phone_id}/page/0.jpg?k={KEY}")
    check("page preview JPEG", st == 200 and body[:2] == b"\xff\xd8")
    st, _, _ = req("GET", f"/api/doc/{phone_id}/page/7.jpg?k={KEY}")
    check("missing page 404", st == 404)

    t = d["table"]
    t["rows"][0][0] = "=HYPERLINK(\"http://evil.example\",\"x\")"
    st, _, body = req("PUT", f"/api/doc/{phone_id}/table", headers=K, body=json.dumps({"table": t, "confirmed": True}))
    check("edit + confirm", st == 200 and json.loads(body)["ok"])
    st, _, _ = req("POST", f"/api/doc/{phone_id}/rotate", headers=K, body=json.dumps({"deg": 45}))
    check("rotate: only 90/-90/180", st == 400)

    # ---------------- OCR text: the user's corrections are kept ----------------
    st, _, body = req("PUT", f"/api/doc/{ids[0]}/text", headers=K, body=json.dumps({"text": "Item  | Qty | Amount\r\nTea | 2 | 5.00\n\n--- page 2 ---\nTotal | 5.00\n"}))
    check("OCR text saved", st == 200 and json.loads(body)["text"] == "Item  | Qty | Amount\nTea | 2 | 5.00\n\n--- page 2 ---\nTotal | 5.00")
    st, _, body = req("GET", f"/api/doc/{ids[0]}", headers=K)
    dd = json.loads(body)
    check("OCR text: marked edited, positions dropped", dd.get("text_edited") is True and dd.get("ocr_boxes") is None
          and dd.get("vision_tables") is None)
    st, _, body = req("PUT", f"/api/doc/{ids[0]}/text", headers=K, body=json.dumps({"text": 5}))
    check("OCR text: must be text", st == 400)
    st, _, _ = req("PUT", "/api/doc/nope/text", headers=K, body=json.dumps({"text": "x"}))
    check("OCR text: unknown doc 404", st == 404)

    out = TMP / "out" / "export.xlsx"
    st, _, body = req("POST", "/api/export", headers=K, body=json.dumps({"ids": ids, "mode": "both", "path": str(out)}))
    check("export to a path", st == 200 and out.exists())
    from openpyxl import load_workbook
    wb = load_workbook(out)
    cells = [c for ws in wb.worksheets for row in ws.iter_rows() for c in row if isinstance(c.value, str)
             and c.value.startswith("=HYPERLINK")]
    check("formula-looking text stays text", cells and all(c.data_type == "s" for c in cells))
    check("workbook sheets", wb.sheetnames[:2] == ["All rows", "Summary"] and len(wb.sheetnames) == 5)
    docs = {d["id"]: d for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"]}
    check("export recorded per document", all(docs[i]["deliveries"]["excel"]["state"] == "exported" for i in ids))
    st, hd, body = req("POST", "/api/export", headers=K, body=json.dumps({"ids": ids[:1]}))
    check("export without a path streams the file", st == 200 and body[:2] == b"PK"
          and "attachment" in hd.get("content-disposition", ""))
    st, _, body = req("POST", "/api/destinations/excel/send", headers=K,
                      body=json.dumps({"ids": ids[:1], "options": {"mode": "per_doc"}}))
    check("generic send: path required", st == 400 and json.loads(body)["error"] == "path_required")
    if not PRO:
        st, _, _ = req("POST", "/api/destinations/erp/send", headers=K, body=json.dumps({"ids": ids}))
        check("no ERP in the public edition", st == 404)
        st, _, _ = req("POST", "/api/dynamod/export", headers=K, body=b"{}")
        check("no DynaMod in the public edition", st == 404)
        st, _, _ = req("POST", f"/api/doc/{ids[0]}/erp", headers=K, body=b"{}")
        check("no ERP send route in the public edition", st == 404)
    else:
        pro_checks(ids)

    st, _, body = req("POST", f"/api/doc/{ids[0]}/redo", headers=K, body=json.dumps({"kind": "ai"}))
    check("re-run", st == 200)
    st, _, body = req("DELETE", f"/api/doc/{phone_id}", headers=K)
    check("delete", st == 200 and json.loads(body)["ok"])
    check("deleted file removed", not any((TMP / "appdata" / APP_ID / "inbox").glob(f"{phone_id}*")))

    # ---------------- watched folder ----------------
    (TMP / "watch").mkdir(exist_ok=True)
    (TMP / "watch" / "dropped.jpg").write_bytes((ROOT / "samples" / "sample_receipt.jpg").read_bytes())
    deadline = time.time() + 20
    found = False
    while time.time() < deadline and not found:
        time.sleep(1)
        found = any(d["name"] == "dropped.jpg" for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"])
    check("watched folder imports and moves the file",
          found and (TMP / "watch" / "imported" / "dropped.jpg").exists() and not (TMP / "watch" / "dropped.jpg").exists())

    # ---------------- bulk delete ----------------
    inbox = TMP / "appdata" / APP_ID / "inbox"

    def leftovers(i):
        return list(inbox.glob(f"{i}*")) + list((inbox / "preview").glob(f"{i}_*"))

    jpg = (ROOT / "samples" / "sample_receipt.jpg").read_bytes()
    data, h = multipart([(f"bulk{n}.jpg", jpg, "image/jpeg") for n in range(3)])
    st, _, body = req("POST", "/api/upload", body=data, headers={"X-D2X-Key": KEY, **h})
    a, b, c = json.loads(body)["added"]
    # a is still waiting or being read: cancelled and deleted
    st, _, body = req("POST", "/api/docs/delete", headers=K, body=json.dumps({"ids": [a, "nope", a, 7]}))
    r = json.loads(body)
    check("bulk delete: busy doc deleted, unknown ids failed", st == 200 and r["deleted"] == [a]
          and {"id": "nope", "error": "not_found"} in r["failed"] and {"id": 7, "error": "bad_id"} in r["failed"]
          and len(r["failed"]) == 2, body)
    deadline = time.time() + 240
    while time.time() < deadline:
        docs = {d["id"]: d for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"]}
        if all(docs[i]["status"] in ("ready", "error") for i in (b, c)):
            break
        time.sleep(1)
    req("GET", f"/api/doc/{b}/page/0.jpg?k={KEY}")  # leaves a preview image behind
    check("bulk delete: preview image made", any((inbox / "preview").glob(f"{b}_*")))
    check("bulk delete: cancelled doc stays gone", a not in docs and not leftovers(a), str(leftovers(a)))
    st, _, body = req("POST", "/api/docs/delete", headers=K, body=json.dumps({"ids": [b, c]}))
    r = json.loads(body)
    docs = {d["id"] for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"]}
    check("bulk delete: one request deletes them all", st == 200 and r["deleted"] == [b, c] and r["failed"] == []
          and b not in docs and c not in docs, body)
    check("bulk delete: files and previews removed", not leftovers(b) and not leftovers(c), str(leftovers(b) + leftovers(c)))
    st, _, body = req("POST", "/api/docs/delete", headers=K, body=json.dumps({"ids": []}))
    check("bulk delete: empty list", st == 200 and json.loads(body)["deleted"] == [] and json.loads(body)["failed"] == [])
    st, _, _ = req("POST", "/api/docs/delete", headers=K, body=b"{}")
    check("bulk delete: ids required", st == 400)
    st, _, _ = req("POST", "/api/docs/delete", body=json.dumps({"ids": [phone_id]}))
    check("bulk delete: key required", st == 403)

    st, _, body = req("GET", "/api/update/check", headers=K)
    u = json.loads(body)
    check("update check answers (dev build: never updates)", st == 200 and "current" in u
          and (u.get("dev") is True) == (u["current"] == "dev"))
finally:
    proc.kill()

w = max(len(n) for n, _, _ in results)
for n, ok, detail in results:
    print(f"{'PASS' if ok else 'FAIL'}  {n:<{w}}  {detail if not ok else ''}")
failed = [n for n, ok, _ in results if not ok]
print(f"\n{len(results) - len(failed)}/{len(results)} passed")
sys.exit(1 if failed else 0)
