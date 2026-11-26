//! bring: a tiny HTML-subset layout engine, `no_std`, zero dependencies —
//! the rendering heart of LingOS's browser window, packaged on its own so
//! it can be tested on a host (plain `cargo test`) and reused outside the
//! kernel.
//!
//! Honest scope, in the `links`/`lynx` lineage rather than pretending at
//! WebKit: it renders an HTML *subset* — headings (h1–h3), paragraphs,
//! line breaks, bold, links, list items, `pre` blocks — as wrapped lines
//! of styled text with numbered links. `<script>`/`<style>` contents are
//! skipped entirely. No CSS, no JS, no images, no tables (a table's cells
//! degrade to inline text). Entities: the named handful (`&amp;` `&lt;`
//! `&gt;` `&quot;` `&#39;` `&nbsp;`) — unknown entities pass through
//! literally rather than corrupting the text around them.
//!
//! The engine is allocation-free: the caller hands it fixed buffers
//! (`Page`), and layout writes styled lines + a link table into them.
//! Everything is plain bytes in, plain lines out — the embedder decides
//! fonts, colors, and input.

#![cfg_attr(not(test), no_std)]

/// Style of one laid-out line, for the embedder's renderer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum LineKind {
    Text,
    Heading1,
    Heading2,
    Heading3,
    /// Line inside a `<pre>` block: render monospaced verbatim (no wrap
    /// happened; long lines were hard-truncated at the column limit).
    Pre,
    /// A list item (embedder may draw a bullet glyph in the margin).
    ListItem,
    /// An `<img>`: the line carries the image index (`Line::img`) and its alt
    /// text; the embedder fetches/decodes/blits the picture over the reserved
    /// rows that follow (or shows the alt text on failure).
    Image,
}

pub const MAX_LINES: usize = 512;
pub const MAX_COLS: usize = 160;
pub const MAX_LINKS: usize = 64;
pub const MAX_URL: usize = 256;
/// Max images tracked per page (src recorded for the embedder to fetch).
pub const MAX_IMAGES: usize = 24;
/// Rows of vertical space reserved below an image line for the picture.
pub const IMG_RESERVE_ROWS: usize = 6;

/// One laid-out line: text bytes plus per-line style and, for line spans
/// that belong to a link, the link's index (`u8::MAX` = none). Per-line
/// link granularity (not per-character) keeps the buffers flat; a link
/// that wraps owns each of its lines.
/// Sentinel for "no CSS color set on this line" (use the kind's default).
pub const NO_COLOR: u32 = 0xFFFF_FFFF;

#[derive(Clone, Copy)]
pub struct Line {
    pub text: [u8; MAX_COLS],
    pub len: usize,
    pub kind: LineKind,
    pub link: u8,
    pub bold: bool,
    /// CSS color override (0x00RRGGBB), or `NO_COLOR` to use the kind default.
    pub color: u32,
    /// CSS background color (0x00RRGGBB) behind this line, or `NO_COLOR`.
    pub bg: u32,
    /// Text alignment: 0 = left (default), 1 = center, 2 = right.
    pub align: u8,
    /// Image index (into `Page::images`) for a `LineKind::Image` line, else
    /// `u8::MAX`.
    pub img: u8,
}

impl Line {
    pub const EMPTY: Line = Line {
        text: [0; MAX_COLS],
        len: 0,
        kind: LineKind::Text,
        link: u8::MAX,
        bold: false,
        color: NO_COLOR,
        bg: NO_COLOR,
        align: 0,
        img: u8::MAX,
    };

    pub fn text(&self) -> &[u8] {
        &self.text[..self.len]
    }
}

/// One extracted link: its href, verbatim from the document.
#[derive(Clone, Copy)]
pub struct Link {
    pub href: [u8; MAX_URL],
    pub len: usize,
}

impl Link {
    pub const EMPTY: Link = Link { href: [0; MAX_URL], len: 0 };

    pub fn href(&self) -> &[u8] {
        &self.href[..self.len]
    }
}

/// One referenced image: its src, verbatim from the document (the embedder
/// resolves + fetches it).
#[derive(Clone, Copy)]
pub struct ImgRef {
    pub src: [u8; MAX_URL],
    pub len: usize,
}

impl ImgRef {
    pub const EMPTY: ImgRef = ImgRef { src: [0; MAX_URL], len: 0 };

    pub fn src(&self) -> &[u8] {
        &self.src[..self.len]
    }
}

/// The laid-out page. Embedder-owned (it's ~90KiB; the kernel keeps it in
/// a static, hosts can Box it).
pub struct Page {
    pub lines: [Line; MAX_LINES],
    pub line_count: usize,
    pub links: [Link; MAX_LINKS],
    pub link_count: usize,
    /// Document title (from `<title>`), best-effort.
    pub title: [u8; 64],
    pub title_len: usize,
    /// True when the document had more content than MAX_LINES could hold.
    pub truncated: bool,
    /// Page background color (from a `body`/`html` CSS rule), or `NO_COLOR`.
    pub bg: u32,
    /// Images referenced by the document, for the embedder to fetch.
    pub images: [ImgRef; MAX_IMAGES],
    pub image_count: usize,
}

