---
name: Doc2Excel
description: Workspace Desk — a calm Material 3 desk where the photo and the numbers lead.
colors:
  canvas: "#f4f6f9"
  surface: "#ffffff"
  surface-low: "#f8fafc"
  surface-high: "#eef2f6"
  surface-highest: "#e4e9f0"
  photo-ground: "#eaedf2"
  text: "#1f1f1f"
  muted: "#5f6368"
  faint: "#80868b"
  outline: "#c4c7c5"
  outline-var: "#e1e3e1"
  primary: "#0b57d0"
  primary-hover: "#0842a0"
  primary-container: "#d3e3fd"
  on-primary-container: "#041e49"
  inverse: "#202124"
  red: "#d93025"
  red-press: "#b3261e"
  ok-bg: "#e6f4ea"
  ok-text: "#137333"
  warn-bg: "#fef7e0"
  warn-text: "#b06000"
  err-bg: "#fce8e6"
  err-text: "#b3261e"
typography:
  body:
    fontFamily: "Atkinson Next, Google Sans Text, Segoe UI, Microsoft YaHei UI, sans-serif"
    fontSize: "14px"
    fontWeight: 400
    lineHeight: 1.45
  title:
    fontFamily: "Atkinson Next, Segoe UI, Microsoft YaHei UI, sans-serif"
    fontSize: "27px"
    fontWeight: 700
    lineHeight: 1.2
  review-data:
    fontFamily: "Atkinson Next, Segoe UI, Microsoft YaHei UI, sans-serif"
    fontSize: "21px"
    fontWeight: 600
    lineHeight: 1.3
  ocr-text:
    fontFamily: "Consolas, Microsoft YaHei UI, monospace"
    fontSize: "19.5px"
    fontWeight: 400
    lineHeight: 1.5
  label:
    fontFamily: "Atkinson Next, Segoe UI, Microsoft YaHei UI, sans-serif"
    fontSize: "12.5px"
    fontWeight: 500
    lineHeight: 1.4
rounded:
  sm: "6px"
  md: "10px"
  lg: "16px"
  xl: "24px"
  pill: "999px"
spacing:
  xs: "4px"
  sm: "8px"
  md: "14px"
  lg: "20px"
  xl: "28px"
components:
  button-primary:
    backgroundColor: "{colors.primary}"
    textColor: "{colors.surface}"
    rounded: "{rounded.pill}"
    padding: "8px 16px"
  button-primary-hover:
    backgroundColor: "{colors.primary-hover}"
  button-danger:
    backgroundColor: "{colors.red}"
    textColor: "{colors.surface}"
    rounded: "{rounded.pill}"
  button-secondary:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.text}"
    rounded: "{rounded.pill}"
    padding: "8px 16px"
  button-on:
    backgroundColor: "{colors.primary-container}"
    textColor: "{colors.on-primary-container}"
  shell:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.text}"
    height: "66px"
  inbox-row-open:
    backgroundColor: "{colors.primary-container}"
  tab-active:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.on-primary-container}"
    rounded: "{rounded.pill}"
  floating-toolbar:
    backgroundColor: "{colors.inverse}"
    textColor: "{colors.surface}"
    rounded: "{rounded.pill}"
---

# Doc2Excel design system

## Overview

A working tool for one person checking a handful of supplier bills a day. A
slim white header carries the batch as a row of pill stations — All, Read,
Build, Review, Confirmed — with a count on each, then compact branch pills for
Excel, DynaMod and ERP. Below it the desk is three work areas: the inbox, the
original photo, and the recognised table. Confirm & next moves the bill one
station on and opens the next. The look follows Google Material 3 / Workspace:
tonal surfaces instead of hard lines, one blue for action, ordinary web
controls.

## Colors

Calm and light: surfaces separate areas by tone, Google Blue marks action, and
semantic colours carry meaning only.

- **canvas / surface** — the canvas is a light Workspace grey; work areas,
  dialogs and cards are white; side panels and table headers use
  surface-low / surface-high.
- **primary (Google Blue)** — the single primary action in a view (Confirm &
  next, Save, Update) and focus rings. Selected things (open inbox row, active
  tab, current station, toggled filter) use primary-container with
  on-primary-container text.
- **inverse** — floating things that sit on the photo: the photo toolbar and
  the toast.
- **red** — destructive confirms only (Delete, Discard).
- Status uses the Google semantic pairs: ok (confirmed, totals add up), warn
  (needs check, missing key), err (failed). Text on colour is the pair's own
  dark tone, never grey.
