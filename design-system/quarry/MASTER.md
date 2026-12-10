# Quarry — design system

Generated from `ui-ux-pro-max` (style, typography and density), then adapted:
the tool returned a light "Operations Landing" palette, and Quarry is a
dark-first application rather than a marketing page, so the palette below is
derived from it and re-checked for contrast.

## What this interface is for

An analyst asks a question in their own words and gets a number. The whole
design problem is **trust**: a number with no provenance is worse than no
number, because the analyst will act on it. So every answer shows its work —
the SQL that produced it, the rows it came from, the steps the agent took, and
what it cost — and all of that is one click away, never hidden behind a modal
and never required reading.

Three consequences that drive every screen:

1. **The SQL is a first-class citizen, not debug output.** It sits under the
   answer in a monospace block an analyst can copy, run elsewhere, and
   correct. Correcting it is a button, because a correction is the most
   valuable feedback the system can get.
2. **Streaming is the loading state.** A local model takes 20–40 seconds to
   answer. A spinner for 40 seconds reads as broken. The agent's steps arrive
   as they happen — retrieved, routed, ran this query, got 5 rows — so the
   wait is legible and the user can cancel.
3. **A write is never a surprise.** Any action that changes data stops and
   asks, showing exactly what will change. The approval screen is a product
   surface, not an admin afterthought.

## Style: Data-Dense Dashboard

Dense grid, minimal padding, maximum data on screen. No decorative
illustration anywhere. Charts and tables are the content.

- Density dial 8/10 → spacing scale **4 / 8 / 12 / 16 / 24 / 32 / 48px**.
- Motion dial 3/10 → subtle only: 150–200ms on hover and state changes,
  250ms on panel entry. Streaming text does not animate per token (a
  typewriter effect on a 40-second answer is noise); each step appears as a
  row, in place.
- Variance 4/10 → conventional layout. An analyst tool should be boring to
  look at and fast to read. Nobody wants a surprising layout in a tool they
  use forty times a day.

## Colour — dark first

Dark is the default because this is a tool used for hours against bright data
tables, and because every analyst tool it will sit beside is dark. Light mode
is supported in full, not as an afterthought: some people work in daylight.

Defined as CSS variables in `:root` (dark) and `.light`, never as hex in a
component. Tailwind v4 reads them through `@theme`.

| Token | Dark | Light | Use |
|---|---|---|---|
| `--background` | `#0B0F16` | `#F8FAFC` | app canvas |
| `--surface` | `#121823` | `#FFFFFF` | cards, panels |
| `--surface-raised` | `#1A2230` | `#F1F5F9` | hover, table header |
| `--foreground` | `#E6EDF7` | `#0F172A` | primary text |
| `--muted-foreground` | `#93A4BC` | `#4A5A72` | labels, metadata |
| `--border` | `#243044` | `#DBEAFE` | hairlines |
| `--primary` | `#4C8DF6` | `#1E40AF` | primary action, links |
| `--on-primary` | `#06101F` | `#FFFFFF` | text on primary |
| `--accent` | `#F0A826` | `#D97706` | the agent's own marks: cost, routing |
| `--success` | `#3FB950` | `#15803D` | approved, paid, healthy |
| `--warning` | `#D29922` | `#B45309` | awaiting approval, truncated |
| `--destructive` | `#F85149` | `#DC2626` | refused, failed, over limit |
| `--ring` | `#4C8DF6` | `#1E40AF` | focus |

Contrast, measured against the surface each is used on, not against pure
black (the usual way a dark theme fails WCAG). Recomputed from the shipped
`index.css` rather than estimated — the first four figures written here were
approximations, and one of them (`--primary`) claimed better than the truth:

| | dark | light |
|---|---|---|
| `--foreground` on `--background` | 16.29:1 | 17.06:1 |
| `--muted-foreground` on `--background` | 7.56:1 | 6.70:1 |
| `--primary` on `--background` | 5.89:1 | 8.34:1 |
| `--destructive` on `--surface` | 5.31:1 | 6.47:1 |

Two light values had to change to get there. `--accent` was `#d97706`, which
is 3.19:1 on `--surface` and 2.91:1 on `--surface-raised` — under AA at every
size it is used at, and it was carrying an 11px label on the schema table.
`--destructive` was `#dc2626`, 4.41:1 on `--surface-raised`, just under.

**Measure the composite, not the token.** The status chip used to be
`bg-<tone>/15 text-<tone>`, which tints the background toward the text's own
hue: every tone landed between 2.50:1 and 4.50:1 against the background it
actually sat on, while each token passed comfortably against the plain
surface. Dropping the tint to 10% still left six of ten pairs failing, because
the problem is the shared hue and not the alpha. The chip now keeps the
surface it sits on and carries its tone in the text and the border; the worst
pair across both themes measures 5.02:1.

Rules:

- Status is never carried by colour alone. Every state has an icon and a word
  next to it, because 8% of men cannot distinguish the red from the green and
  because a screenshot pasted into Slack loses the legend.
- Charts take a sequence derived from `--primary` through `--accent`, not a
  rainbow. A categorical series with more than seven members gets grouped.

## Typography: Fira Sans / Fira Code