impl Page {
    pub const fn new() -> Page {
        Page {
            lines: [Line::EMPTY; MAX_LINES],
            line_count: 0,
            links: [Link::EMPTY; MAX_LINKS],
            link_count: 0,
            title: [0; 64],
            title_len: 0,
            truncated: false,
            bg: NO_COLOR,
            images: [ImgRef::EMPTY; MAX_IMAGES],
            image_count: 0,
        }
    }

    /// Reset for a fresh layout WITHOUT constructing a new Page by value.
    /// `Page` is ~100KiB; `*page = Page::new()` materializes that as a
    /// stack temporary, which blows a small kernel stack -- this exact bug
    /// page-faulted LingOS by overrunning its 64KiB stack into the page
    /// tables sitting just below it. The line/link buffers need no wiping:
    /// counts gate every read, and `Layout::newline` zeroes each line's
    /// length as it is (re)entered, so only the counters and the first
    /// line reset here.
    pub fn reset(&mut self) {
        self.line_count = 0;
        self.link_count = 0;
        self.title_len = 0;
        self.truncated = false;
        self.bg = NO_COLOR;
        self.image_count = 0;
        self.lines[0] = Line::EMPTY;
    }
}

// ── CSS subset ──────────────────────────────────────────────────────────────
// A deliberately small CSS engine: it parses `<style>` blocks and inline
// `style=` attributes for the four properties that matter to a text-flow
// renderer -- color, font-weight (bold), display:none (hide), and text-align
// -- and matches simple selectors (tag, .class, #id). NO cascade specificity
// beyond source order + tag<class<id<inline, no box model, no layout
// properties. Enough to make server-rendered pages show their colors, hidden
// bits, and emphasis; not a general CSS implementation.
const MAX_RULES: usize = 64;
const CSS_MAX: usize = 8192;

#[derive(Clone, Copy)]
struct CssRule {
    kind: u8, // 0 = tag, 1 = class, 2 = id, 3 = universal (*)
    name: [u8; 24],
    nlen: usize,
    color: u32, // NO_COLOR = unset
    bg: u32,    // background color, NO_COLOR = unset
    bold: u8,   // 0 unset, 1 bold, 2 normal
    hidden: u8, // 0 unset, 1 none, 2 shown
    align: u8,  // 0 unset, 1 left, 2 center, 3 right
}

const EMPTY_RULE: CssRule = CssRule { kind: 0, name: [0; 24], nlen: 0, color: NO_COLOR, bg: NO_COLOR, bold: 0, hidden: 0, align: 0 };

static mut CSS_BUF: [u8; CSS_MAX] = [0; CSS_MAX];
static mut CSS_LEN: usize = 0;
static mut RULES: [CssRule; MAX_RULES] = [EMPTY_RULE; MAX_RULES];
static mut NRULES: usize = 0;

// CSS custom properties (`--name: value`, usually from `:root`). Modern CSS
// routes nearly every color through `var(--name)`, so without resolving these
// a real site's stylesheet applies nothing.
const MAX_VARS: usize = 96;
const VAR_NAME_MAX: usize = 40;
const VAR_VAL_MAX: usize = 64;
#[derive(Clone, Copy)]
struct CssVar {
    name: [u8; VAR_NAME_MAX],
    nlen: usize,
    val: [u8; VAR_VAL_MAX],
    vlen: usize,
}
const EMPTY_VAR: CssVar = CssVar { name: [0; VAR_NAME_MAX], nlen: 0, val: [0; VAR_VAL_MAX], vlen: 0 };
static mut VARS: [CssVar; MAX_VARS] = [EMPTY_VAR; MAX_VARS];
static mut NVARS: usize = 0;

fn css_reset() {
    unsafe {
        CSS_LEN = 0;
        NRULES = 0;
        NVARS = 0;
    }
}

/// Look up a `--name` custom property's value (empty slice if undefined).
fn var_lookup(name: &[u8]) -> &'static [u8] {
    let nr = unsafe { NVARS };
    for i in 0..nr {
        let v = unsafe { &(&*&raw const VARS)[i] };
        if eq_ignore_case(&v.name[..v.nlen], name) {
            return unsafe { &(&*&raw const VARS)[i].val[..v.vlen] };
        }
    }
    &[]
}

/// Resolve a declaration value: if it's `var(--name)` or `var(--name,
/// fallback)`, substitute the variable's value (or the fallback); otherwise
/// return it unchanged. One level deep -- nested var() in a var value is not
/// re-expanded.
fn resolve_var(val: &[u8]) -> &[u8] {
    let v = trim(val);
    if v.len() > 5 && eq_ignore_case(&v[..4], b"var(") && v[v.len() - 1] == b')' {
        let inner = &v[4..v.len() - 1];
        let (name, fallback) = match inner.iter().position(|&c| c == b',') {
            Some(p) => (trim(&inner[..p]), trim(&inner[p + 1..])),
            None => (trim(inner), &b""[..]),
        };
        let resolved = var_lookup(name);
        if !resolved.is_empty() {
            return resolved;
        }
        return fallback;
    }
    v
}