- Branch dots: Excel green, DynaMod amber, ERP blue.

## Typography

Atkinson Hyperlegible Next, self-hosted in `app/web/fonts/` (OFL), chosen for
unmistakable 0/O and 1/l/I in invoice numbers. Chinese falls back to Microsoft
YaHei UI. One face on a strict ladder: 12.5 labels, 14 body, 16 headings,
21 review data (the 1.5x rule for recognised content), 27 the bill title.
OCR text stays monospace because it is data. Tabular figures for every number.

## Layout

Header 66px. Inbox 320px (280px under 1300px) with a search box and a "needs
check" toggle under its heading. Photo and result split by a draggable,
keyboard-resizable divider (default 44%, 20-80%). Under 1440px stations and
pickers tighten; under 1300px picker captions hide (the missing-key chip always
stays), branch pills shrink but stay, toolbars go icon-only and the next-bill
hint hides. Minimum window 1000x640 has no horizontal overflow.

## Elevation & Depth

Areas are told apart by surface tone first, 1px outline-var lines second.
Shadows are Material levels: level 1 on primary buttons and the selected
station, level 2 on the photo sheet, pop on popovers, menus and the floating
toolbar, dialog on modals.

Things that float over content are frosted glass (`blur(16px) saturate(180%)`
with a thin inner highlight): dark glass for the photo dock, the selection
dock and the phone popover, light glass for menus. The header does not float
over anything, so it stays solid white. Behind a dialog the scrim blurs the
desk and the desk steps back to `scale(0.99)`.

## Motion

One gentle spring (`--spring`, a CSS `linear()` curve, ~7% overshoot) for
things that enter and for press release; 140-240ms; nothing ever blocks
input. What moves:

- the pill behind the current station and the current tab slides to it;
- a station count ticks once when its number changes;
- a document that just arrived slides into the inbox, a deleted one slides
  out; rows shown or hidden by search and filters appear at once;
- the selection dock rises from the bottom of the inbox;
- a different bill slides in once, its header fields settle in a 20ms stagger;
- the proof line pulses green once when an edit makes the totals agree;
- a soft shimmer over the photo while a page image loads (after 150ms);
- empty-state cards catch a soft blue edge light under the pointer.

Typing, adding rows, undo, polling and filtering never animate. Everything
above turns off under `prefers-reduced-motion`.

## Shapes

Buttons, chips, tabs, search and toolbars are pills. Radius 10 for inputs,
selects and cards, 16 for popovers and panels, 24 for dialogs. Status markers
differ by shape as well as colour: ring = waiting for review, filled = done,
dashed spinning ring = processing, triangle = error.

## Components

- **Station pills** (header): buttons that filter the inbox; the current
  station has a blue dot with a primary-container halo.
- **Inbox**: collapses to a 52px rail (remembered per viewer); search (title, file name, ref, amount), "needs check" toggle
  (errors, warnings, failed ERP sends), rows with checkbox, status marker,
  title + meta, amount, delete on hover.
- **Selection bar**: appears only when documents are ticked; Excel / DynaMod / ERP.
- **Phone popover**: grows from the Phone button; QR, address picker, count.
- **Review**: floating inverse photo toolbar (zoom out, zoom level — click for
  100% — zoom in, fit width, view-only rotate, rotate and re-read left/right);
  Table / OCR text pill tabs; header fields as a grid of cards; proof line for
  totals; action bar with Edit, Re-run menu, and Confirm & next.
- **Confirm dialog**: in-app replacement for `confirm()`; red action for
  destructive choices with focus on Cancel; Esc and the scrim cancel.
- **Settings**: section nav on surface-low with a status line per section; one
  form at a time. The missing-key chip in the header opens it on AI.

## Keyboard

Ctrl+Enter confirms, Esc closes the top layer or leaves edit mode (asking
first if there are changes), Ctrl+Z undoes a table change when the focused
field itself has nothing to undo.

## Do's and Don'ts

- Do keep Google Blue for the one primary action per view.
- Do show status with shape and colour together.
- Do use the in-app confirm dialog, never native `confirm()` / `alert()`.
- Do keep motion to the list under Motion; honour `prefers-reduced-motion`.
- Don't animate polling updates, typing, filtering or table edits; a tab
  switch moves only its pill, never the content.
- Don't add side stripes, eyebrow labels, glyph icons or gradient text.
- Don't load anything from the network: the app runs offline.
