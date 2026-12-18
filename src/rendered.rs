//! Files drawn as they look rather than as their text: web pages, SVG
//! pictures, PDFs, diagrams (Mermaid and Graphviz), tables (CSV and TSV)
//! and Jupyter notebooks.
//!
//! Each is shown in a web view (see [`crate::web_view`]) that asks for the
//! page, and for everything the page refers to, at `nexus://` addresses
//! answered here. An address is a path from the top of the file's site:
//! the workspace folder when the file is inside it, or else the file's own
//! folder. So a page's stylesheets, scripts and pictures load as they would
//! from a local web server started in that folder, relative addresses and
//! ones from the top (`/css/site.css`) alike. Nothing outside the site is
//! given out, nor any hidden file or folder (`.env`, `.git`, `.ssh`).
//!
//! Pages made here for the other kinds (a diagram, a table, a notebook)
//! take their colors from the theme.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use gpui::Rgba;

use crate::theme;

/// The scheme of the addresses a web view asks this module for.
pub const SCHEME: &str = "nexus";
/// The start of every such address.
pub const ORIGIN: &str = "nexus://localhost";
/// Addresses under this path are Nexus's own: the page made for a file,
/// and the scripts that draw diagrams.
const OWN: &str = "/__nexus__/";
/// A table shows no more rows than this.
const MAX_TABLE_ROWS: usize = 20_000;
/// Nor more columns.
const MAX_TABLE_COLUMNS: usize = 400;
/// A web view keeps up with at most this many of the files it was given.
const MAX_WATCHED: usize = 400;

/// How a file is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Html,
    Svg,
    Pdf,
    Mermaid,
    Graphviz,
    /// Comma- or tab-separated values.
    Table { tabs: bool },
    Notebook,
}

impl Kind {
    /// What a file with this extension (any case) is drawn as, if anything.
    pub fn of(path: &Path) -> Option<Kind> {
        let extension = path.extension()?.to_string_lossy().to_lowercase();
        Some(match extension.as_str() {
            "html" | "htm" | "xhtml" => Kind::Html,
            "svg" => Kind::Svg,
            "pdf" => Kind::Pdf,
            "mmd" | "mermaid" => Kind::Mermaid,
            "dot" | "gv" => Kind::Graphviz,
            "csv" => Kind::Table { tabs: false },
            "tsv" | "tab" => Kind::Table { tabs: true },
            "ipynb" => Kind::Notebook,
            _ => return None,
        })
    }

    /// Whether the file is text, which can be shown as its source too.
    pub fn has_source(self) -> bool {
        self != Kind::Pdf
    }

    /// Whether the page shown is made here from the file, rather than
    /// being the file itself.
    fn made_here(self) -> bool {
        !matches!(self, Kind::Html | Kind::Pdf)
    }
}

/// The theme's colors, as a page writes them.
#[derive(Clone, Debug, PartialEq)]
pub struct PageColors {
    pub background: String,
    pub panel: String,
    pub raised: String,
    pub hover: String,
    pub input: String,
    pub border: String,
    pub border_strong: String,
    pub text: String,
    pub muted: String,
    pub faint: String,
    pub accent: String,
    pub red: String,
    pub dark: bool,
}

impl PageColors {
    pub fn current() -> Self {
        let background = theme::bg_app();
        let lightness = 0.2126 * background.r + 0.7152 * background.g + 0.0722 * background.b;
        PageColors {
            background: hex(background),
            panel: hex(theme::bg_sidebar()),
            raised: hex(theme::bg_active()),
            hover: hex(theme::bg_hover()),
            input: hex(theme::bg_input()),
            border: hex(theme::border()),
            border_strong: hex(theme::border_strong()),
            text: hex(theme::text()),
            muted: hex(theme::text_muted()),
            faint: hex(theme::text_faint()),
            accent: hex(theme::accent()),
            red: hex(theme::red()),
            dark: lightness < 0.5,
        }
    }
}

/// `#rrggbb` for a color.
pub fn hex(color: Rgba) -> String {
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        channel(color.r),
        channel(color.g),
        channel(color.b)
    )
}

/// An answer to one address.
pub struct Reply {
    pub status: u16,
    pub mime: String,
    pub body: Cow<'static, [u8]>,
}

impl Reply {
    fn not_found() -> Self {
        Reply {
            status: 404,
            mime: "text/plain; charset=utf-8".into(),
            body: Cow::Borrowed(b"Not found"),
        }
    }

    fn page(html: String) -> Self {
        Reply {
            status: 200,
            mime: "text/html; charset=utf-8".into(),
            body: Cow::Owned(html.into_bytes()),
        }
    }
}

/// One file shown in a web view, and the folder its page may draw on.
pub struct Site {
    /// The top of the site: what `/` is.
    root: PathBuf,
    /// The same, with links followed, to tell when a link leads out.
    real_root: PathBuf,
    file: PathBuf,
    /// What the file is drawn as; `None` for the drawer, the page that
    /// draws diagrams written in Markdown and has no file.
    kind: Option<Kind>,
    colors: Mutex<PageColors>,
    /// Every file given to the page, and when it had last been written
    /// then, to show the page again when one changes.
    served: Mutex<HashMap<PathBuf, Option<SystemTime>>>,
}

impl Site {
    /// The site for `file`, a file of `kind`, opened from the workspace
    /// folder `workspace`.
    pub fn new(file: &Path, workspace: &Path, kind: Kind, colors: PageColors) -> Self {
        let folder = file.parent().unwrap_or(Path::new("/")).to_path_buf();
        // A whole home folder, or the whole disk, is no site: it holds
        // everything else the user has.
        let broad = |path: &Path| {
            path.parent().is_none() || crate::platform::home_dir().as_deref() == Some(path)
        };
        let root = if file.starts_with(workspace) && !broad(workspace) {
            workspace.to_path_buf()
        } else {
            folder
        };
        Site {
            real_root: fs::canonicalize(&root).unwrap_or_else(|_| root.clone()),
            root,
            file: file.to_path_buf(),
            kind: Some(kind),
            colors: Mutex::new(colors),
            served: Mutex::new(HashMap::new()),
        }
    }