/// Pre-pass over the captured CSS: record every `--name: value` custom
/// property so `var()` references resolve regardless of rule order.
fn collect_vars() {
    let css = unsafe { &(&*&raw const CSS_BUF)[..CSS_LEN] };
    let n = css.len();
    let mut i = 0usize;
    while i + 2 < n {
        if css[i] == b'-' && css[i + 1] == b'-' {
            // Property name runs until ':'.
            let ns = i;
            let mut j = i + 2;
            while j < n && css[j] != b':' && css[j] != b';' && css[j] != b'{' && css[j] != b'}' {
                j += 1;
            }
            if j < n && css[j] == b':' {
                let name = trim(&css[ns..j]);
                let vs = j + 1;
                let mut k = vs;
                while k < n && css[k] != b';' && css[k] != b'}' {
                    k += 1;
                }
                let val = trim(&css[vs..k]);
                if !name.is_empty() && !val.is_empty() {
                    unsafe {
                        if NVARS < MAX_VARS {
                            let v = &mut (&mut *&raw mut VARS)[NVARS];
                            v.nlen = name.len().min(VAR_NAME_MAX);
                            v.name[..v.nlen].copy_from_slice(&name[..v.nlen]);
                            v.vlen = val.len().min(VAR_VAL_MAX);
                            v.val[..v.vlen].copy_from_slice(&val[..v.vlen]);
                            NVARS += 1;
                        }
                    }
                }
                i = k;
                continue;
            }
        }
        i += 1;
    }
}

fn css_push_byte(b: u8) {
    unsafe {
        if CSS_LEN < CSS_MAX {
            (&mut *&raw mut CSS_BUF)[CSS_LEN] = b;
            CSS_LEN += 1;
        }
    }
}

/// Parse a CSS color: `#rgb`, `#rrggbb`, `rgb(r,g,b)`, or a small set of named
/// colors. Returns 0x00RRGGBB or None.
fn parse_color(s: &[u8]) -> Option<u32> {
    // Trim leading/trailing spaces.
    let mut a = 0;
    let mut b = s.len();
    while a < b && (s[a] == b' ' || s[a] == b'\t') {
        a += 1;
    }
    while b > a && (s[b - 1] == b' ' || s[b - 1] == b'\t' || s[b - 1] == b';') {
        b -= 1;
    }
    let s = &s[a..b];
    if s.is_empty() {
        return None;
    }
    let hexval = |c: u8| -> Option<u32> {
        match c {
            b'0'..=b'9' => Some((c - b'0') as u32),
            b'a'..=b'f' => Some((c - b'a' + 10) as u32),
            b'A'..=b'F' => Some((c - b'A' + 10) as u32),
            _ => None,
        }
    };
    if s[0] == b'#' {
        let h = &s[1..];
        if h.len() == 3 {
            let r = hexval(h[0])?;
            let g = hexval(h[1])?;
            let bl = hexval(h[2])?;
            return Some((r * 17) << 16 | (g * 17) << 8 | (bl * 17));
        } else if h.len() == 6 {
            let r = hexval(h[0])? * 16 + hexval(h[1])?;
            let g = hexval(h[2])? * 16 + hexval(h[3])?;
            let bl = hexval(h[4])? * 16 + hexval(h[5])?;
            return Some(r << 16 | g << 8 | bl);
        }
        return None;
    }
    if s.len() >= 4 && eq_ignore_case(&s[..4], b"rgb(") {
        let inner = &s[4..s.len().saturating_sub(1)];
        let mut vals = [0u32; 3];
        let mut vi = 0;
        let mut cur = 0u32;
        let mut any = false;
        for &c in inner {
            match c {
                b'0'..=b'9' => {
                    cur = cur * 10 + (c - b'0') as u32;
                    any = true;
                },
                b',' => {
                    if vi < 3 {
                        vals[vi] = cur.min(255);
                        vi += 1;
                    }
                    cur = 0;
                    any = false;
                },
                _ => {},
            }
        }
        if any && vi < 3 {
            vals[vi] = cur.min(255);
            vi += 1;
        }
        if vi == 3 {
            return Some(vals[0] << 16 | vals[1] << 8 | vals[2]);
        }
        return None;
    }
    // Named subset.
    let named: [(&[u8], u32); 12] = [
        (b"black", 0x000000),
        (b"white", 0xFFFFFF),
        (b"red", 0xFF0000),
        (b"green", 0x008000),
        (b"blue", 0x0000FF),
        (b"gray", 0x808080),
        (b"grey", 0x808080),
        (b"silver", 0xC0C0C0),
        (b"yellow", 0xFFFF00),
        (b"orange", 0xFFA500),
        (b"purple", 0x800080),
        (b"navy", 0x000080),
    ];
    for (n, v) in named {
        if eq_ignore_case(s, n) {
            return Some(v);
        }
    }
    None
}

