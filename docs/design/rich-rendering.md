---
doc: rich-rendering
project: ruse
title: "ruse Rich In-Buffer Rendering — Faces, Conceal, Virtual Text & Inline Images"
summary: >
  How ruse renders marked-up prose (Markdown, Org) the way Emacs does — hiding markup, applying real faces
  (bold/italic/heading/link), inserting virtual text/lines, and placing inline images — inside the editing
  buffer, in a TUI, with graceful degradation across terminals. Introduces the one missing primitive: a
  decoration model plus a display-coordinate (layout) pass that both painting and the caret consult, so
  hidden/virtual content no longer breaks the 1-byte-1-cell assumption. Scopes this as a partial,
  single-frontend reactivation of the RFC-0009 render IR (deferred by RFC-0012), not the full multi-frontend
  tree.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - render-and-frontends.md
  - view-window-workspace.md
  - terminal.md
  - ../rfc/accepted/RFC-0009-render-model.md
  - ../rfc/accepted/RFC-0005-terminal-capability.md
  - ../parity/terminal.md
---

<!-- code-blocks: illustrative — the concrete types shown are NOT normative; the canonical home is code
     (internal types) or spec/contracts/ (cross-boundary), per D-038. -->

# ruse Rich In-Buffer Rendering

## 1. Problem & scope

"Emacs rendering" of Markdown/Org means the editor **renders the markup in place**: `**bold**` shows as
**bold** with the `**` markers hidden, `#` headings become styled title lines, link URLs collapse to their
text, `[ ]`/`[x]` checkboxes and `TODO`/`DONE` keywords get faces, tables and rule lines draw, and
an inline image (Markdown `![alt]` + a `.png` target) shows the actual picture. Emacs does this with its display engine (faces + `invisible`/`display`
text properties + overlays + inline images); Neovim does the equivalent with `extmark`s (`virt_text`,
`virt_lines`, `conceal`, `hl_group`) + a graphics backend.