    /// The site of the page that draws the diagrams written in Markdown
    /// (see [`crate::diagrams`]). It gives out no files.
    pub fn drawer() -> Self {
        Site {
            root: PathBuf::new(),
            real_root: PathBuf::new(),
            file: PathBuf::new(),
            kind: None,
            colors: Mutex::new(PageColors::current()),
            served: Mutex::new(HashMap::new()),
        }
    }

    /// The address the web view opens.
    pub fn start(&self) -> String {
        match self.kind {
            Some(kind) if !kind.made_here() => self
                .address_of(&self.file)
                .unwrap_or_else(|| format!("{ORIGIN}{OWN}view")),
            _ => format!("{ORIGIN}{OWN}view"),
        }
    }

    /// The colors the pages made here use from now on.
    pub fn set_colors(&self, colors: PageColors) {
        *lock(&self.colors) = colors;
    }

    /// Whether the page shown depends on the theme's colors.
    pub fn themed(&self) -> bool {
        self.kind.is_some_and(Kind::made_here)
    }

    /// The address of a file in the site.
    fn address_of(&self, path: &Path) -> Option<String> {
        let relative = path.strip_prefix(&self.root).ok()?;
        let mut address = String::from(ORIGIN);
        for part in relative.components() {
            address.push('/');
            address.push_str(&percent_encoded(&part.as_os_str().to_string_lossy()));
        }
        Some(address)
    }

    /// The file an address of this site leads to, if it is one; for links
    /// followed out of the page.
    pub fn file_at(&self, address: &str) -> Option<PathBuf> {
        let rest = address.strip_prefix(ORIGIN)?;
        let path = rest.split(['?', '#']).next().unwrap_or_default();
        if path.starts_with(OWN) || self.kind.is_none() {
            return None;
        }
        let path = crate::markdown::percent_decoded(path);
        self.resolve(&path).or_else(|| {
            // A link to a file that is not there yet, or to a folder.
            let relative = clean_relative(&path)?;
            Some(self.root.join(relative))
        })
    }

    /// Answers a request for `path`, the part of an address after the
    /// origin (still percent-encoded, without its query).
    pub fn respond(&self, path: &str) -> Reply {
        let path = path.split(['?', '#']).next().unwrap_or_default();
        if let Some(own) = path.strip_prefix(OWN) {
            return match own {
                "view" => Reply::page(self.page()),
                name => match own_script(name) {
                    Some(script) => Reply {
                        status: 200,
                        mime: "text/javascript; charset=utf-8".into(),
                        body: Cow::Borrowed(script),
                    },
                    None => Reply::not_found(),
                },
            };
        }
        if self.kind.is_none() {
            return Reply::not_found();
        }
        let path = crate::markdown::percent_decoded(path);
        let Some(file) = self.resolve(&path) else {
            return Reply::not_found();
        };
        let Ok(bytes) = fs::read(&file) else {
            return Reply::not_found();
        };
        self.note_served(&file);
        Reply {
            status: 200,
            mime: mime_for(&file, &bytes),
            body: Cow::Owned(bytes),
        }
    }

    /// The file of the site that a decoded address path leads to.
    fn resolve(&self, path: &str) -> Option<PathBuf> {
        let relative = clean_relative(path)?;
        // Tried from the top of the site, then from each folder between
        // the file and the top, nearest first: a page that names
        // `/style.css` may have been written for a server started in its
        // own folder.
        let mut tops = vec![self.root.as_path()];
        if let Some(folder) = self.file.parent() {
            tops.extend(
                folder
                    .ancestors()
                    .take_while(|folder| folder.starts_with(&self.root) && *folder != self.root),
            );
        }
        tops.into_iter().find_map(|top| {
            let mut candidate = top.join(&relative);
            if candidate.is_dir() {
                candidate.push("index.html");
            }
            (candidate.is_file() && self.inside(&candidate)).then_some(candidate)
        })
    }

    /// Whether `path` is in the site once links are followed.
    fn inside(&self, path: &Path) -> bool {
        fs::canonicalize(path).is_ok_and(|real| real.starts_with(&self.real_root))
    }

    fn note_served(&self, file: &Path) {
        let mut served = lock(&self.served);
        if served.len() < MAX_WATCHED || served.contains_key(file) {
            let written = fs::metadata(file).and_then(|meta| meta.modified()).ok();
            served.insert(file.to_path_buf(), written);
        }
    }

    /// The files given to the page, and when each had last been written.
    pub fn served(&self) -> Vec<(PathBuf, Option<SystemTime>)> {
        lock(&self.served)
            .iter()
            .map(|(path, time)| (path.clone(), *time))
            .collect()
    }

    /// Starts noting the files given to the page afresh, as it is about to
    /// be shown again.
    pub fn forget_served(&self) {
        lock(&self.served).clear();
    }