/// Apply one `prop: value` declaration to the style out-params.
fn apply_decl(prop: &[u8], val: &[u8], color: &mut u32, bg: &mut u32, bold: &mut u8, hidden: &mut u8, align: &mut u8) {
    // Substitute a var(--name) reference with the custom property's value.
    let val = resolve_var(val);
    if eq_ignore_case(prop, b"color") {
        if let Some(c) = parse_color(val) {
            *color = c;
        }
    } else if eq_ignore_case(prop, b"background-color") || eq_ignore_case(prop, b"background") {
        // For shorthand `background`, take the first token that parses as a
        // color (ignoring url()/position/repeat we can't render).
        for tok in trim(val).split(|&c| c == b' ' || c == b'\t') {
            if let Some(c) = parse_color(tok) {
                *bg = c;
                break;
            }
        }
    } else if eq_ignore_case(prop, b"font-weight") {
        // bold / 600-900 -> bold; normal/400 -> normal.
        let v = trim(val);
        if eq_ignore_case(v, b"bold") || eq_ignore_case(v, b"bolder") || v.first().is_some_and(|&c| (b'6'..=b'9').contains(&c)) {
            *bold = 1;
        } else if eq_ignore_case(v, b"normal") || v.first() == Some(&b'4') || v.first() == Some(&b'3') {
            *bold = 2;
        }
    } else if eq_ignore_case(prop, b"display") {
        if eq_ignore_case(trim(val), b"none") {
            *hidden = 1;
        } else {
            *hidden = 2;
        }
    } else if eq_ignore_case(prop, b"text-align") {
        let v = trim(val);
        if eq_ignore_case(v, b"center") {
            *align = 2;
        } else if eq_ignore_case(v, b"right") {
            *align = 3;
        } else if eq_ignore_case(v, b"left") {
            *align = 1;
        }
    }
}

fn trim(s: &[u8]) -> &[u8] {
    let mut a = 0;
    let mut b = s.len();
    while a < b && (s[a] == b' ' || s[a] == b'\t' || s[a] == b'\n' || s[a] == b'\r') {
        a += 1;
    }
    while b > a && (s[b - 1] == b' ' || s[b - 1] == b'\t' || s[b - 1] == b'\n' || s[b - 1] == b'\r' || s[b - 1] == b';') {
        b -= 1;
    }
    &s[a..b]
}

/// Parse the `style="..."` attribute value into style out-params.
fn parse_inline_style(style: &[u8], color: &mut u32, bg: &mut u32, bold: &mut u8, hidden: &mut u8, align: &mut u8) {
    for decl in style.split(|&c| c == b';') {
        if let Some(colon) = decl.iter().position(|&c| c == b':') {
            apply_decl(trim(&decl[..colon]), &decl[colon + 1..], color, bg, bold, hidden, align);
        }
    }
}

/// Parse the captured `<style>` text (CSS_BUF) into RULES.
fn parse_css() {
    collect_vars(); // record --custom-properties first so var() resolves
    let css = unsafe { &(&*&raw const CSS_BUF)[..CSS_LEN] };
    let n = css.len();
    let mut i = 0usize;
    while i < n {
        // Selector list up to '{'.
        let sel_start = i;
        while i < n && css[i] != b'{' {
            i += 1;
        }
        if i >= n {
            break;
        }
        let selectors = trim(&css[sel_start..i]);
        i += 1; // past '{'
        let decl_start = i;
        while i < n && css[i] != b'}' {
            i += 1;
        }
        let decls = &css[decl_start..i.min(n)];
        i += 1; // past '}'

        // Parse this block's declarations once.
        let (mut color, mut bg, mut bold, mut hidden, mut align) = (NO_COLOR, NO_COLOR, 0u8, 0u8, 0u8);
        for decl in decls.split(|&c| c == b';') {
            if let Some(colon) = decl.iter().position(|&c| c == b':') {
                apply_decl(trim(&decl[..colon]), &decl[colon + 1..], &mut color, &mut bg, &mut bold, &mut hidden, &mut align);
            }
        }
        if color == NO_COLOR && bg == NO_COLOR && bold == 0 && hidden == 0 && align == 0 {
            continue; // nothing we understand
        }
        // One rule per comma-separated selector (last simple token wins).
        for sel in selectors.split(|&c| c == b',') {
            let sel = trim(sel);
            if sel.is_empty() {
                continue;
            }
            // Take the last whitespace-separated token (ignore combinators).
            let tok = sel.rsplit(|&c| c == b' ' || c == b'>' || c == b'\t').next().unwrap_or(sel);
            if tok.is_empty() {
                continue;
            }
            let (kind, name) = match tok[0] {
                b'.' => (1u8, &tok[1..]),
                b'#' => (2u8, &tok[1..]),
                b'*' => (3u8, &tok[..0]),
                _ => (0u8, tok),
            };
            // Strip any pseudo/attribute suffix from a tag/class/id token.
            let mut nl = 0;
            while nl < name.len() && (name[nl].is_ascii_alphanumeric() || name[nl] == b'-' || name[nl] == b'_') {
                nl += 1;
            }
            let name = &name[..nl];
            unsafe {
                if NRULES < MAX_RULES {
                    let r = &mut (&mut *&raw mut RULES)[NRULES];
                    r.kind = kind;
                    r.nlen = name.len().min(24);
                    r.name[..r.nlen].copy_from_slice(&name[..r.nlen]);
                    r.color = color;
                    r.bg = bg;
                    r.bold = bold;
                    r.hidden = hidden;
                    r.align = align;
                    NRULES += 1;
                }
            }
        }
    }
}