| Role | Face | Size / line-height |
|---|---|---|
| Page title | Fira Sans 600 | 20 / 28 |
| Section | Fira Sans 600 | 15 / 20, `tracking-wide`, uppercase |
| Body, answers | Fira Sans 400 | 15 / 22 |
| Table cell | Fira Sans 400 | 13 / 18 |
| Label, metadata | Fira Sans 500 | 12 / 16, `--muted-foreground` |
| SQL, numbers in tables, ids | **Fira Code** 400 | 13 / 20 |

Fira Code is not decoration here. Numbers in a column must align digit over
digit or the eye cannot compare them, and a tabular figure is the only way to
get that. It also carries the SQL blocks, where a proportional font makes an
alias impossible to spot.

Both are self-hosted (`web/public/fonts`), not fetched from Google: Quarry is
deployed on-premise, often with no outbound internet, and a tool whose text
reflows to a fallback on an air-gapped network looks broken.

## Layout

```
┌──────────┬──────────────────────────────────────────────────┐
│          │  ⌘K search · source picker · locale · theme      │
│  rail    ├──────────────────────────────────────────────────┤
│  64px    │                                                  │
│  icons   │  content, max-w-[1440px], 24px gutter            │
│  + label │                                                  │
│  on hover│                                                  │
└──────────┴──────────────────────────────────────────────────┘
```

- Rail, not a top nav: six destinations, and the vertical axis is the one an
  analyst tool can spare.
- Breakpoints 375 / 768 / 1024 / 1440. Under 1024 the rail collapses to
  icons; under 768 it becomes a bottom bar of five and the Ask screen's
  side panel becomes a sheet.
- Tables scroll horizontally inside their own container. The page never
  scrolls sideways.

## Screens

### Login
Centred card, 400px. Email, password, locale toggle. Nothing else — no
marketing, no illustration. A failed login says the same thing for a wrong
password and an unknown address, which is a security property, so the copy
cannot name which was wrong.

### Ask — the main screen
Two columns, 60/40 at ≥1280px, stacked below.

Left: the conversation. A question, then the answer as it streams. Under each
answer, three collapsible strips in this order: **SQL** (open by default —
this is the provenance), **rows** (a table, first 50, with the real row count
stated), **chart** when the agent proposed one.

Right: the run's trace. One row per step, appearing as it happens:
`retrieved 3 tables · routed to fast (default) · run_sql 1.2s 5 rows`. A
failed step shows its error code and the repaired query beneath it, indented,
because "it got it wrong then fixed it" is the single most reassuring thing
this product can show. At the foot: tokens, cost, elapsed, and a Cancel button
while the run is live.

Thumbs up / thumbs down on every answer, and **Correct the SQL** next to them,
which opens the SQL in an editor. A corrected query becomes a verified example
the next similar question retrieves.

### Sources
List of connections with a status dot and a word. A source expands to its
schema: tables, columns, types, keys. Two things an admin does here, both
inline, no modal: write a description for a column in either language, and
mark a column sensitive. A sensitive column shows a lock and never leaves the
server unmasked — the UI says so in that row, because an admin needs to
believe it.

### Runs
A table: time, question, model, steps, cost, latency, status. Monospace for
every number. Filter by status and date. A row opens the full trace, read-only
— the same component the Ask screen's right column uses, so there is one
trace renderer and not two that drift.

### Approvals
The queue of pending writes. Each shows what the agent wants to do in a
sentence, the payload as a table, who asked, and when it expires. Approve is
`--success`, Reject is bordered, not red — rejecting is normal and the button
should not look like a warning. Both ask for a note. Once decided, the row
stays with its outcome; nothing disappears from an audit surface.

### Usage
Four KPI tiles (questions, cost, p50, p95), then cost over time as a line, and
a bar of questions by model. Percentiles, not averages: an average latency
hides the slow tail that is the actual complaint. The tiles state their window
("last 30 days") in the tile, because a number without a period is not a
number.

## Bilingual

The backend never sends a user-facing sentence — it sends `{ code, params }`.
The frontend owns every string, so en-US and vi-VN cannot drift out of step
and a new error code fails loudly as a missing key rather than silently
showing English to a Vietnamese user.

- Vietnamese is longer than English by roughly 20–30%. Buttons and labels are
  laid out to grow; nothing is sized to its English string.
- Numbers and dates go through `Intl` with the active locale: `1.234.567 ₫`
  against `₫1,234,567` is not a detail to a Vietnamese analyst.
- The locale switch is in the header, not buried in settings, because a team
  will have both and they share screenshots.

## Accessibility, enforced not aspired

- Every interactive element reachable by keyboard, in visual order. Focus is a
  2px `--ring` offset ring; it is never removed.
- Every icon-only button has an `aria-label` in the active locale.
- Live regions: the streaming answer is `aria-live="polite"`, the step trace
  is not (it would read the whole trace aloud on every step).
- Targets ≥ 44×44px on touch, ≥ 32px with 8px spacing on pointer.
- `prefers-reduced-motion` drops every transition to 0ms and leaves the
  streaming behaviour unchanged, since that is information rather than
  decoration.
- Tables are real `<table>` elements with scope on the headers.

## Avoid

- Emoji as icons. Lucide only.
- A chart with no axis labels, or a KPI with no period.
- An answer whose SQL is hidden behind a disclosure the user must discover.
- Raw hex in a component.
- A spinner where a step trace would say what is happening.
- Toast notifications for anything that matters: a rejected write needs a row
  on the approvals screen, not a message that vanishes in four seconds.