    /// The page made for the file.
    fn page(&self) -> String {
        let Some(kind) = self.kind else {
            return drawer_page();
        };
        let bytes = fs::read(&self.file).unwrap_or_default();
        self.note_served(&self.file);
        let text = String::from_utf8_lossy(&bytes);
        let colors = lock(&self.colors).clone();
        // Relative addresses in the page lead from the file's folder.
        let base = self
            .file
            .parent()
            .and_then(|folder| self.address_of(folder))
            .map(|address| format!("{address}/"))
            .unwrap_or_else(|| format!("{ORIGIN}/"));
        let name = self
            .file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match kind {
            Kind::Svg => svg_page(&name, &base, &colors),
            Kind::Mermaid => mermaid_page(&text, &base, &colors),
            Kind::Graphviz => graphviz_page(&text, &base, &colors),
            Kind::Table { tabs } => table_page(&text, tabs, &base, &colors),
            Kind::Notebook => notebook_page(&text, &base, &colors),
            Kind::Html | Kind::Pdf => String::new(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A decoded address path as a path within the site: `None` when it
/// names a hidden file or folder, or would climb out.
fn clean_relative(path: &str) -> Option<PathBuf> {
    let mut relative = PathBuf::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if !relative.pop() {
                    return None;
                }
            }
            part if part.starts_with('.') || part.contains(['\\', '\0', ':']) => return None,
            part => relative.push(part),
        }
    }
    Some(relative)
}

/// `text` safe in a path of an address.
fn percent_encoded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let plain = byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=@".contains(&byte);
        if plain {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// The type a web view is told a file has.
fn mime_for(path: &Path, bytes: &[u8]) -> String {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let (mime, text) = match extension.as_str() {
        "html" | "htm" => ("text/html", true),
        "xhtml" => ("application/xhtml+xml", true),
        "css" => ("text/css", true),
        "js" | "mjs" | "cjs" => ("text/javascript", true),
        "json" | "map" | "webmanifest" => ("application/json", true),
        "svg" => ("image/svg+xml", true),
        "xml" => ("application/xml", true),
        "txt" | "md" | "csv" | "tsv" => ("text/plain", true),
        "wasm" => ("application/wasm", false),
        "png" => ("image/png", false),
        "jpg" | "jpeg" => ("image/jpeg", false),
        "gif" => ("image/gif", false),
        "webp" => ("image/webp", false),
        "avif" => ("image/avif", false),
        "bmp" => ("image/bmp", false),
        "ico" => ("image/x-icon", false),
        "woff" => ("font/woff", false),
        "woff2" => ("font/woff2", false),
        "ttf" => ("font/ttf", false),
        "otf" => ("font/otf", false),
        "pdf" => ("application/pdf", false),
        "mp4" | "m4v" => ("video/mp4", false),
        "webm" => ("video/webm", false),
        "mov" => ("video/quicktime", false),
        "mp3" => ("audio/mpeg", false),
        "wav" => ("audio/wav", false),
        "ogg" => ("audio/ogg", false),
        _ => ("application/octet-stream", false),
    };
    // Text is read as UTF-8 unless a page says otherwise itself.
    let says_own = mime == "text/html" && {
        let head = &bytes[..bytes.len().min(1024)];
        String::from_utf8_lossy(head)
            .to_ascii_lowercase()
            .contains("charset")
    };
    if text && !says_own {
        format!("{mime}; charset=utf-8")
    } else {
        mime.to_string()
    }
}

/// One of the scripts kept in Nexus to draw diagrams, unpacked the first
/// time it is asked for.
#[cfg(target_os = "macos")]
fn own_script(name: &str) -> Option<&'static [u8]> {
    use std::io::Read as _;
    use std::sync::OnceLock;
    fn unpack(packed: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let _ = flate2::read::GzDecoder::new(packed).read_to_end(&mut out);
        out
    }
    static MERMAID: OnceLock<Vec<u8>> = OnceLock::new();
    static VIZ: OnceLock<Vec<u8>> = OnceLock::new();
    match name {
        "mermaid.js" => Some(
            MERMAID
                .get_or_init(|| unpack(include_bytes!("../assets/web/mermaid.min.js.gz")))
                .as_slice(),
        ),
        "viz.js" => Some(
            VIZ.get_or_init(|| unpack(include_bytes!("../assets/web/viz-global.js.gz")))
                .as_slice(),
        ),
        _ => None,
    }
}

/// Only a Mac shows these pages for now.
#[cfg(not(target_os = "macos"))]
fn own_script(_: &str) -> Option<&'static [u8]> {
    None
}

/// `text` safe inside HTML, in text or in a quoted attribute.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// `text` as a JavaScript string that can sit inside a `<script>`.
pub fn script_string(text: &str) -> String {
    serde_json::to_string(text)
        .unwrap_or_else(|_| "\"\"".into())
        .replace("</", "<\\/")
        .replace("<!--", "<\\!--")
}

/// The start of every page made here: the theme's colors, the address
/// relative ones lead from, and the look shared by all of them.
fn head(base: &str, colors: &PageColors, style: &str) -> String {
    let PageColors {
        background,
        panel,
        input,
        border,
        text,
        muted,
        faint,
        accent,
        red,
        ..
    } = colors;
    let scheme = if colors.dark { "dark" } else { "light" };
    format!(
        r#"<!doctype html>
<html><head><meta charset="utf-8">
<base href="{base}">
<meta name="color-scheme" content="{scheme}">
<style>
:root {{ --bg: {background}; --panel: {panel}; --input: {input}; --border: {border};
  --text: {text}; --muted: {muted}; --faint: {faint}; --accent: {accent}; --red: {red}; }}
html, body {{ margin: 0; background: var(--bg); color: var(--text);
  font: 14px/1.55 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }}
a {{ color: var(--accent); }}
.problem {{ margin: 24px; padding: 12px 14px; border: 1px solid var(--red); border-radius: 8px;
  color: var(--text); white-space: pre-wrap; font: 12.5px/1.5 Menlo, Consolas, monospace; }}
.problem b {{ color: var(--red); font-family: -apple-system, sans-serif; }}
{style}
</style></head><body>
"#
    )
}

/// A picture, fitted to the view on a sheet of white: most are drawn to
/// be seen on paper.
fn svg_page(name: &str, base: &str, colors: &PageColors) -> String {
    let source = percent_encoded(name);
    let mut page = head(
        base,
        colors,
        r#"html, body { height: 100%; overflow: hidden; }
body { display: flex; align-items: center; justify-content: center; }
img { display: block; background: #fff; border-radius: 4px;
  box-shadow: 0 0 0 1px var(--border), 0 6px 24px rgba(0,0,0,.18); }"#,
    );
    let _ = write!(
        page,
        r#"<img id="picture" src="{source}" alt="">
<script>
const picture = document.getElementById('picture');
function fit() {{
  const width = picture.naturalWidth || 300, height = picture.naturalHeight || 150;
  const scale = Math.min((innerWidth - 48) / width, (innerHeight - 48) / height);
  picture.style.width = Math.max(1, width * scale) + 'px';
  picture.style.height = Math.max(1, height * scale) + 'px';
}}
picture.addEventListener('load', fit);
picture.addEventListener('error', () => {{
  document.body.innerHTML = '<div class="problem"><b>This picture could not be drawn.</b></div>';
}});
addEventListener('resize', fit);
</script></body></html>"#
    );
    page
}