/// True if `class_attr` (space-separated) contains `name`.
fn has_class(class_attr: &[u8], name: &[u8]) -> bool {
    if name.is_empty() {
        return false;
    }
    class_attr.split(|&c| c == b' ' || c == b'\t').any(|c| eq_ignore_case(c, name))
}

/// Match all rules against an element and fold their properties into the
/// out-params, in tag < class < id order so more specific wins.
fn match_rules(tag: &[u8], class_attr: &[u8], id_attr: &[u8], color: &mut u32, bg: &mut u32, bold: &mut u8, hidden: &mut u8, align: &mut u8) {
    for pass in 0..4u8 {
        // pass 0: universal, 1: tag, 2: class, 3: id (increasing specificity)
        let nr = unsafe { NRULES };
        for ri in 0..nr {
            let r = unsafe { (&*&raw const RULES)[ri] };
            let want = match pass {
                0 => r.kind == 3,
                1 => r.kind == 0 && eq_ignore_case(&r.name[..r.nlen], tag),
                2 => r.kind == 1 && has_class(class_attr, &r.name[..r.nlen]),
                _ => r.kind == 2 && eq_ignore_case(&r.name[..r.nlen], id_attr),
            };
            if want {
                if r.color != NO_COLOR {
                    *color = r.color;
                }
                if r.bg != NO_COLOR {
                    *bg = r.bg;
                }
                if r.bold != 0 {
                    *bold = r.bold;
                }
                if r.hidden != 0 {
                    *hidden = r.hidden;
                }
                if r.align != 0 {
                    *align = r.align;
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Ctx {
    Normal,
    SkipScript,
    SkipStyle,
    Title,
    Pre,
}

/// A saved element style, pushed on open and restored on close.
#[derive(Clone, Copy)]
struct SavedStyle {
    color: u32,
    bg: u32,
    bold: bool,
    align: u8,
    hidden: bool,
}

struct Layout<'a> {
    page: &'a mut Page,
    cols: usize,
    kind: LineKind,
    bold: bool,
    link: u8,
    /// Pending "start a fresh line before the next visible character".
    break_before: bool,
    /// Collapse runs of whitespace outside <pre>.
    last_was_space: bool,
    /// Current CSS-derived style.
    color: u32,
    bg: u32,
    align: u8,
    hidden: bool,
    /// Image index for the next line to emit (u8::MAX = none).
    img: u8,
    /// Element style stack (pushed on open tag, popped on close tag).
    sstack: [SavedStyle; 32],
    sdepth: usize,
}

impl<'a> Layout<'a> {
    fn cur(&mut self) -> &mut Line {
        &mut self.page.lines[self.page.line_count.min(MAX_LINES - 1)]
    }

    fn newline(&mut self) {
        if self.page.line_count + 1 >= MAX_LINES {
            self.page.truncated = true;
            return;
        }
        self.page.line_count += 1;
        let kind = self.kind;
        let link = self.link;
        let bold = self.bold;
        let color = self.color;
        let bg = self.bg;
        let align = self.align;
        let img = self.img;
        let l = self.cur();
        // Zero the entered line's length: `Page::reset` no longer wipes the
        // whole (100KiB) line buffer, so a reused slot may carry a stale
        // length from a previous page -- clear it here instead.
        l.len = 0;
        l.kind = kind;
        l.link = link;
        l.bold = bold;
        l.color = color;
        l.bg = bg;
        l.align = align;
        l.img = img;
        self.last_was_space = true; // swallow leading spaces on the new line
    }

    fn blank_line(&mut self) {
        if self.cur().len > 0 {
            self.newline();
        }
        // A visually blank separator line (only once -- collapse runs).
        if self.page.line_count > 0
            && self.page.lines[self.page.line_count - 1].len == 0
            && self.cur().len == 0
        {
            return;
        }
        self.newline();
    }

    fn push_char(&mut self, b: u8) {
        if self.page.truncated || self.hidden {
            return; // display:none content is not laid out
        }
        let is_space = b == b' ';
        if is_space && self.last_was_space && self.kind != LineKind::Pre {
            return;
        }
        self.last_was_space = is_space;
        if self.break_before {
            self.break_before = false;
            if self.cur().len > 0 {
                self.newline();
            }
        }
        let cols = self.cols;
        if self.cur().len >= cols {
            if self.kind == LineKind::Pre {
                return; // hard truncate inside pre, no wrap
            }
            self.wrap();
            if is_space {
                return; // the space became the break
            }
        }
        let kind = self.kind;
        let link = self.link;
        let bold = self.bold;
        let color = self.color;
        let bg = self.bg;
        let align = self.align;
        let img = self.img;
        let l = self.cur();
        if l.len == 0 {
            l.kind = kind;
            l.link = link;
            l.bold = bold;
            l.color = color;
            l.bg = bg;
            l.align = align;
            l.img = img;
            if is_space {
                return;
            }
        }
        let len = l.len;
        l.text[len] = b;
        l.len = len + 1;
    }

    /// Word wrap: move the tail after the last space onto a fresh line.
    fn wrap(&mut self) {
        let cols = self.cols;
        let line_idx = self.page.line_count.min(MAX_LINES - 1);
        let mut split = 0;
        {
            let l = &self.page.lines[line_idx];
            for i in (0..l.len).rev() {
                if l.text[i] == b' ' {
                    split = i;
                    break;
                }
            }
        }
        if split == 0 || split + 1 >= cols {
            // One giant word: hard break.
            self.newline();
            return;
        }
        let mut tail = [0u8; MAX_COLS];
        let tail_len;
        {
            let l = &mut self.page.lines[line_idx];
            tail_len = l.len - (split + 1);
            tail[..tail_len].copy_from_slice(&l.text[split + 1..l.len]);
            l.len = split;
        }
        self.newline();
        if !self.page.truncated {
            let l = self.cur();
            l.text[..tail_len].copy_from_slice(&tail[..tail_len]);
            l.len = tail_len;
        }
    }
}

fn eq_ignore_case(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_ascii_lowercase() == *y)
}

/// HTML void elements: no closing tag, so they get no CSS style frame.
fn is_void(name: &[u8]) -> bool {
    matches!(
        name,
        b"br" | b"img" | b"hr" | b"input" | b"meta" | b"link" | b"base" | b"area" | b"col" | b"embed" | b"source" | b"track" | b"wbr"
    )
}

/// Extract the value of `attr` from a tag's attribute bytes (quoted with
/// `"` or `'`, or bare until whitespace).
fn attr_value<'t>(tag: &'t [u8], attr: &[u8]) -> Option<&'t [u8]> {
    let mut i = 0;
    while i + attr.len() + 1 < tag.len() {
        let here = &tag[i..];
        if (i == 0 || tag[i - 1] == b' ' || tag[i - 1] == b'\t')
            && here.len() > attr.len()
            && eq_ignore_case(&here[..attr.len()], attr)
            && here[attr.len()] == b'='
        {
            let v = &here[attr.len() + 1..];
            return Some(match v.first() {
                Some(&q) if q == b'"' || q == b'\'' => {
                    let end = v[1..].iter().position(|&c| c == q).map(|p| p + 1).unwrap_or(v.len());
                    &v[1..end]
                },
                _ => {
                    let end = v.iter().position(|&c| c == b' ' || c == b'\t').unwrap_or(v.len());
                    &v[..end]
                },
            });
        }
        i += 1;
    }
    None
}

/// Lay `html` out into `page` at `cols` columns. The whole engine in one
/// pass: a hand-rolled tokenizer feeding the line builder above.
pub fn layout(html: &[u8], cols: usize, page: &mut Page) {
    page.reset();
    css_reset();
    tokenize(html, cols, page);
}

/// Like `layout`, but pre-loads `external_css` (the concatenated text of the
/// document's external stylesheets) into the rule table before tokenizing, so
/// `<link rel=stylesheet>` styles apply to the whole page -- the embedder
/// fetches those sheets and passes them here.
pub fn layout_styled(html: &[u8], external_css: &[u8], cols: usize, page: &mut Page) {
    page.reset();
    css_reset();
    for &b in external_css.iter().take(CSS_MAX) {
        css_push_byte(b);
    }
    parse_css();
    unsafe { CSS_LEN = 0 }; // keep the parsed rules; free the buffer for inline <style>
    tokenize(html, cols, page);
}

fn tokenize(html: &[u8], cols: usize, page: &mut Page) {
    let cols = cols.clamp(20, MAX_COLS);
    let mut lay = Layout {
        page,
        cols,
        kind: LineKind::Text,
        bold: false,
        link: u8::MAX,
        break_before: false,
        last_was_space: true,
        color: NO_COLOR,
        bg: NO_COLOR,
        align: 0,
        hidden: false,
        img: u8::MAX,
        sstack: [SavedStyle { color: NO_COLOR, bg: NO_COLOR, bold: false, align: 0, hidden: false }; 32],
        sdepth: 0,
    };
    let mut ctx = Ctx::Normal;
    let mut i = 0usize;
    while i < html.len() {
        let b = html[i];
        if b == b'<' {
            // Find the tag end.
            let Some(rel_end) = html[i + 1..].iter().position(|&c| c == b'>') else { break };
            let tag_full = &html[i + 1..i + 1 + rel_end];
            i += rel_end + 2;
            if tag_full.starts_with(b"!--") {
                // Comment: skip to -->
                if let Some(p) = find(&html[i..], b"-->") {
                    i += p + 3;
                }
                continue;
            }
            let closing = tag_full.starts_with(b"/");
            let name_part = if closing { &tag_full[1..] } else { tag_full };
            let name_end = name_part
                .iter()
                .position(|&c| c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' || c == b'/')
                .unwrap_or(name_part.len());
            let name = &name_part[..name_end];
            let mut lower = [0u8; 12];
            let nl = name.len().min(12);
            for (d, s) in lower[..nl].iter_mut().zip(name) {
                *d = s.to_ascii_lowercase();
            }
            let name = &lower[..nl];

            match ctx {
                Ctx::SkipScript => {
                    if closing && name == b"script" {
                        ctx = Ctx::Normal;
                    }
                    continue;
                },
                Ctx::SkipStyle => {
                    if closing && name == b"style" {
                        ctx = Ctx::Normal;
                        parse_css(); // captured CSS -> rules
                    }
                    continue;
                },
                Ctx::Title => {
                    if closing && name == b"title" {
                        ctx = Ctx::Normal;
                    }
                    continue;
                },
                _ => {},
            }

            // Generic CSS style frames: push on every opening non-void element,
            // pop on its close. Color/bold/hidden/align come from matching
            // <style> rules + inline style=, inheriting the parent frame. The
            // specific tag arms below still own structural layout (line breaks,
            // headings, links, the bold toggle).
            if !is_void(name) {
                if closing {
                    if lay.sdepth > 0 {
                        lay.sdepth -= 1;
                        if lay.sdepth < lay.sstack.len() {
                            let s = lay.sstack[lay.sdepth];
                            lay.color = s.color;
                            lay.bg = s.bg;
                            lay.bold = s.bold;
                            lay.align = s.align;
                            lay.hidden = s.hidden;
                        }
                    }
                } else {
                    if lay.sdepth < lay.sstack.len() {
                        lay.sstack[lay.sdepth] = SavedStyle {
                            color: lay.color,
                            bg: lay.bg,
                            bold: lay.bold,
                            align: lay.align,
                            hidden: lay.hidden,
                        };
                    }
                    lay.sdepth += 1;
                    let class_attr = attr_value(tag_full, b"class").unwrap_or(b"");
                    let id_attr = attr_value(tag_full, b"id").unwrap_or(b"");
                    let (mut rc, mut rbg, mut rb, mut rh, mut ra) = (NO_COLOR, NO_COLOR, 0u8, 0u8, 0u8);
                    match_rules(name, class_attr, id_attr, &mut rc, &mut rbg, &mut rb, &mut rh, &mut ra);
                    if let Some(st) = attr_value(tag_full, b"style") {
                        parse_inline_style(st, &mut rc, &mut rbg, &mut rb, &mut rh, &mut ra);
                    }
                    if rc != NO_COLOR {
                        lay.color = rc;
                    }
                    if rbg != NO_COLOR {
                        lay.bg = rbg;
                        // A background on <body>/<html> becomes the page background.
                        if name == b"body" || name == b"html" {
                            lay.page.bg = rbg;
                        }
                    }
                    if rb != 0 {
                        lay.bold = rb == 1;
                    }
                    if rh != 0 {
                        lay.hidden = rh == 1;
                    }
                    if ra != 0 {
                        lay.align = ra - 1;
                    }
                }
            }

            match (closing, name) {
                (false, b"script") => ctx = Ctx::SkipScript,
                (false, b"style") => ctx = Ctx::SkipStyle,
                (false, b"title") => ctx = Ctx::Title,
                (false, b"img") => {
                    // Register the image and emit an image line (its index +
                    // alt fallback), then reserve rows for the picture. The
                    // embedder fetches/decodes/blits it over that space.
                    if lay.page.image_count < MAX_IMAGES {
                        if let Some(src) = attr_value(tag_full, b"src") {
                            let idx = lay.page.image_count;
                            let n = src.len().min(MAX_URL);
                            lay.page.images[idx].src[..n].copy_from_slice(&src[..n]);
                            lay.page.images[idx].len = n;
                            lay.page.image_count += 1;
                            lay.blank_line();
                            lay.kind = LineKind::Image;
                            lay.img = idx as u8;
                            let alt = attr_value(tag_full, b"alt").unwrap_or(b"[image]");
                            let alt = if alt.is_empty() { b"[image]" as &[u8] } else { alt };
                            for &b in alt {
                                if b >= 0x20 {
                                    lay.push_char(b);
                                }
                            }
                            lay.newline();
                            lay.img = u8::MAX;
                            lay.kind = LineKind::Text;
                            for _ in 0..IMG_RESERVE_ROWS {
                                lay.newline();
                            }
                        }
                    }
                },
                (false, b"br") => lay.newline(),
                (false, b"p") | (true, b"p") | (false, b"div") | (true, b"div") => {
                    lay.kind = LineKind::Text;
                    lay.blank_line();
                },
                (false, b"h1") => {
                    lay.blank_line();
                    lay.kind = LineKind::Heading1;
                },
                (false, b"h2") => {
                    lay.blank_line();
                    lay.kind = LineKind::Heading2;
                },
                (false, b"h3") => {
                    lay.blank_line();
                    lay.kind = LineKind::Heading3;
                },
                (true, b"h1") | (true, b"h2") | (true, b"h3") => {
                    lay.kind = LineKind::Text;
                    lay.blank_line();
                },
                (false, b"pre") => {
                    lay.blank_line();
                    lay.kind = LineKind::Pre;
                    ctx = Ctx::Pre;
                },
                (true, b"pre") => {
                    lay.kind = LineKind::Text;
                    ctx = Ctx::Normal;
                    lay.blank_line();
                },
                (false, b"li") => {
                    if lay.cur().len > 0 {
                        lay.newline();
                    }
                    lay.kind = LineKind::ListItem;
                },
                (true, b"li") => {
                    lay.kind = LineKind::Text;
                    if lay.cur().len > 0 {
                        lay.newline();
                    }
                },
                (false, b"b") | (false, b"strong") => lay.bold = true,
                (true, b"b") | (true, b"strong") => lay.bold = false,
                (false, b"a") => {
                    if lay.page.link_count < MAX_LINKS {
                        if let Some(href) = attr_value(tag_full, b"href") {
                            let idx = lay.page.link_count;
                            let n = href.len().min(MAX_URL);
                            lay.page.links[idx].href[..n].copy_from_slice(&href[..n]);
                            lay.page.links[idx].len = n;
                            lay.page.link_count += 1;
                            lay.link = idx as u8;
                        }
                    }
                },
                (true, b"a") => lay.link = u8::MAX,
                (false, b"tr") | (true, b"tr") | (false, b"table") | (true, b"table") => {
                    lay.blank_line(); // tables degrade to text, rows on own lines
                },
                (false, b"td") | (false, b"th") => lay.push_char(b' '),
                _ => {},
            }
            continue;
        }

        i += 1;
        match ctx {
            Ctx::SkipScript => continue,
            Ctx::SkipStyle => {
                css_push_byte(b); // capture CSS text for parse_css()
                continue;
            },
            Ctx::Title => {
                if lay.page.title_len < 64 && b >= 0x20 {
                    let tl = lay.page.title_len;
                    lay.page.title[tl] = b;
                    lay.page.title_len = tl + 1;
                }
                continue;
            },
            _ => {},
        }

        match b {
            b'&' => {
                // Entity: try the named handful.
                let rest = &html[i..];
                let table: [(&[u8], u8); 6] = [
                    (b"amp;", b'&'),
                    (b"lt;", b'<'),
                    (b"gt;", b'>'),
                    (b"quot;", b'"'),
                    (b"#39;", b'\''),
                    (b"nbsp;", b' '),
                ];
                let mut matched = false;
                for (ent, ch) in table {
                    if rest.starts_with(ent) {
                        lay.push_char(ch);
                        i += ent.len();
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    lay.push_char(b'&');
                }
            },
            b'\n' => {
                if ctx == Ctx::Pre {
                    lay.newline();
                } else {
                    lay.push_char(b' ');
                }
            },
            b'\r' | b'\t' => {
                if ctx != Ctx::Pre {
                    lay.push_char(b' ');
                }
            },
            0x20..=0x7E => lay.push_char(b),
            _ => {}, // non-ASCII: skipped (font_unicode integration is future work)
        }
    }
    // Account for the final in-progress line.
    if lay.cur().len > 0 && lay.page.line_count < MAX_LINES {
        lay.page.line_count += 1;
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(html: &str) -> (std::vec::Vec<String>, usize) {
        let mut page = std::boxed::Box::new(Page::new());
        layout(html.as_bytes(), 40, &mut page);
        let lines = page.lines[..page.line_count]
            .iter()
            .map(|l| String::from_utf8_lossy(l.text()).into_owned())
            .collect();
        (lines, page.link_count)
    }

    #[test]
    fn headings_paragraphs_and_wrap() {
        let (lines, _) = render(
            "<html><title>T</title><body><h1>Hello LingOS</h1>\
             <p>This is a paragraph that is definitely long enough to wrap \
             at forty columns in the layout engine.</p></body></html>",
        );
        assert!(lines.iter().any(|l| l == "Hello LingOS"));
        assert!(lines.iter().all(|l| l.len() <= 40));
        assert!(lines.len() > 3);
    }

    #[test]
    fn links_are_extracted_and_scripts_skipped() {
        let (lines, links) = render(
            "<script>alert('never seen');</script>\
             <p>Go to <a href=\"/docs.html\">the docs</a> now.</p>",
        );
        assert_eq!(links, 1);
        assert!(lines.iter().any(|l| l.contains("the docs")));
        assert!(!lines.iter().any(|l| l.contains("alert")));
    }

    #[test]
    fn entities_and_pre() {
        let (lines, _) = render("<pre>a &lt;tag&gt; &amp; more\nline2</pre>");
        assert!(lines.iter().any(|l| l == "a <tag> & more"));
        assert!(lines.iter().any(|l| l == "line2"));
    }
}