**ruse ships faces, conceal, virtual text and rows, and Kitty inline images for Markdown and Org**
(`apps/tui/src/syntax/highlight.rs`, `org.rs`, `graphics.rs`, `ui/render.rs`). The base model is still *1 buffer-line =
display rows from the line layout (soft wrap, #615), column = Σ grapheme-cell-widths*; see
[render-and-frontends.md §"v0"](render-and-frontends.md). F-031 owns the status; open image bugs include #829, #838,
#839, #1005 and #1006.

### 1.1 The TUI ceiling (what is and isn't possible)

This is honest up front because the user asked for it directly — some of this is terminal-gated.

| Emacs/GUI affordance | In ruse's TUI | Mechanism / gate |
| --- | --- | --- |
| Hide markup (`**`, `#`, link URL) | ✅ | conceal (this doc) |
| Real bold / italic / underline / strikethrough / color faces | ✅ | `CellStyle` already carries these (`screen.rs:37-44`); `flush_diff` already emits the SGR (`render.rs:436-477`) |
| Heading emphasis (color + bold + rule line) | ✅ | faces + virtual lines |
| Checkboxes, TODO keywords, tables, block quotes | ✅ | faces + virtual text/lines |
| **Larger** heading glyphs (variable font size) | ❌ | fixed cell grid — a GUI-only affordance (**F-018**); TUI substitutes color/bold |
| Inline images | ⚠️ **terminal-gated** | Kitty graphics / Sixel / iTerm2 where supported; **degrades** to Unicode/ASCII preview → alt-text placeholder elsewhere (INV-CAP-DEGRADE) |

The image row is exactly the "works some places, not others, and that's unavoidable" the user named — and it is
**already the architecture's stated posture**: features degrade in *quality*, never *disappear*
([render-and-frontends.md §3](render-and-frontends.md); RFC-0009; parity TERM-GFX).

### 1.2 In scope / out of scope

**In:** the decoration model; the display-coordinate/layout pass; faces; conceal (+ reveal-at-point); virtual
text & virtual lines; inline images with capability detection + degradation; a Markdown provider; an Org
provider. **Out:** soft-wrap and horizontal scroll (orthogonal layout features that the same layout pass
later enables, but not required here — deferred as today); the full multi-frontend Render Tree / GUI/Web
lowering (stays deferred per RFC-0012 — see §3); plugin-authored decorations (this ships core providers;
opening decoration authorship to plugins is F-016's concern).

## 2. Relationship to the existing architecture

RFC-0009 already locks a **semantic Render Tree** with an `Image` node and the exact degradation ladder we
need, plus INV-RENDER-IR / INV-CAP-DEGRADE / INV-QUERY-SNAPSHOT. **But RFC-0012 paused that whole IR "until a
second frontend exists."** Rich in-buffer rendering does **not** add a second frontend — so we must not
resurrect the full multi-frontend tree. What it *does* add is a second render **tier within the one TUI**,
and that needs exactly one new internal layer: a layout pass from *(bytes + decorations)* to *display cells*.

**Governance stance (the key call):** treat this as a **partial, single-frontend reactivation** of RFC-0009 —
build the *layout pass* and the *decoration model* as internal TUI concerns; keep the backend-neutral,
serializable, multi-frontend Render Tree deferred. Concretely: the decoration model is the in-line facet of
RFC-0009's **Semantic View Model**; the layout pass is a TUI-local lowering step, *not* the versioned wire IR.
This is a new RFC-0012 re-boundary trigger ("a second render tier appears") that reintroduces **only** the
layout pass, and it wants a Decision recording that scoping so the full IR is not smuggled in wholesale.

## 3. The core primitive — decoration model + layout pass

Two new things. Everything else (faces, conceal, virtual text, images, Markdown, Org) is a *consumer* of these.

### 3.1 Decoration model

A decoration attaches presentation to a buffer range. Ranges are **anchored** (they ride edits via the
existing `crates/core` anchor store, so decorations survive typing), and carry any of:

```rust
// illustrative, not normative
struct Decoration {
    range: AnchorRange,          // [start, end) in buffer space; may be empty (a point) for virt_text
    face: Option<Face>,          // style: fg/bg + bold/italic/underline/strike (maps to CellStyle)
    conceal: Option<Conceal>,    // hide the range from layout; optional single replacement char (e.g. ▸)
    virt_text: Vec<VirtChunk>,   // inline cells NOT backed by bytes, placed before/after the range
    virt_lines: Vec<VirtLine>,   // whole display rows inserted above/below (rules, rendered tables, image rows)
    image: Option<ImageRef>,     // a stable image handle to lower as a block (see §6)
    priority: i16,               // resolve overlap deterministically (higher wins per attribute)
}
```

Decorations are produced by **providers** bound to a *visible-range snapshot* and run **outside the paint
critical section** (INV-QUERY-SNAPSHOT). Syntax highlighting becomes the first provider (its `Span` is a
face-only decoration); the Markdown/Org providers (§7) are the rich ones.

### 3.2 The layout pass — one source of truth for paint AND caret

`paint_pane` and `cursor_cell` (`apps/tui/src/ui/render.rs`) **independently re-derive
layout from raw bytes**, and they must agree byte-for-byte. Conceal and virtual cells break that
"byte-string *is* the layout" assumption in both. The fix is to derive layout **once**:

```
(buffer bytes, decorations, viewport, width)  ──layout──▶  Vec<DisplayRow>

DisplayRow = ordered DisplayCell[]
DisplayCell = { glyph, style, origin }
origin = Byte(offset)      // a real buffer byte-run — the ONLY cells motions/selection map to
       | Virtual           // virt_text / a concealed range's replacement char — no buffer offset
       | ImageCell(handle)  // part of an image block
```

The layout pass is the single owner of the buffer↔display mapping. It exposes two inverse queries that
**replace** the duplicated math:

- `display_of(byte) -> (row, col)` — used by caret placement (kills `cursor_cell`) and popup anchoring.
- `byte_of(row, col) -> byte` — used by mouse/click and by column-motion agreement.

This also finally unifies the **column split** flagged in the audit: core motions currently count *character*
columns (`motion/boundary.rs:col_of/at_col/vcol_of`, `View.curswant`) while the caret is *drawn* in *cell* columns —
they agree only for all-width-1 lines. The layout pass makes the display column authoritative;
`goal_col: CellCol` (today design-only in [view-window-workspace.md](view-window-workspace.md)) becomes real,
and vertical motion (`j`/`k`) sticks to a *display* column across concealed/virtual content — matching Emacs.

**Conceal-aware caret rule:** the caret lands on *buffer* positions; when a position is inside a concealed
range, layout maps it to the range's display slot (the replacement char, or the range edge). Motions skip the
hidden interior unless the range is revealed (§5).

### 3.3 The layout algorithm (per source line)

Input: the line's byte slice, the decorations intersecting it (sorted by `(start, -priority)`), the width,
tab width, and the *revealed set* (element extents currently un-concealed under the caret, §5). Output: one or
more `DisplayRow`s (one today; virt_lines add rows; soft-wrap — deferred — would split here).

```
col := 0; emit virt_lines(above)
walk grapheme clusters of the line by byte offset o:
  d := active decorations at o (resolve overlap by priority, §3.4)
  if d.conceal and extent(d) not in revealed:
        if o == d.range.start and d.conceal.replacement is Some(ch):
            push DisplayCell{ ch, face(d), origin: Virtual }; col += width(ch)
        else: skip                                   # hidden: no cell, no column
        continue
  if d.virt_text.before at o: push each as Virtual cells; col += Σ widths
  glyph := cluster at o
  if glyph == '\t': next := tabstop(col); push (next-col) Blank Byte(o) cells; col = next
  else: push DisplayCell{ glyph, face(d), origin: Byte(o) }; col += cluster_width(glyph)
  if d.virt_text.after ends at o: push each as Virtual cells; col += Σ widths
emit virt_lines(below)
```

Faces resolve on the same pass (no second walk). The pass is bounded to the viewport (as the frame already is)
and diffed against the previous frame by the existing `flush_diff`.

### 3.4 Overlap & priority

Decorations may overlap (a heading span containing an emphasis span containing a concealed marker). Resolution
is **per-attribute, highest `priority` wins**, deterministic: faces merge (inner overrides outer field-by-field);
`conceal` is a boolean OR gated by the revealed set; `virt_text`/`virt_lines`/`image` never conflict (they are
additive at distinct anchors). Ties break by `(start asc, len asc, provider-order)` so layout is a pure
function of (bytes, decorations) — required for the frame diff and for property tests.

### 3.5 Coordinate invariants (property-tested)

Let `L` be the layout of a line. These are the slice-1 property tests (the hard-coordinate slice):

- **P1 round-trip** — for every non-concealed byte `b`, `byte_of(display_of(b))` == `b`'s cluster start.
- **P2 monotonic** — `display_of` is non-decreasing in buffer order (row-major); no two distinct visible cluster
  starts share a `(row, col)`.
- **P3 selection = buffer** — yank/operator over `[a,b)` acts on `buffer[a..b)` regardless of conceal
  (presentation-only; upholds INV-DOC-VIEW).
- **P4 caret is real** — `byte_of(row,col)` for any cell returns a real buffer offset; Virtual/ImageCell cells
  snap to the nearest `Byte`-origin cell (the caret never rests on virtual content).
- **P5 goal column in display space** — `j`/`k` preserve the *display* column (`goal_col: CellCol`) across lines
  whose conceal/virtual content differs (matches Emacs; fixes today's char-vs-cell column split).
- **P6 identity when off** — with `render.conceal = off` and no rich provider, `L` is byte-for-byte the v0 1:1
  layout. This is the **regression guard for the slice-0 identity refactor**.

### 3.6 Edge cases

- **Wide clusters + conceal** — a concealed range boundary never splits a width-2 cluster; conceal ranges are
  snapped to cluster boundaries by the provider (grammar nodes already are).
- **Search / diagnostic inside a concealed range** — a match or an error span **force-reveals** its element
  (you must see what `n` jumped to, or where the squiggle is), via the same revealed-set mechanism as the caret.
- **Tabs** — computed in *display* columns inside the pass (the sole owner), removing the TUI-vs-core `TAB_WIDTH`
  divergence.
- **Anchors/undo** — decoration ranges are anchored (`crates/core` anchor store), so they ride edits and undo
  without re-parsing; a stale decoration past an edit is clipped, never panics.
- **Image block + scroll** — an image's `virt_lines` band is clipped at the viewport top/bottom like any rows;
  partially-scrolled images lower a cropped payload (Kitty) or a shorter placeholder (degrade rungs).

## 4. Faces & theme

`CellStyle` (`apps/tui/src/screen.rs`) models `fg/bg/bold/underline/italic/reverse`, and `paint_pane` paints
through `put_styled`, the same path as the terminal grid and diagnostic underline.

A **Face** is a named style (`heading.1`, `emphasis.bold`, `markup.link`, `keyword.todo`, …) resolved through
a **theme table** to a concrete `CellStyle`, degraded per render profile (truecolor → 256 → 16). Faces are
config-visible (`theme.*`), so the census/config path (D-042) owns their defaults; tree-sitter highlight
captures map capture-name → face rather than capture-name → raw color.

## 5. Conceal (the product-shaping decision)

Conceal hides a buffer range from layout (0 cells, or 1 replacement char). The **caret behavior** is the
genuine product decision (D-052):

- **Reveal-at-point:** an element is *revealed* (its markup shown un-concealed, editable) iff the caret's
  buffer position lies within the element's **extent** — the concealed range plus its owning grammar node
  (the whole `**bold**`, markers included), not just the marker. Practically: reveal every concealable range
  whose element's source line is the caret's line (Vim `concealcursor` unset on the current line; Emacs org's
  markers appear when point is on them). This is what makes editing rendered prose bearable.
  Only the **focused** window reveals: another window on the buffer (or on another Markdown/Org buffer)
  conceals every line, its own cursor line included, as nvim does for a non-current window with
  `'concealcursor'` empty (#1003).
- **Rows:** a wrapped line takes the rows its concealed layout needs, alike in the paint, the frame's scroll,
  the scroll keys and the caret (#2087): a Markdown link whose URL wraps shows its label on one row. The
  revealed line takes its unconcealed rows. (nvim keeps a concealed line's unconcealed rows and leaves the
  rest blank; ruse reflows, as conceal here hides the range from layout.)
- **`conceallevel`-style config** (Vim analogue): `render.conceal = off | markers | full`. `off` = show all
  markup (plain text, today's behavior); `markers` = hide emphasis markers but keep structure; `full` = hide
  everything concealable. **Default (chosen): `off` globally**, auto-`markers` for `.md`/`.org` buffers — a
  code editor shows raw bytes by default and only softens markup in prose filetypes. Resolved through the
  config/census path (D-042); user-overridable per buffer.
  **Built (#1152):** `spec/config-schema.yaml` declares `render.conceal` as a `bool` (default `true`), and the
  renderer reads it from the config layers: `false` is the `off` level, `true` the `full` level. The
  `markers` level, the per-filetype default and the per-buffer override are not built.
- **Motion:** horizontal motion over a fully-concealed (un-revealed) range steps to its far edge (the interior
  has no landing cells); when revealed (caret on its line), motion is ordinary grapheme motion. Vertical
  motion keeps a **display** goal column (P5). Selection/yank/operators always act on **buffer** content (you
  copy the `**`, even if hidden) — conceal is presentation-only, never mutation (INV-DOC-VIEW: the document is
  unchanged; only its display differs).
- **Force-reveal:** a search hit (`n`/`N`) or a diagnostic span inside a concealed range reveals that element
  regardless of the caret line, so you always see what you navigated to (§3.6).

## 6. Virtual text & virtual lines

- **`virt_text`** — inline cells with no backing byte, placed before/after a range: rendered link labels,
  checkbox glyphs, list bullets (`-` → `•`), and the substrate LSP **inlay hints** (F-014) will reuse.
- **`virt_lines`** — whole display rows inserted above/below a buffer line: Markdown horizontal rules, a
  rendered table drawn under its source, block-quote rails, and the **row band an inline image occupies**.

Both flow through the layout pass as `origin = Virtual` cells; caret and motion never land on them.

## 7. Markdown & Org providers

Providers consume a read-only parse **snapshot** (tree-sitter, the F-015 pipeline) and emit decorations —
they never mutate. The Markdown grammar sits behind the `grammar_for` dispatch (`apps/tui/src/syntax/highlight/grammars.rs`):

- **Markdown** — `tree-sitter-md` (+ its inline grammar). Map: ATX/setext headings → `heading.N` face +
  optional rule `virt_line`; emphasis/strong → face + conceal markers; inline/fenced code → face; links →
  conceal URL, face the label; images → §8; lists → bullet `virt_text`; task list items → checkbox glyph;
  block quote → rail; tables → faces now, rendered `virt_lines` later.
- **Org** — a hand-rolled line scanner (`apps/tui/src/syntax/highlight/org.rs`), since `tree-sitter-org` pins an incompatible
  tree-sitter version. Headings/`TODO`/`DONE`/priorities/tags, `#+begin_…` blocks, emphasis
  (`*bold*`, `/italic/`, `=verbatim=`), links `[[target][label]]` (conceal target, face label), tables,
  checkboxes. Org rides **entirely** on the primitives from §3–§6 — it adds a scanner + a mapping table, no
  new engine work. This is the payoff of building the primitive first.

Backing capabilities are `CAP-MARKDOWN` and `CAP-ORG` (F-031); the provider
layer itself is a core render capability (`CAP-DECORATION`), not a plugin — plugin-authored providers are a later F-016
extension.

## 8. Inline images

An image is a **`virt_lines` block** of `ImageCell`s referencing a **stable image handle** (RFC-0009 RIR:
handles, never inlined bytes in any IR). The block reserves *N display rows × M cols*; the actual pixels are a
**lowering** concern, chosen by capability and pinned per client-view (INV-RENDER-PROFILE).

### 8.1 Capability detection (ledger additions)

Per the F-010 ledger pattern (`caps/ledger.rs`, `probe.rs`), add:

- `Capability::InlineGraphics` with a **ladder** `CapValue::Graphics(Kitty | Sixel | ITerm2 | None)` (modeled
  like `KeyEncoding`, because graphics degrade rather than toggle).
- **Probes** (ride the existing DA1-fenced batch — no timeouts): **Sixel** is reported *in the DA1 reply
  params* (a `4`) — cleanest, just parse params `classify` already discards. **Kitty graphics** = an
  `APC _G` transmit-and-query (needs an APC introducer arm in `ProbeParser`, which today only scans CSI).
  **iTerm2** = env-hint from `$TERM_PROGRAM` in `seed_env`.
- **Pixel-cell size** (needed to size an image to N cells): none exists today. Add `CSI 14 t` (text-area
  pixels) / `CSI 16 t` (cell pixel size) to the probe batch + a `t`-final arm in `classify`. Guard the
  pixel-vs-cell confusion flagged at `architecture.md:692`.
- A `RUSE_GRAPHICS=off|kitty|sixel|iterm2` override (precedence: UserOverride > Probed > EnvHint > Default).
- **When several are detected, prefer Kitty > Sixel > iTerm2** (best quality/most capable first). Kitty is the
  **first protocol implemented** (§10 slice 3b); Sixel second for legacy breadth.

Thread the resolved graphics tier off `TermGuard` into paint exactly as `sync_output` is pinned once
(`apps/tui/src/app/session/event_loop.rs`) and passed to `flush_diff` — no live re-probe on frame noise.

### 8.2 The degradation ladder (INV-CAP-DEGRADE)

```
Kitty graphics / Sixel / iTerm2   → real inline image (sized via CSI 14/16 t)
256-color, no graphics            → downsampled Unicode half-block / braille preview
16-color / unknown                → a bordered placeholder: alt text + dimensions
```

Decode/scale happens off the paint critical section; the image cache is keyed by the stable handle. A runtime
lowering failure pins that node to the compatibility rung (placeholder), never tears the screen
(INV-RENDER-PROFILE). Decoding untrusted image bytes is a sandboxed, size-bounded step (a decode bomb must not
OOM the editor — bound dimensions before allocation).

### 8.3 Compositing images with the cell-diff renderer

A terminal image is a **raw escape**, not a grid of `Cell`s, so forcing image bytes through `screen.rs`'s cell
model would corrupt the frame diff. The image's `virt_lines` block reserves `height` rows in the cell grid
(slice 3a), and §8.8 fills them with placeholder cells. Synchronized output (TERM-SYNC, if present) wraps the
frame so an image update does not tear.

The decoration model carries a **semantic image node** (handle + rows); the Kitty/Sixel escape bytes are produced
only in the **TUI backend lowering**, and no provider or core code emits terminal bytes (INV-RENDER-IR).

### 8.4 Decode, sizing, and identity

- **Handle / cache.** The image handle is the resolved file path (relative to the buffer's directory) plus its
  mtime; a stable **image-id** is a hash of the handle (so re-opening the same file reuses the Kitty id). Two
  caches, both bounded LRU: a **decoded/scaled payload** cache (`handle → encoded bytes`, sized to the current
  cell metric) and the **resident-image registry** (`image-id → transmitted`, so we transmit once). Eviction
  frees the payload and, if the image was transmitted, emits the Kitty **free** (`a=d, d=I`); an evicted image
  that scrolls back is re-decoded + re-transmitted lazily. The registry is capped by count AND by an estimated
  GPU/terminal memory budget (large images cost more), evicting least-recently-placed first.
- **Re-decode triggers.** A changed mtime (the file was edited on disk) or a changed cell pixel metric (font
  resize / terminal change) invalidates the payload cache for that handle; the id is stable so the placement
  just re-transmits.
- **Sizing.** Cell pixel size comes from `CSI 14 t` (text-area px) / `CSI 16 t` (cell px), added to the
  DA1-fenced probe batch (a new `t`-final arm in the parser — guard the pixel-vs-cell confusion,
  architecture.md:692). The image is scaled to `cols × rows` cells: `cols` = min(image aspect width, pane
  width); **`rows` (the `VirtLine.height`) becomes dynamic** — derived from the image aspect ratio and cell
  pixel size, replacing slice 3a's fixed 2. The row-coordinate model (3a) already handles any height.
- **Decode safety.** ruse has no image decoder: Kitty decodes PNG itself (`f=100`) and ruse sends the raw file
  bytes, reading the IHDR for dimensions. The on-disk read is capped at 16 MiB and any IO error is a soft
  failure. Only a regular file is opened (`stat` first, then a non-blocking open whose descriptor is checked
  again), so a FIFO or a device named by an image link keeps the placeholder and never stalls the frame
  (#1920). Today's cache (`image_files.rs`) keys each path by length + mtime: an unchanged file costs one
  `stat` per frame and no open; the bytes are held only until the transmit takes them. The read still runs
  on the UI thread. Today's id hashes the path, the file's length + mtime and the placement's `cols x rows`
  (a rewritten file is a new id and is sent again, #838), and the resident registry (`graphics::Resident`)
  keeps off-screen images up to 32 images / 64 MiB of file bytes, freeing the least recently placed with
  `a=d,d=I,i=<id>` (#2101). A relative image path is joined to the document's file directory in the frame
  gather (#829), so render, the size read and the transmit all see the resolved path; a buffer with no file
  keeps the working directory. A placeholder still names the path as written in the document, and for a
  file that was not found adds the resolved one where ruse looked, when they differ (#2121):
  `x.png -> sub/x.png` for an image link to `x.png` in `sub/doc.md`. A 24-bit id collision between two
  blocks on screen is accepted (odds about n^2/2^25). A non-PNG format or a downsampled preview rung would need a bounded decode step (reject dimensions
  above a megapixel cap before allocation).
- **Threat model (document image paths, #2155).** An image link in a document is a path ruse reads with the
  user's permissions. Since #2140 it resolves against the document's directory and keeps `..` and absolute
  paths, so an untrusted document can make ruse read any regular file the user can read: whole, up to 16 MiB
  (`MAX_IMAGE_BYTES`, a larger file is a fault and is not read). Only a regular file is opened (`stat` first;
  FIFOs and devices are skipped, #1920). The bytes are sniffed, and only a PNG whose dimensions are readable is
  sent, and only to the terminal ruse draws on: the user's own terminal, which over SSH or tmux is the terminal
  at the other end of that session, so the bytes cross the session but reach no third party. Nothing else
  leaves the process: no network request, no file written, no command run. Residual risk: the cache `stat`s
  every image block of the shown text on every frame (the file is read again only when its length or mtime
  changes), so a path on a slow or hung mount (automount, FUSE, a network file system) stalls every frame
  while its block is on screen, not only the first read. Confinement (e.g. an option limiting image paths to
  below the document's directory) is not done, by decision: it would break `../assets/x.png` and absolute
  paths in personal notes, and the read reveals a file only to the user who can already read it. The option
  is deferred until someone asks for it (maintainer decision 2026-12-09).

### 8.5 Failure modes & testing

- **Missing file / decode error / oversized** → fall back to the **placeholder** block (3a) showing the alt
  text + the reason; never crash, never tear (INV-CAP-DEGRADE / INV-RENDER-PROFILE). Today (#839, #1005):
  `ImageFiles::probe` reads every image block's file on every terminal and returns its format (sniffed by
  magic number: PNG, JPEG, GIF, WebP, BMP; SVG by `<svg`/`<?xml` or the extension) with the header's pixel
  size, or an `ImageFault` (`not found`, `not a regular file`, `over 16 MiB`, `unreadable`, `not an
  image`). A graphics terminal shows pixels only for a PNG with a readable header; anything else paints
  `[image: <path> (<reason>)]`, e.g. `(JPEG not supported, PNG only)`, `<path>` as §8.4 names it (#2121).
  Showing the other formats needs a decoder (a new crate: D-034 + RFC), a later slice.
- **Capability absent** (`graphics() == None`) → the 2-row placeholder box: `╭─ 🖼 alt ───╮` on the top
  border, `╰─ 640×480 PNG ─╯` on the bottom one, or the format alone, or the fault and the path in red
  (`╰─ not found: x.png -> sub/x.png ─╯`, #2121). The block keeps its 2 rows, so scroll and caret row
  counts are unchanged.
- **Testing.** Unit-test the pure pieces off any terminal: the Kitty `APC _G` payload/`base64` chunk encoder,
  the cell→pixel sizing math, and the per-image transmit reconciliation via a mock `Write`. A real Kitty draw is an env-gated `#[ignore]`
  smoke (CI has no graphics-capable terminal), mirroring `live_lsp_pipeline`.

### 8.6 Slice 3b-2 scope (chosen)

**In:** Kitty graphics only (the ladder's top rung); Unicode-placeholder compositing (§8.8); the graphics pass;
a bounded file load; degrade to the 3a placeholder when graphics is absent; `TermGuard::graphics()` pinned once (like `sync_output`) and threaded into
render. **Out (follow-ups):** Sixel + iTerm2 lowering (3b-3); the Kitty-APC *detection* probe (env hint stands
in); the `CSI 14/16 t` pixel probe; `rows` derived from the cell metric (§8.4); image reflow on horizontal resize;
animated images; a Unicode half-block preview rung.

### 8.7 Scroll & multi-pane

Scrolling moves the placeholder cells with the same `top` the cell renderer uses (§8.8), so image and text move in
lockstep, and a scrolled-off block paints no cells.

Multi-pane (#1003): every window paints its buffer's image blocks, and its scroll counts their rows (the
second scroll pass of #820 runs for every window, each buffer queried once). The scroll keys count them too
(#2071): `CTRL-D` / `CTRL-U` / `CTRL-F` / `CTRL-B` query the blocks over the lines they can pass and count a
block's rows with its line, as nvim's count a line's `virt_lines`; a block moves whole, never partly (nvim's
`topfill`), and `CTRL-E` / `CTRL-Y` move by lines, a line with its block. Each window places its own
images. The Kitty image id hashes the path together with the placement's `cols x rows` cell box, so two windows
of different widths, or a resize, get one placement per size, each named by its own placeholder colour: one
transmit per distinct size, and the tmux-safe fg-colour id encoding is unchanged.

### 8.8 Positioning via Unicode placeholders (the tmux-correct method — slice 3b-2c)

**Why direct placement fails.** A Kitty placement at the *cursor* lands at the OUTER terminal's absolute coordinates. Live testing exposed the fatal case:
inside a **tmux pane**, ruse only knows *pane-relative* coordinates, does not know the pane's offset within
the window, and tmux does not clip a passthrough image to the pane. So the image lands at the window's
top-left (0,0), overflows the pane, and isn't cleared on the pane's own redraws. Cursor-based placement is
**structurally unable** to position an image inside a tmux pane. (Direct placement is fine on a bare Kitty
terminal; it is tmux that breaks it, and tmux is a first-class target.)

**The fix: Kitty Unicode placeholders (virtual placements).** Position the image with **cells**, not the
cursor — so it rides tmux's normal cell rendering and inherits the pane's offset and clipping for free. This
is how `image.nvim` et al. draw in tmux, and it works uniformly on Kitty / Ghostty / tmux.

Mechanism:

1. **Transmit** the image once (as today): `\x1b_Ga=t,f=100,i=ID,q=2; <b64> \x1b\\`.
2. **Create a VIRTUAL placement**: `\x1b_Ga=p,U=1,i=ID,c=COLS,r=ROWS,q=2\x1b\\`. `U=1` means "do not draw at
   the cursor — draw wherever my Unicode placeholder cells appear."
3. **Paint placeholder CELLS** into the grid over the block's `ROWS × COLS` region. Each cell holds:
   - the placeholder character **`U+10EEEE`** followed by two combining diacritics — the **row** index and
     the **column** index of that cell within the image, drawn from the fixed **rowcolumn-diacritics table**
     (297 entries; index → codepoint). A third diacritic encodes the image-id's high byte *only if needed* —
     we **mask the id to 24 bits** so it never is.
   - foreground colour = the image id as RGB: `fg = Rgb { (id>>16)&0xff, (id>>8)&0xff, id&0xff }`. The
     terminal reads the id from the cell's colour and the (row, col) from the diacritics, and composites the
     right slice of the image into that cell.

Because the placeholder cells are ORDINARY cells, the frame diff emits them, tmux renders them at the correct
pane position and clips them to the pane — **no cursor math, no pane-offset knowledge, no per-frame
placement**. Only the transmit + virtual-placement APCs still need the tmux passthrough envelope (they carry
no position), and they are sent once per image, not per frame.

**How it is wired:**

- `paint_pane`: for a graphics-on image block, paint **placeholder cells** (U+10EEEE + row/col diacritics,
  `fg = id`) instead of blanks. `screen::CellStyle` already carries an `Rgb` fg; the cell content is a normal
  grapheme cluster (base + combining marks, width 1).
- `graphics_pass`: only **transmits + virtual-places each resident image once** (reconcile keyed on image id, not screen rect).
  Visibility is driven entirely by whether the placeholder cells are painted (a scrolled-off block paints no
  cells → the image is not shown), so there is no per-frame delete. `delete_all` on exit still frees
  everything.
- Sizing unchanged: `COLS` = block width (clamped to ≤ 297 and the pane width), `ROWS` = `image_rows`. Kitty
  scales the image into that cell box; aspect-exact sizing (the `CSI 14/16 t` pixel probe) stays a follow-up.

**Degrade / failure:** graphics off → the placeholder box (unchanged). A load failure → no virtual placement
is created and the block paints the `[image: <path> (<reason>)]` text band instead of placeholder cells
(§8.5).

**The diacritics table** is the one precision-critical constant — the Kitty `rowcolumn-diacritics` list of 297
combining codepoints, embedded verbatim; index `i` yields the diacritic that encodes value `i`. Rows/cols are
bounded to `[0, 296]` (our blocks are ≤ ~40 rows; columns are clamped). The emitted bytes are verified by the
pty byte-capture harness (structure: `U+10EEEE` + two diacritics per cell, `fg` = id), then the pixels are
eyeballed on a real Ghostty+tmux.

## 9. Spec home

Decisions: D-052 (conceal), D-053 (graphics ladder), D-054 (partial RFC-0009 reactivation). Feature and acceptance:
`F-031` in [PRD.yaml](../../spec/PRD.yaml). Capabilities: `CAP-MARKDOWN`, `CAP-ORG`, `CAP-DECORATION`, `CAP-GRAPHICS`
in [capabilities.yaml](../../spec/capabilities.yaml). Still owed: a note in RFC-0005 for the graphics capability and
the pixel-size probe.

## 10. Slicing plan (honest, incremental — each slice ships something testable)

- **Slice 0 — layout pass + faces (the foundation).** Introduce the `DisplayRow`/`DisplayCell` layout pass as
  an **identity refactor first** (byte-for-byte identical output; `paint_pane` and `cursor_cell` now both
  consume it — kills the duplication). Then thread **faces**: tree-sitter captures → faces → `CellStyle`, so
  bold/italic/heading colors actually render. First visible win + the whole primitive's seam, with the
  coordinate model still 1:1. *Architecture-tier; the riskiest structural step, isolated with no behavior
  change in phase one.*
- **Slice 1 — conceal.** Hidden ranges shift display columns; reveal-at-point; `conceallevel` config; motion
  agreement. First consumer: a minimal Markdown provider (conceal emphasis markers, face headings/emphasis).
  *This is the hard coordinate slice — property-test the buffer↔display inverse and motion/selection
  invariance.*
- **Slice 2 — virtual text & virtual lines.** Bullets, checkboxes, rule lines, block rails; substrate for LSP
  inlay hints. Markdown provider grows.
- **Slice 3 — inline images.** 3a: ledger graphics detection + pixel-cell probe + degrade scaffolding (a
  placeholder block, no pixels yet — testable without a capable terminal). 3b: the **Kitty graphics** lowering
  (chosen first, §8.1) as a `virt_lines` block, with the Unicode-preview and alt-placeholder degrade rungs;
  Sixel follows. Markdown `![]()` renders.
- **Slice 4 — Org provider.** A line scanner + a mapping table only; rides slices 0–3 entirely.

Slices 0–2 need **no** special terminal; slice 3 is the only terminal-gated one and is built degrade-first so
it's testable and useful everywhere.

## 11. Direction (decided) & remaining questions

**Decided (this review):**

1. **Markdown first** — `tree-sitter-md` is the slice-1 consumer that proves the primitive; **Org is slice 4**
   (scanner + mapping table only).
2. **conceallevel default `off`**, auto-`markers` for `.md`/`.org` (D-052).
3. **Kitty graphics first**, Sixel second (D-053, §8.1).
4. **Dedicated `F-031`** (a distinct capability), not folded under F-015/F-006.

**Still open (do not block slice 0):**

- **Reveal granularity** — reveal-on-caret-*line* (chosen default) vs reveal-on-*element*-only, if line-reveal
  proves too eager in dense prose (D-052 re-eval hook).
- **Soft-wrap** — landed with #615 (`ui/line_layout.rs`): a line lays out over several rows, and conceal
  and virtual text take part in that layout.
- **Decoration-provider budget** — the per-frame time budget for providers (ties to the open scheduler budgets,
  D-018); start unbounded-but-snapshot-bounded, measure, then cap.
- **Image path confinement** — deferred until someone asks for it (§8.4 threat model, #2155).

## 12. Alternatives / rejected / trade-offs

- **Rejected: a separate read-only "preview pane"** (render Markdown in a second window, à la many editors).
  Not what was asked (Emacs renders *in* the buffer), and it splits editing from viewing. → in-buffer
  decorations.
- **Rejected: ship Markdown rendering as an F-016 plugin/pack** (the current `CAP-MARKDOWN` framing). Blocks
  it on the plugin epic, and the *primitive* (layout pass + conceal) must exist in core regardless — a plugin
  can't invent a display-coordinate model. → build the primitive in core; open provider authorship to plugins
  later.
- **Rejected: bolt conceal onto `paint_pane` directly** (skip byte ranges inline). It desyncs `cursor_cell`
  and every byte-indexed range test; the two layout derivations would drift. → one shared layout pass.
- **Rejected: reactivate the full RFC-0009 multi-frontend Render Tree now.** Over-scoped — there's no second
  frontend; the serializable backend-neutral tree earns its complexity only when GUI/Web arrive (F-018). →
  partial reactivation: the TUI-local layout pass only.
- **Trade-off: a layout pass adds an allocation + indirection per frame.** Bounded to the visible range and
  diffed against the previous frame (as today); providers run off the critical section. Accepted — it is the
  only correct home for conceal/virtual/images, and it fixes the pre-existing motion/caret column split as a
  side effect.
- **Trade-off: variable heading sizes are impossible in a TUI.** Accepted — substitute color/bold; real
  variable glyphs are a GUI-frontend (F-018) affordance, and the decoration model already carries the
  semantic face so the GUI can honor it later for free.

## 13. Reference invariants (this doc)

Restates, does not mint (new INV IDs live only in the invariants registry, D-022):

- **INV-DOC-VIEW** — rendering (conceal/virt/images) never mutates the document; presentation is view-only.
- **INV-CAP-DEGRADE** — images degrade real → Unicode preview → placeholder; graphics is a confidence-ledger
  ladder, never a bare `TERM` sniff.
- **INV-RENDER-PROFILE** — the graphics tier is pinned per client-view; a lowering failure falls to the
  compatibility rung, never flips mid-frame.
- **INV-QUERY-SNAPSHOT** — decoration providers are bound to a visible-range snapshot and run outside the
  paint critical section.