/// The look shared by the diagram pages.
const DIAGRAM_STYLE: &str = r#"body { padding: 28px; box-sizing: border-box; }
#diagram { display: flex; justify-content: center; }
#diagram svg { max-width: 100%; height: auto; }
#source { margin: 0 24px; color: var(--muted); white-space: pre-wrap;
  font: 12.5px/1.5 Menlo, Consolas, monospace; }"#;

/// Draws a problem with a diagram, then its source below.
const SHOW_PROBLEM: &str = r#"function showProblem(message) {
  const problem = document.createElement('div');
  problem.className = 'problem';
  const title = document.createElement('b');
  title.textContent = 'This diagram could not be drawn.';
  problem.append(title, '\n' + message);
  const code = document.createElement('pre');
  code.id = 'source';
  code.textContent = source;
  document.getElementById('diagram').replaceWith(problem, code);
  // Mermaid may leave its own half-drawn picture behind.
  for (const left of document.querySelectorAll('body > [id^="dnexus-"], body > [id^="nexus-"]')) left.remove();
}"#;

/// The theme for Mermaid's own, made from the theme's colors.
pub fn mermaid_theme(colors: &PageColors) -> String {
    let PageColors {
        background,
        panel,
        raised,
        hover,
        border_strong,
        text,
        muted,
        ..
    } = colors;
    format!(
        r#"{{ darkMode: {dark}, background: "{background}", fontFamily: "-apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif",
  primaryColor: "{raised}", primaryTextColor: "{text}", primaryBorderColor: "{border_strong}",
  secondaryColor: "{hover}", secondaryTextColor: "{text}", secondaryBorderColor: "{border_strong}",
  tertiaryColor: "{panel}", tertiaryTextColor: "{text}", tertiaryBorderColor: "{border_strong}",
  lineColor: "{muted}", textColor: "{text}", mainBkg: "{raised}", nodeBorder: "{border_strong}",
  clusterBkg: "{panel}", clusterBorder: "{border_strong}", titleColor: "{text}",
  edgeLabelBackground: "{background}", noteBkgColor: "{hover}", noteTextColor: "{text}",
  noteBorderColor: "{border_strong}", actorBkg: "{raised}", actorBorder: "{border_strong}",
  actorTextColor: "{text}", signalColor: "{muted}", signalTextColor: "{text}",
  labelBoxBkgColor: "{raised}", labelTextColor: "{text}", loopTextColor: "{text}" }}"#,
        dark = colors.dark,
    )
}

fn mermaid_page(source: &str, base: &str, colors: &PageColors) -> String {
    let mut page = head(base, colors, DIAGRAM_STYLE);
    let _ = write!(
        page,
        r#"<div id="diagram"></div>
<script src="/__nexus__/mermaid.js"></script>
<script>
const source = {source};
{SHOW_PROBLEM}
try {{
  mermaid.initialize({{ startOnLoad: false, securityLevel: 'strict', theme: 'base',
    suppressErrorRendering: true, themeVariables: {theme} }});
  mermaid.render('nexus-diagram', source)
    .then(({{ svg }}) => {{ document.getElementById('diagram').innerHTML = svg; }})
    .catch(problem => showProblem(String(problem && problem.message || problem)));
}} catch (problem) {{
  showProblem(String(problem && problem.message || problem));
}}
</script></body></html>"#,
        source = script_string(source),
        theme = mermaid_theme(colors),
    );
    page
}

