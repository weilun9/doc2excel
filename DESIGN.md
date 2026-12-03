---
name: Doc2Excel
description: Desk Glass — an Apple-style desktop desk with concentric corners, borderless controls and frosted floating docks.
colors:
  canvas: "#f2f4f7"
  surface: "#ffffff"
  surface-low: "#f7f8fa"
  fill: "rgba(118,118,128,.10)"
  fill-hover: "rgba(118,118,128,.16)"
  photo-ground: "#e8ebf0"
  glass: "rgba(255,255,255,.82)"
  glass-dark: "rgba(28,28,30,.84)"
  text: "#1d1d1f"
  muted: "#6e6e73"
  faint: "#8e8e93"
  hairline: "rgba(0,0,0,.07)"
  primary: "#0071e3"
  primary-hover: "#0062c4"
  primary-container: "rgba(0,113,227,.12)"
  on-primary-container: "#004c99"
  red: "#ff3b30"
  ok-bg: "rgba(29,131,72,.11)"
  ok-text: "#156636"
  warn-bg: "rgba(230,126,0,.12)"
  warn-text: "#9e5600"
  err-bg: "rgba(255,59,48,.11)"
  err-text: "#c9251c"
typography:
  body:
    fontFamily: "-apple-system, SF Pro Text, Inter, Segoe UI Variable, Microsoft YaHei UI, sans-serif"
    fontSize: "14px"
    fontWeight: 400
    lineHeight: 1.45
  title:
    fontFamily: "Inter"
    fontSize: "24px"
    fontWeight: 700
    lineHeight: 1.2
  review-data:
    fontFamily: "Inter (cv05, cv08, zero, tnum)"
    fontSize: "18px"
    fontWeight: 600
    lineHeight: 1.3
  ocr-text:
    fontFamily: "SF Mono, Cascadia Mono, Consolas, Microsoft YaHei UI, monospace"
    fontSize: "15.5px"
    fontWeight: 400
    lineHeight: 1.6
  label:
    fontFamily: "Inter"
    fontSize: "12px"
    fontWeight: 600
    lineHeight: 1.4
rounded:
  chip: "8px"
  control: "10px"
  card: "12px"
  segment: "13px"
  dock: "18px"
  modal: "22px"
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
    rounded: "{rounded.control}"
    padding: "8px 14px"
  button-primary-hover:
    backgroundColor: "{colors.primary-hover}"
  button-danger:
    backgroundColor: "{colors.red}"
    textColor: "{colors.surface}"
    rounded: "{rounded.control}"
  button-fill:
    backgroundColor: "{colors.fill}"
    textColor: "{colors.text}"
    rounded: "{rounded.control}"
  button-plain:
    backgroundColor: "transparent"
    textColor: "{colors.text}"
  shell:
    backgroundColor: "{colors.glass}"
    textColor: "{colors.text}"
    height: "64px"
  inbox-row-open:
    backgroundColor: "{colors.primary-container}"
  segment-active:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.text}"
  floating-dock:
    backgroundColor: "{colors.glass-dark}"
    textColor: "#f5f5f7"
    rounded: "{rounded.dock}"
---

# Doc2Excel design system

## Overview

A working tool for one person checking a handful of supplier bills a day. A
slim frosted header carries the batch as a row of stations — All, Read,
Build, Review, Confirmed — with a count on each and an elastic underline under
the chosen one (no tray, no borders), then small branch chips for
Excel, DynaMod and ERP. Below it the desk is three work areas: the inbox, the
original photo, and the recognised table. Confirm & next moves the bill one
station on and opens the next. The look follows Apple's desktop apps:
concentric corners, borderless controls, hairlines instead of borders, frosted
glass only for things that float, one blue for action.

## Colors

- **canvas / surface** — light grey canvas, white work areas and cards,
  surface-low for side panels and table headers.
- **fill** — Apple's translucent system grey; every non-primary button,
  select, search box and segmented control sits on it (hover: fill-hover).
- **primary (#0071e3)** — the single primary action in a view (Confirm & next,
  Save, Update) and focus rings. Selected things (open inbox row, toggled
  branch, settings section) use primary-container.
- **glass-dark** — floating things over the photo or the inbox: photo dock,
  selection dock, phone popover, toast. **glass** — header, menus, action bar.
- **red** — destructive confirms only (Delete, Discard).
- Status pairs: ok (confirmed, totals add up), warn (needs check, missing
  key), err (failed). Text on colour is the pair's own dark tone, never grey.
- Branch dots: Excel green, DynaMod amber, ERP blue.

## Typography

System UI first (SF Pro on a Mac), then Inter, self-hosted in
`app/web/fonts/inter-latin.woff2` (OFL, `Inter-OFL.txt`), so Windows renders
Inter. Inter's `cv05` (tailed l) and `cv08` (serifed I) are on everywhere;
recognised data (field values, table cells, amounts, the bill title) also gets
`zero` (slashed 0) and `tnum`, so 0/O and 1/l/I never mix in invoice numbers.
Chinese falls back to Microsoft YaHei UI. Ladder: 12 labels, 13.5 body,
15.5 headings and table cells, 18 field values, 24 the bill title. OCR text is
monospace because it is data. The phone page still uses Atkinson Next.

## Layout

