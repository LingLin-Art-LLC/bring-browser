# bring — browser in ling

`bring` is LingOS's web engine: a `no_std`, zero-dependency HTML layout
library (this repo) plus thin embedders — the LingOS desktop's Browser
window and the `bring` shell command (`bring <url>`, `--out <file>`,
`--browse`). In the lineage of `links`/`lynx`: text-first, honest about
what it renders, auditable end to end.

## What renders today (v0.1)

- HTML subset: `h1–h3`, `p`, `div`, `br`, `b`/`strong`, `a href`
  (numbered links), `li`, `pre`, `title`; `script`/`style` contents
  skipped; comments skipped; tables degrade to text.
- Named entities (`&amp; &lt; &gt; &quot; &#39; &nbsp;`), whitespace
  collapsing, word wrap at the embedder's column width, link table for
  follow-by-number.
- Allocation-free: fixed `Page` buffers, pure `layout()` call, host
  `cargo test`s.

## Roadmap, honestly staged

The goal people mean by "HTML5/CSS3/JS support" is a multi-year engine
(WebKit, Gecko, Servo — hundreds of person-years each). bring will not
pretend to be one. It grows in verifiable stages:

1. **HTML5 tag coverage** (near): semantic blocks (`section`, `article`,
   `nav`, `header`, `footer` as paragraph breaks), `img` as `[alt-text]`
   placeholders, `ul`/`ol` numbering, `blockquote` indent, `hr`,
   HTML5-spec tokenizer states for attributes and raw-text elements.
2. **CSS subset** (mid): inline `style=""` first — `color`,
   `font-weight`, `text-align` mapped to the embedder's real
   capabilities; then a minimal selector engine (tag + class) over the
   same property set. No layout model beyond the existing line flow
   until the kernel has a compositor worth targeting.
3. **Scripting** (far): if it ever lands, it will be a small interpreted
   subset sharing LingOS's in-kernel VM work — not a JS engine bolted to
   a kernel. Until then, pages render as documents, which is what a
   text-lineage browser is for.

Each stage lands with host tests in this repo and an interaction test in
LingOS's `live/tests/`.