/// How Graphviz is told to draw, and how its picture is then made
/// readable: lines and words take the theme's colors unless the graph
/// gives its own, and words on a shape the graph filled are dark or light
/// to suit the fill.
const GRAPHVIZ: &str = r#"function graphvizOptions(text, muted) {
  const font = 'Helvetica';
  return { format: 'svg',
    graphAttributes: { bgcolor: 'transparent', fontcolor: text, fontname: font },
    nodeAttributes: { color: muted, fontcolor: text, fontname: font },
    edgeAttributes: { color: muted, fontcolor: text, fontname: font } };
}
function readable(svg, text) {
  for (const node of svg.querySelectorAll('g.node')) {
    const shape = node.querySelector('polygon, ellipse, path, rect');
    const fill = shape && shape.getAttribute('fill');
    if (!fill || fill === 'none' || fill === 'transparent') continue;
    const probe = document.createElement('canvas').getContext('2d');
    probe.fillStyle = fill;
    const hex = probe.fillStyle;
    if (!/^#[0-9a-f]{6}$/i.test(hex)) continue;
    const [r, g, b] = [1, 3, 5].map(at => parseInt(hex.slice(at, at + 2), 16) / 255);
    const light = 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.55;
    for (const words of node.querySelectorAll('text')) {
      if ((words.getAttribute('fill') || '').toLowerCase() === text) {
        words.setAttribute('fill', light ? '#1b1b1b' : '#f5f5f5');
      }
    }
  }
}"#;

fn graphviz_page(source: &str, base: &str, colors: &PageColors) -> String {
    let mut page = head(base, colors, DIAGRAM_STYLE);
    let PageColors { text, muted, .. } = colors;
    let _ = write!(
        page,
        r#"<div id="diagram"></div>
<script src="/__nexus__/viz.js"></script>
<script>
const source = {source};
{SHOW_PROBLEM}
{GRAPHVIZ}
Viz.instance().then(viz => {{
  const result = viz.render(source, graphvizOptions('{text}', '{muted}'));
  if (result.status !== 'success') {{
    showProblem(result.errors.map(error => error.message).join('\n'));
    return;
  }}
  const diagram = document.getElementById('diagram');
  diagram.innerHTML = result.output;
  const svg = diagram.querySelector('svg');
  if (svg) readable(svg, '{text}');
}}).catch(problem => showProblem(String(problem && problem.message || problem)));
</script></body></html>"#,
        source = script_string(source),
    );
    page
}

/// The page that draws the diagrams written in Markdown, never shown.
/// Nexus asks it to draw one with `nexusDraw(id, kind, source, look)`,
/// where `look` holds the theme's colors; it answers with the picture as a
/// PNG twice its size, or with the problem. One is drawn at a time.
fn drawer_page() -> String {
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"></head><body>
<script src="/__nexus__/mermaid.js"></script>
<script src="/__nexus__/viz.js"></script>
<script>
{GRAPHVIZ}
const post = message => window.ipc.postMessage(JSON.stringify(message));
const viz = Viz.instance();
let line = Promise.resolve();
function nexusDraw(id, kind, source, look) {{
  line = line.then(() => draw(id, kind, source, look)).catch(() => {{}});
}}
async function draw(id, kind, source, look) {{
  try {{
    let svg;
    if (kind === 'mermaid') {{
      // Words drawn as SVG text rather than HTML, which a picture made
      // from SVG would leave out.
      mermaid.initialize({{ startOnLoad: false, securityLevel: 'strict', theme: 'base',
        suppressErrorRendering: true, htmlLabels: false, flowchart: {{ htmlLabels: false }},
        themeVariables: look.mermaid }});
      svg = (await mermaid.render('nexus-d' + id, source)).svg;
    }} else {{
      const result = (await viz).render(source, graphvizOptions(look.text, look.muted));
      if (result.status !== 'success') {{
        throw new Error(result.errors.map(error => error.message).join('\n'));
      }}
      svg = result.output;
    }}
    let picture = new DOMParser().parseFromString(svg, 'image/svg+xml').documentElement;
    if (picture.nodeName !== 'svg') {{
      // Not quite XML: read as a web page reads it.
      const holder = document.createElement('div');
      holder.innerHTML = svg;
      picture = holder.querySelector('svg');
    }}
    if (!picture) throw new Error('The diagram came out empty.');
    if (kind !== 'mermaid') readable(picture, look.text);
    const [width, height] = size(picture);
    picture.setAttribute('width', width);
    picture.setAttribute('height', height);
    picture.style.maxWidth = '';
    const text = new XMLSerializer().serializeToString(picture);
    try {{
      post({{ drawn: id, width, png: await painted(text, width, height) }});
    }} catch (_) {{
      // A picture that WebKit will not paint for reading back is sent as
      // it is.
      post({{ drawn: id, width, svg: text }});
    }}
  }} catch (problem) {{
    post({{ failed: id, message: String(problem && problem.message || problem) }});
  }} finally {{
    for (const left of document.querySelectorAll('body > [id^="dnexus-"], body > [id^="nexus-"]')) left.remove();
  }}
}}
// The size a picture is meant to be drawn at, in CSS pixels.
function size(svg) {{
  const box = (svg.getAttribute('viewBox') || '').split(/[\s,]+/).map(Number);
  const length = (name, fallback) => {{
    const value = svg.getAttribute(name) || '';
    const number = parseFloat(value);
    if (!(number > 0) || value.endsWith('%')) return fallback;
    return value.endsWith('pt') ? number * 4 / 3 : number;
  }};
  const width = length('width', box[2] > 0 ? box[2] : 300);
  const height = length('height', box[3] > 0 ? box[3] * width / box[2] : 150);
  return [Math.ceil(width), Math.ceil(height)];
}}
function painted(text, width, height) {{
  return new Promise((resolve, reject) => {{
    const image = new Image();
    image.onload = () => {{
      try {{
        // Twice as sharp, within what a canvas holds.
        const scale = Math.min(2, Math.sqrt(16e6 / (width * height)), 16000 / width, 16000 / height);
        const canvas = document.createElement('canvas');
        canvas.width = Math.max(1, Math.round(width * scale));
        canvas.height = Math.max(1, Math.round(height * scale));
        canvas.getContext('2d').drawImage(image, 0, 0, canvas.width, canvas.height);
        resolve(canvas.toDataURL('image/png').split(',')[1]);
      }} catch (problem) {{ reject(problem); }}
    }};
    image.onerror = () => reject(new Error('The picture could not be painted.'));
    image.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(text);
  }});
}}
post({{ ready: true }});
</script></body></html>"#
    )
}