Header 64px. Inbox 316px (276px under 1300px) with a "needs check" toggle and
a search that rests as a magnifier at the right of that row and grows into the
field when clicked (or Ctrl+F), folding back when left empty; it can be collapsed away entirely, leaving a
small floating button at the top left of the work area (remembered per
viewer). Photo and result split by a draggable, keyboard-resizable divider
(default 44%, 20-80%). Under 1440px stations and pickers tighten; under 1300px
picker captions hide (the missing-key chip always stays), toolbars go
icon-only. The next-bill hint shrinks first and hides when the result pane is
640px or narrower, so Confirm & next always fits. Minimum window 1000x640 has
no horizontal overflow.

## Shapes: concentric corners

Outer radius = inner radius + padding, so nested corners stay parallel:

| Level | Where | Radius |
| --- | --- | --- |
| L1 | dialogs, phone popover, empty-state phone card | 22 (inner blocks 10-12) |
| L2 | photo dock (padding 4), selection dock (padding 11) | 18 (tools 14, buttons 7) |
| L2 | toast (padding 7) | 16 (button 9) |
| L2 | Table / OCR text tabs, padding 3 | 11 (pill inside 8) |
| L3 | inbox rows, field cards, table frame, empty-state cards | 12-16 |
| L4 | buttons, inputs, selects 10; small buttons 9; chips 8; counts 999 | |

Engines that support `corner-shape: squircle` get continuous corners on
dialogs, docks, cards, rows, buttons and segmented controls.

Status markers differ by shape as well as colour: ring = waiting for review,
filled = done, two counter-turning rings = processing, triangle = error.

## Buttons

- **Plain** (Copy, Save, Send, Edit, photo tools): no border, no fill; a soft
  rounded fill appears on hover; press scales to 0.95.
- **Filled** (Files, Phone, Scanner, Excel / DynaMod / ERP, Re-run): no
  border, translucent system grey.
- **Primary** (Confirm & next, Save, Update): solid blue with a faint top
  highlight and a soft blue shadow.
No button has an outline. Icons are Lucide (ISC, notice in `index.html`),
1.75 stroke, round caps, inlined as a sprite.

## Elevation & Depth

Hairlines (`0 0 0 .5px`) and a top inner highlight replace 1px borders.
Shadows: level 1 on cards and the active segment, level 2 on the photo sheet,
pop on docks and popovers, dialog on modals. Frosted glass
(`blur(18px) saturate(180%)`) only on things that float or sit over scrolling
content. Behind a dialog the scrim blurs and the desk steps back to
`scale(0.99)`.

## Motion

Spring easing (`--ease-spring`) for things that enter and for press release;
140-240ms; nothing ever blocks input. What moves:

- the header underline moves to the chosen station on two springs: the end
  on the side it travels toward leads (340ms, slight overshoot), the other
  follows 90ms later and slower (520ms), so the line stretches toward the
  target and draws in behind it — it never jumps, the eye never loses it;
- the pill behind the current tab slides to it;
- the search magnifier grows into the field (same element, width springs
  open, text fades in after) and folds back into the icon;
- a station count ticks once when its number changes;
- a document that just arrived slides into the inbox, a deleted one slides
  out; rows shown or hidden by search and filters appear at once;
- the selection dock rises from the bottom of the inbox;
- a different bill slides in once, its header fields and table rows settle in
  a short stagger; the inbox staggers in on first load, the empty desk's cards
  when it appears;
- the proof line pulses once when an edit makes the totals agree;
- a shimmer on the photo while a page image loads;
- empty-state cards catch a soft blue light under the pointer;
- photo-dock icons grow slightly on hover without moving their neighbours.

Typing, adding rows, undo, polling, filtering and collapsing the inbox never
animate. Everything above turns off under `prefers-reduced-motion`.

## Components

- **Stations** (header): borderless buttons that filter the inbox; the chosen
  one is blue with the elastic underline.
- **Inbox**: search (title, file name, ref, amount; a magnifier until opened), "needs check" toggle
  (errors, warnings, failed ERP sends), rows with checkbox, status marker,
  title + meta, amount, delete on hover.
- **Selection dock**: appears only when documents are ticked; Excel / DynaMod / ERP.
- **Phone popover**: grows from the Phone button; QR, address picker, count.
- **Review**: floating photo dock (zoom out, zoom level — click for 100% —
  zoom in, fit width, view-only rotate, rotate and re-read left/right);
  Table / OCR text segmented tabs; header fields as a grid of cards; proof
  line for totals; action bar with Edit, Re-run menu, and Confirm & next.
- **Confirm dialog**: in-app replacement for `confirm()`; red action for
  destructive choices with focus on Cancel; Esc and the scrim cancel.
- **Settings**: section nav on surface-low with a status line per section; one
  form at a time. The missing-key chip in the header opens it on AI.

## Keyboard

Ctrl+Enter confirms, Esc closes the top layer or leaves edit mode (asking
first if there are changes), Ctrl+Z undoes a table change when the focused
field itself has nothing to undo.

## Do's and Don'ts

- Do keep blue for the one primary action per view.
- Do keep corners concentric when nesting.
- Do show status with shape and colour together.
- Do use the in-app confirm dialog, never native `confirm()` / `alert()`.
- Don't put borders on buttons.
- Don't animate polling updates, typing, filtering or table edits; a tab
  switch moves only its pill, never the content.
- Don't add side stripes, eyebrow labels, glyph icons or gradient text.
- Don't load anything from the network: the app runs offline.