/// Reads comma- (or tab-) separated values: quoted fields may hold the
/// separator, line breaks and doubled quotes. Stops after `max_rows`.
pub fn read_table(text: &str, tabs: bool, max_rows: usize) -> (Vec<Vec<String>>, bool) {
    let separator = if tabs { '\t' } else { ',' };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    let mut more = false;
    while let Some(character) = chars.next() {
        if quoted {
            match character {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                other => field.push(other),
            }
            continue;
        }
        match character {
            '"' if field.is_empty() => quoted = true,
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                if rows.len() == max_rows {
                    more = chars.peek().is_some();
                    break;
                }
            }
            other if other == separator => row.push(std::mem::take(&mut field)),
            other => field.push(other),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    (rows, more)
}

/// Whether a cell holds a number, to set it right-aligned.
fn numeric(cell: &str) -> bool {
    let cell = cell.trim();
    let cell = cell.strip_suffix('%').unwrap_or(cell);
    let cell = cell.strip_prefix(['$', '€', '£']).unwrap_or(cell);
    !cell.is_empty() && cell.replace(',', "").parse::<f64>().is_ok()
}

fn table_page(text: &str, tabs: bool, base: &str, colors: &PageColors) -> String {
    let (rows, more) = read_table(text, tabs, MAX_TABLE_ROWS + 1);
    let mut page = head(
        base,
        colors,
        r#"body { padding: 0; }
table { border-collapse: separate; border-spacing: 0; font-size: 12.5px; min-width: 100%; }
th, td { padding: 4px 10px; border-bottom: 1px solid var(--border); border-right: 1px solid var(--border);
  white-space: nowrap; max-width: 480px; overflow: hidden; text-overflow: ellipsis; text-align: left; }
thead th { position: sticky; top: 0; background: var(--panel); font-weight: 600; z-index: 1; }
td.number { text-align: right; font-variant-numeric: tabular-nums; }
th.line, td.line { color: var(--faint); text-align: right; font-variant-numeric: tabular-nums;
  position: sticky; left: 0; background: var(--panel); font-weight: normal; }
thead th.line { z-index: 2; }
tbody tr:hover td { background: var(--input); }
.note { padding: 10px 14px; color: var(--muted); }"#,
    );
    let Some((header, body)) = rows.split_first() else {
        page.push_str(r#"<div class="note">This table is empty.</div></body></html>"#);
        return page;
    };
    let body = &body[..body.len().min(MAX_TABLE_ROWS)];
    let columns = rows
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .min(MAX_TABLE_COLUMNS);
    // A column is numeric when every cell in it that has anything does.
    let numbers: Vec<bool> = (0..columns)
        .map(|column| {
            let mut cells = body
                .iter()
                .filter_map(|row| row.get(column))
                .filter(|cell| !cell.trim().is_empty())
                .peekable();
            cells.peek().is_some() && cells.all(|cell| numeric(cell))
        })
        .collect();
    page.push_str("<table><thead><tr><th class=\"line\"></th>");
    for column in 0..columns {
        let name = header.get(column).map(String::as_str).unwrap_or_default();
        let _ = write!(page, "<th>{}</th>", escape(name));
    }
    page.push_str("</tr></thead><tbody>");
    for (index, row) in body.iter().enumerate() {
        let _ = write!(page, "<tr><td class=\"line\">{}</td>", index + 1);
        for (column, number) in numbers.iter().enumerate() {
            let cell = row.get(column).map(String::as_str).unwrap_or_default();
            let class = if *number { " class=\"number\"" } else { "" };
            let _ = write!(
                page,
                "<td{class} title=\"{0}\">{0}</td>",
                escape(cell)
            );
        }
        page.push_str("</tr>");
    }
    page.push_str("</tbody></table>");
    if more {
        let _ = write!(
            page,
            r#"<div class="note">Showing the first {MAX_TABLE_ROWS} rows; the source has them all.</div>"#
        );
    }
    page.push_str("</body></html>");
    page
}

/// A notebook field that may be one string or a list of lines.
fn joined(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect(),
        _ => String::new(),
    }
}

/// Terminal color codes taken out of text, as in a traceback.
fn without_colors(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(character) = chars.next() {
        if character == '\u{1b}' {
            // Up to and including the letter that ends the code.
            for code in chars.by_ref() {
                if code.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(character);
        }
    }
    out
}

/// Code colored as the file viewer colors it.
fn highlighted(language: &str, code: &str) -> String {
    let mut out = String::with_capacity(code.len() * 2);
    let mut at = 0;
    for (range, color) in crate::file_view::highlight_code(language, code) {
        if range.start < at || !code.is_char_boundary(range.start) || !code.is_char_boundary(range.end) {
            continue;
        }
        out.push_str(&escape(&code[at..range.start]));
        let _ = write!(
            out,
            "<span style=\"color:{}\">{}</span>",
            hex(Rgba::from(color)),
            escape(&code[range.clone()])
        );
        at = range.end;
    }
    out.push_str(&escape(&code[at..]));
    out
}

/// Markdown as HTML, for a notebook's text cells.
fn markdown_html(source: &str) -> String {
    use pulldown_cmark::{html, Options, Parser};
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut out = String::new();
    html::push_html(&mut out, Parser::new_ext(source, options));
    out
}

/// What a cell printed or showed, best form first.
fn output_html(output: &serde_json::Value, out: &mut String) {
    let kind = output["output_type"].as_str().unwrap_or_default();
    match kind {
        "stream" => {
            let class = if output["name"] == "stderr" { "stream error" } else { "stream" };
            let _ = write!(
                out,
                "<pre class=\"{class}\">{}</pre>",
                escape(&without_colors(&joined(&output["text"])))
            );
        }
        "error" => {
            let trace = output["traceback"]
                .as_array()
                .map(|lines| {
                    lines
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .filter(|trace| !trace.is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "{}: {}",
                        output["ename"].as_str().unwrap_or("Error"),
                        output["evalue"].as_str().unwrap_or_default()
                    )
                });
            let _ = write!(
                out,
                "<pre class=\"stream error\">{}</pre>",
                escape(&without_colors(&trace))
            );
        }
        "execute_result" | "display_data" => {
            let data = &output["data"];
            let picture = |mime: &str| {
                data.get(mime).map(|value| {
                    let encoded: String = joined(value).split_whitespace().collect();
                    format!("<img class=\"figure\" src=\"data:{mime};base64,{encoded}\" alt=\"\">")
                })
            };
            let shown = data
                .get("text/html")
                .map(|html| format!("<div class=\"html\">{}</div>", joined(html)))
                .or_else(|| {
                    data.get("image/svg+xml")
                        .map(|svg| format!("<div class=\"figure\">{}</div>", joined(svg)))
                })
                .or_else(|| picture("image/png"))
                .or_else(|| picture("image/jpeg"))
                .or_else(|| picture("image/gif"))
                .or_else(|| {
                    data.get("text/markdown")
                        .map(|text| format!("<div class=\"prose\">{}</div>", markdown_html(&joined(text))))
                })
                .or_else(|| {
                    data.get("text/plain").map(|text| {
                        format!("<pre class=\"stream\">{}</pre>", escape(&without_colors(&joined(text))))
                    })
                });
            out.push_str(&shown.unwrap_or_default());
        }
        _ => {}
    }
}

fn notebook_page(text: &str, base: &str, colors: &PageColors) -> String {
    let mut page = head(
        base,
        colors,
        r#"main { max-width: 980px; margin: 0 auto; padding: 24px 28px 64px; }
.cell { margin: 0 0 14px; display: grid; grid-template-columns: 64px minmax(0, 1fr); column-gap: 8px; }
.prompt { color: var(--faint); font: 11.5px/1.9 Menlo, Consolas, monospace; text-align: right; }
.code { margin: 0; padding: 9px 12px; background: var(--input); border: 1px solid var(--border);
  border-radius: 6px; overflow-x: auto; font: 12.5px/1.5 Menlo, Consolas, monospace; }
.outputs { grid-column: 2; min-width: 0; }
.stream { margin: 6px 0 0; padding: 2px 12px; overflow-x: auto; font: 12px/1.5 Menlo, Consolas, monospace;
  white-space: pre-wrap; }
.stream.error { color: var(--red); }
.figure { display: block; max-width: 100%; margin: 8px 0; background: #fff; border-radius: 4px; }
div.figure svg { max-width: 100%; height: auto; }
.html { margin: 8px 0; overflow-x: auto; }
.html table { border-collapse: collapse; font-size: 12.5px; }
.html th, .html td { padding: 4px 10px; border: 1px solid var(--border); text-align: right; }
.html thead th { background: var(--panel); }
.prose { grid-column: 2; min-width: 0; }
.prose img { max-width: 100%; }
.prose pre { padding: 9px 12px; background: var(--input); border: 1px solid var(--border); border-radius: 6px;
  overflow-x: auto; font: 12.5px/1.5 Menlo, Consolas, monospace; }
.prose code { font: 12.5px Menlo, Consolas, monospace; }
.prose table { border-collapse: collapse; }
.prose th, .prose td { padding: 4px 10px; border: 1px solid var(--border); }
.prose h1, .prose h2 { border-bottom: 1px solid var(--border); padding-bottom: 4px; }
.raw { grid-column: 2; margin: 0; white-space: pre-wrap; color: var(--muted);
  font: 12.5px/1.5 Menlo, Consolas, monospace; }"#,
    );
    let notebook: serde_json::Value = match serde_json::from_str(text) {
        Ok(notebook) => notebook,
        Err(error) => {
            let _ = write!(
                page,
                "<div class=\"problem\"><b>This notebook could not be read.</b>\n{}</div></body></html>",
                escape(&error.to_string())
            );
            return page;
        }
    };
    let language = notebook["metadata"]["language_info"]["name"]
        .as_str()
        .or_else(|| notebook["metadata"]["kernelspec"]["language"].as_str())
        .unwrap_or("python")
        .to_string();
    page.push_str("<main>");
    for cell in notebook["cells"].as_array().into_iter().flatten() {
        let source = joined(&cell["source"]);
        match cell["cell_type"].as_str().unwrap_or_default() {
            "markdown" => {
                let mut html = markdown_html(&source);
                // Pictures pasted into the cell travel inside it.
                if let Some(attachments) = cell["attachments"].as_object() {
                    for (name, files) in attachments {
                        let Some((mime, data)) = files.as_object().and_then(|files| files.iter().next())
                        else {
                            continue;
                        };
                        let encoded: String = joined(data).split_whitespace().collect();
                        html = html.replace(
                            &format!("attachment:{}", escape(name)),
                            &format!("data:{mime};base64,{encoded}"),
                        );
                    }
                }
                let _ = write!(page, "<div class=\"cell\"><div></div><div class=\"prose\">{html}</div></div>");
            }
            "code" => {
                let count = cell["execution_count"]
                    .as_u64()
                    .map(|count| count.to_string())
                    .unwrap_or_else(|| " ".into());
                let _ = write!(
                    page,
                    "<div class=\"cell\"><div class=\"prompt\">[{count}]:</div><pre class=\"code\">{}</pre><div class=\"outputs\">",
                    highlighted(&language, source.trim_end())
                );
                for output in cell["outputs"].as_array().into_iter().flatten() {
                    output_html(output, &mut page);
                }
                page.push_str("</div></div>");
            }
            _ => {
                let _ = write!(
                    page,
                    "<div class=\"cell\"><div></div><pre class=\"raw\">{}</pre></div>",
                    escape(&source)
                );
            }
        }
    }
    page.push_str("</main></body></html>");
    page
}

/// What a web view is told to do before a page's own scripts run: say when
/// it is clicked, so the viewer takes the keyboard, and hand links that
/// lead to another file or out of Nexus to the viewer rather than
/// following them inside the view.
pub const PAGE_SCRIPT: &str = r#"(() => {
  const post = message => window.ipc && window.ipc.postMessage(JSON.stringify(message));
  addEventListener('mousedown', () => post({ focus: true }), true);
  addEventListener('click', event => {
    if (event.defaultPrevented || event.button !== 0) return;
    const link = event.target.closest && event.target.closest('a[href]');
    if (!link) return;
    const to = new URL(link.href, location.href);
    if (to.protocol === 'javascript:') return;
    const here = new URL(location.href);
    if (to.origin === here.origin && to.pathname === here.pathname && to.search === here.search) return;
    event.preventDefault();
    post({ open: to.href });
  });
})();"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nexus-rendered-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    fn colors() -> PageColors {
        PageColors {
            background: "#101010".into(),
            panel: "#181818".into(),
            raised: "#202020".into(),
            hover: "#282828".into(),
            input: "#0c0c0c".into(),
            border: "#303030".into(),
            border_strong: "#404040".into(),
            text: "#eeeeee".into(),
            muted: "#999999".into(),
            faint: "#666666".into(),
            accent: "#88aaff".into(),
            red: "#ff6666".into(),
            dark: true,
        }
    }

    fn body(reply: &Reply) -> String {
        String::from_utf8_lossy(&reply.body).into_owned()
    }

    #[test]
    fn kinds_come_from_the_extension() {
        assert_eq!(Kind::of(Path::new("a/index.HTML")), Some(Kind::Html));
        assert_eq!(Kind::of(Path::new("logo.svg")), Some(Kind::Svg));
        assert_eq!(Kind::of(Path::new("flow.mmd")), Some(Kind::Mermaid));
        assert_eq!(Kind::of(Path::new("deps.gv")), Some(Kind::Graphviz));
        assert_eq!(Kind::of(Path::new("data.tsv")), Some(Kind::Table { tabs: true }));
        assert_eq!(Kind::of(Path::new("Analysis.ipynb")), Some(Kind::Notebook));
        assert_eq!(Kind::of(Path::new("main.rs")), None);
        assert_eq!(Kind::of(Path::new("Makefile")), None);
        assert!(!Kind::Pdf.has_source());
        assert!(Kind::Svg.has_source());
    }

    #[test]
    fn a_page_gets_what_it_refers_to_from_its_site() {
        let dir = temp_dir("site");
        fs::create_dir_all(dir.join("site/public/css")).unwrap();
        fs::create_dir_all(dir.join("site/public/img")).unwrap();
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join("site/public/index.html"), "<meta charset=utf-8><p>hi").unwrap();
        fs::write(dir.join("site/public/css/app.css"), "p{}").unwrap();
        fs::write(dir.join("site/public/img/a b.png"), [0x89, b'P', b'N', b'G']).unwrap();
        fs::write(dir.join("docs/index.html"), "docs").unwrap();
        fs::write(dir.join(".env"), "SECRET=1").unwrap();
        let file = dir.join("site/public/index.html");
        let site = Site::new(&file, &dir, Kind::Html, colors());

        assert_eq!(site.start(), format!("{ORIGIN}/site/public/index.html"));
        // As the page's own address leads.
        let reply = site.respond("/site/public/css/app.css");
        assert_eq!((reply.status, reply.mime.as_str()), (200, "text/css; charset=utf-8"));
        // From the top, written for a server in the page's own folder.
        assert_eq!(site.respond("/css/app.css").status, 200);
        assert_eq!(site.respond("/img/a%20b.png").mime, "image/png");
        // A folder gives its index page.
        assert_eq!(body(&site.respond("/docs/")), "docs");
        // The page says its own character set.
        assert_eq!(site.respond("/site/public/index.html").mime, "text/html");
        // Nothing hidden, missing or outside.
        assert_eq!(site.respond("/.env").status, 404);
        assert_eq!(site.respond("/%2Eenv").status, 404);
        assert_eq!(site.respond("/../etc/passwd").status, 404);
        assert_eq!(site.respond("/nope.css").status, 404);

        let served: Vec<PathBuf> = site.served().into_iter().map(|(path, _)| path).collect();
        assert!(served.contains(&dir.join("site/public/css/app.css")));
        site.forget_served();
        assert!(site.served().is_empty());

        assert_eq!(
            site.file_at(&format!("{ORIGIN}/docs/index.html#top")),
            Some(dir.join("docs/index.html"))
        );
        assert_eq!(site.file_at("https://example.com/"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_site_is_not_followed() {
        let dir = temp_dir("escape");
        let outside = temp_dir("escape-outside");
        fs::write(outside.join("secret.txt"), "no").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), dir.join("secret.txt")).unwrap();
        fs::write(dir.join("page.html"), "").unwrap();
        let site = Site::new(&dir.join("page.html"), &dir, Kind::Html, colors());
        assert_eq!(site.respond("/secret.txt").status, 404);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_file_outside_the_workspace_is_its_own_site() {
        let dir = temp_dir("outside");
        fs::write(dir.join("report.html"), "").unwrap();
        let site = Site::new(&dir.join("report.html"), Path::new("/somewhere/else"), Kind::Html, colors());
        assert_eq!(site.start(), format!("{ORIGIN}/report.html"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn made_pages_lead_relative_addresses_from_the_file() {
        let dir = temp_dir("made");
        fs::create_dir_all(dir.join("art work")).unwrap();
        fs::write(dir.join("art work/logo.svg"), "<svg/>").unwrap();
        let site = Site::new(&dir.join("art work/logo.svg"), &dir, Kind::Svg, colors());
        assert_eq!(site.start(), format!("{ORIGIN}/__nexus__/view"));
        let page = body(&site.respond("/__nexus__/view"));
        assert!(page.contains(&format!("<base href=\"{ORIGIN}/art%20work/\">")));
        assert!(page.contains("src=\"logo.svg\""));
        assert!(site.themed());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagram_sources_cannot_close_their_script() {
        let page = mermaid_page("graph TD\nA-->B</script><script>alert(1)", "/", &colors());
        assert!(!page.contains("</script><script>alert"));
        assert!(page.contains("graph TD\\nA-->B<\\/script>"));
        let page = graphviz_page("digraph { a -> b }", "/", &colors());
        assert!(page.contains("\"digraph { a -> b }\""));
    }

    #[test]
    fn tables_read_quotes_breaks_and_tabs() {
        let (rows, more) = read_table("name,note\r\n\"Smith, J\",\"said \"\"hi\"\"\nthen left\"\nx,\n", false, 10);
        assert_eq!(
            rows,
            vec![
                vec!["name".to_string(), "note".to_string()],
                vec!["Smith, J".to_string(), "said \"hi\"\nthen left".to_string()],
                vec!["x".to_string(), String::new()],
            ]
        );
        assert!(!more);
        let (rows, more) = read_table("a\tb\n1\t2\n3\t4", true, 2);
        assert_eq!(rows.len(), 2);
        assert!(more);
        let page = table_page("item,price\npen,1.50\n<b>,\"2,000\"\n", false, "/", &colors());
        assert!(page.contains("<th>price</th>"));
        assert!(page.contains("<td class=\"number\" title=\"2,000\">2,000</td>"));
        assert!(page.contains("&lt;b&gt;"));
    }

    #[test]
    fn notebooks_show_text_code_and_what_it_made() {
        let notebook = serde_json::json!({
            "metadata": { "language_info": { "name": "python" } },
            "cells": [
                { "cell_type": "markdown", "source": ["# Sales\n", "![chart](attachment:c.png)"],
                  "attachments": { "c.png": { "image/png": "QUJD" } } },
                { "cell_type": "code", "execution_count": 3, "source": "print(1 < 2)",
                  "outputs": [
                    { "output_type": "stream", "name": "stdout", "text": ["True\n"] },
                    { "output_type": "display_data", "data": { "image/png": "iVBO\nRw0=", "text/plain": "<Figure>" } },
                    { "output_type": "error", "ename": "ValueError", "evalue": "bad",
                      "traceback": ["\u{1b}[0;31mValueError\u{1b}[0m: bad"] }
                  ] }
            ]
        });
        let page = notebook_page(&notebook.to_string(), "/", &colors());
        assert!(page.contains("<h1>Sales</h1>"));
        assert!(page.contains("src=\"data:image/png;base64,QUJD\""));
        assert!(page.contains("[3]:"));
        assert!(page.contains("<pre class=\"stream\">True\n</pre>"));
        assert!(page.contains("data:image/png;base64,iVBORw0="));
        assert!(!page.contains("&lt;Figure&gt;"));
        assert!(page.contains("<pre class=\"stream error\">ValueError: bad</pre>"));
        let broken = notebook_page("{ not json", "/", &colors());
        assert!(broken.contains("could not be read"));
    }

    #[test]
    fn colors_are_written_as_hex() {
        assert_eq!(hex(gpui::rgb(0x0e1014)), "#0e1014");
        assert_eq!(escape("<a href=\"x\">&'"), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
        assert_eq!(percent_encoded("a b#é.png"), "a%20b%23%C3%A9.png");
    }
}
