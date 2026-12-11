//! Color themes, fonts and metrics shared by every view.
//!
//! The active theme is process-wide: views read colors through the accessor
//! functions below on every render, so switching themes only needs a redraw.

use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{rgb, rgba, Hsla, Pixels, Rgba};

use crate::scale::px;

pub const UI_FONT: &str = ".SystemUIFont";
/// A monospaced font every copy of the system has.
pub const MONO_FONT: &str = if cfg!(windows) { "Consolas" } else { "Menlo" };

// Metrics follow the app's scale (see `crate::scale`), so they are read as
// views render rather than fixed.
pub fn ui_text_size() -> Pixels {
    px(12.5)
}

pub fn mono_text_size() -> Pixels {
    px(12.5)
}

/// The title bar grows with the scale but never gets shorter than the
/// system's window buttons, which keep their size and place.
pub fn titlebar_height() -> Pixels {
    px(36.).max(gpui::px(36.))
}

pub fn tab_height() -> Pixels {
    px(32.)
}

pub fn row_height() -> Pixels {
    px(24.)
}

/// How a theme colors source code: one of the bundled syntax themes, or its
/// own set of colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Syntax {
    OneHalfDark,
    TwoDark,
    CatppuccinMocha,
    GruvboxDark,
    Nord,
    Github,
    CatppuccinLatte,
    Dracula,
    SolarizedDark,
    SolarizedLight,
    Custom(&'static SyntaxColors),
}

/// Colors for the main kinds of token, as `0xRRGGBB`.
#[derive(Debug, PartialEq, Eq)]
pub struct SyntaxColors {
    pub comment: u32,
    pub string: u32,
    pub number: u32,
    /// `true`, `null`, and other built-in constants.
    pub constant: u32,
    pub keyword: u32,
    pub function: u32,
    /// Class and type names.
    pub type_name: u32,
    /// Markup tag names.
    pub tag: u32,
    /// Markup attribute names.
    pub attribute: u32,
    pub operator: u32,
}

/// The colors every Owlet theme gives code; only comments change with the
/// ground. Taken from the Owlet VS Code themes by Jon Quach
/// (github.com/ItsJonQ/owlet, MIT).
const fn owlet_syntax(comment: u32) -> SyntaxColors {
    SyntaxColors {
        comment,
        string: 0xecc48d,
        number: 0xf78c6c,
        constant: 0xff5874,
        keyword: 0xc792ea,
        function: 0x82aaff,
        type_name: 0xffcb8b,
        tag: 0x82aaff,
        attribute: 0x78ccf0,
        operator: 0x78ccf0,
    }
}

const OWLET_SYNTAX: SyntaxColors = owlet_syntax(0x697478);
const OWLET_PURPLE_SYNTAX: SyntaxColors = owlet_syntax(0x7f748a);
const OWLET_PALENIGHT_SYNTAX: SyntaxColors = owlet_syntax(0x7a7882);
const OWLET_OUTRUN_SYNTAX: SyntaxColors = owlet_syntax(0x6c647c);
const OWLET_DRACULA_SYNTAX: SyntaxColors = owlet_syntax(0x737e83);
const OWLET_NIGHT_OWL_SYNTAX: SyntaxColors = owlet_syntax(0x667da3);
const OWLET_SLATE_SYNTAX: SyntaxColors = owlet_syntax(0x697478);
const OWLET_CHARCOAL_SYNTAX: SyntaxColors = owlet_syntax(0x737373);
const OWLET_MONO_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x7e7e7e,
    string: 0xeeeeee,
    number: 0xeeeeee,
    constant: 0xeeeeee,
    keyword: 0xeeeeee,
    function: 0xeeeeee,
    type_name: 0xeeeeee,
    tag: 0xeeeeee,
    attribute: 0xeeeeee,
    operator: 0xeeeeee,
};
const OWLET_MATERIAL_SYNTAX: SyntaxColors = owlet_syntax(0x808c92);
const OWLET_OCEANIC_SYNTAX: SyntaxColors = owlet_syntax(0x677e99);
const OWLET_ONE_SYNTAX: SyntaxColors = owlet_syntax(0x737e83);
const OWLET_SOLARIZED_SYNTAX: SyntaxColors = SyntaxColors {
    function: 0x96beff,
    tag: 0x96beff,
    ..owlet_syntax(0x789cac)
};
const OWLET_MATCHA_SYNTAX: SyntaxColors = owlet_syntax(0x737d6f);
const OWLET_ESPRESSO_SYNTAX: SyntaxColors = owlet_syntax(0x7c746f);
const OWLET_MOCHA_SYNTAX: SyntaxColors = owlet_syntax(0x7c746f);

const GRAPHITE_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x6e6e6e,
    string: 0xb5d6a0,
    number: 0xf0b47c,
    constant: 0xf0b47c,
    keyword: 0xa9b4ff,
    function: 0x8fc7ff,
    type_name: 0xd4b8ff,
    tag: 0xa9b4ff,
    attribute: 0xd8c08a,
    operator: 0x9a9a9a,
};
const OBSIDIAN_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x6a6a6a,
    string: 0xc6f36b,
    number: 0xffb86b,
    constant: 0xff9e64,
    keyword: 0xff7ac6,
    function: 0x6cb6ff,
    type_name: 0xb69cff,
    tag: 0xff7ac6,
    attribute: 0xffd166,
    operator: 0xa3a3a3,
};
const SUMI_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x726c62,
    string: 0xa9c792,
    number: 0xd6a6d9,
    constant: 0xd6a6d9,
    keyword: 0xf08a5d,
    function: 0xe2c98f,
    type_name: 0x9dbde6,
    tag: 0xf08a5d,
    attribute: 0xe2c98f,
    operator: 0xa49e94,
};
const EMBER_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x7d705f,
    string: 0xb8c87e,
    number: 0xf2a66a,
    constant: 0xec8c5f,
    keyword: 0xf2b35b,
    function: 0x8fbcd8,
    type_name: 0xe2b3d3,
    tag: 0xec8c5f,
    attribute: 0xe6cf74,
    operator: 0xab9e8d,
};
const MOSS_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x69796d,
    string: 0xb9d68b,
    number: 0xe8b175,
    constant: 0xe7a06f,
    keyword: 0xe2c66e,
    function: 0x86d0b0,
    type_name: 0x9dc8e3,
    tag: 0xe7a06f,
    attribute: 0xd6c997,
    operator: 0x98a89b,
};
const TIDAL_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x5c7f80,
    string: 0xa3dba6,
    number: 0xf2b48a,
    constant: 0xf29b85,
    keyword: 0x7fb2f0,
    function: 0x62d0d6,
    type_name: 0xecd08a,
    tag: 0x7fb2f0,
    attribute: 0xb3dfd5,
    operator: 0x8eacac,
};
const PLUM_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x7d6b82,
    string: 0xb9dc9a,
    number: 0xf6b48a,
    constant: 0xf6b48a,
    keyword: 0xf2a0c4,
    function: 0xb5a6ff,
    type_name: 0xf0cf88,
    tag: 0xf2a0c4,
    attribute: 0xe6bfa0,
    operator: 0xc2b2c7,
};
const FOG_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x787e85,
    string: 0xabc7a2,
    number: 0xd9b592,
    constant: 0xd4a3a3,
    keyword: 0xb9aad1,
    function: 0xa3b8cc,
    type_name: 0xd6c79e,
    tag: 0xb9aad1,
    attribute: 0xa9c6c6,
    operator: 0x9da3aa,
};
const PAPER_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x948e82,
    string: 0x5b7f2c,
    number: 0xb5532e,
    constant: 0xb5532e,
    keyword: 0x8a3f8a,
    function: 0x2f5fa8,
    type_name: 0x8a6417,
    tag: 0xb5532e,
    attribute: 0x8a6417,
    operator: 0x6b665c,
};
const PORCELAIN_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x8a8a95,
    string: 0x23824a,
    number: 0xc4561d,
    constant: 0xc4561d,
    keyword: 0x8e44c0,
    function: 0x3b5bdb,
    type_name: 0xa05a00,
    tag: 0xc03a6b,
    attribute: 0xa05a00,
    operator: 0x60606b,
};
const NEWSPRINT_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x8a8a8a,
    string: 0x2e6b30,
    number: 0x9a6b00,
    constant: 0x9a6b00,
    keyword: 0xd22d2d,
    function: 0x111111,
    type_name: 0x2a5aa8,
    tag: 0xd22d2d,
    attribute: 0x575757,
    operator: 0x575757,
};
const DUNE_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x928370,
    string: 0x557a2a,
    number: 0xb8602a,
    constant: 0xb8442e,
    keyword: 0x8f4f7f,
    function: 0x1f7a7a,
    type_name: 0x9a6a10,
    tag: 0xb8442e,
    attribute: 0x9a6a10,
    operator: 0x6e6150,
};
const SAGE_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x839085,
    string: 0x5a7f22,
    number: 0xb8642c,
    constant: 0xb84a3e,
    keyword: 0x2f6e5a,
    function: 0x2f6396,
    type_name: 0x8a4f86,
    tag: 0xb84a3e,
    attribute: 0x9a7412,
    operator: 0x56645a,
};
const LILAC_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x8f88a0,
    string: 0x3c7f4a,
    number: 0xc45a2a,
    constant: 0xc43c5a,
    keyword: 0x7048c8,
    function: 0x3d5fc4,
    type_name: 0x9c6f00,
    tag: 0xc43c5a,
    attribute: 0x9c6f00,
    operator: 0x625a75,
};

const NIGHT_OWL_SYNTAX: SyntaxColors = SyntaxColors {
    comment: 0x637777,
    string: 0xecc48d,
    number: 0xf78c6c,
    constant: 0xff5874,
    keyword: 0xc792ea,
    function: 0x82aaff,
    type_name: 0xffcb8b,
    tag: 0xcaece6,
    attribute: 0xc5e478,
    operator: 0x7fdbca,
};

pub struct Theme {
    pub name: &'static str,
    bg_app: u32,
    bg_sidebar: u32,
    bg_hover: u32,
    bg_active: u32,
    bg_input: u32,
    border: u32,
    border_strong: u32,
    text: u32,
    text_muted: u32,
    text_faint: u32,
    accent: u32,
    green: u32,
    yellow: u32,
    red: u32,
    claude: u32,
    codex: u32,
    selection: u32,
    line_highlight: u32,
    /// `0xRRGGBBAA` tints for the file view's inline diff.
    diff_added: u32,
    diff_removed: u32,
    /// The 16 base ANSI colors used by terminals.
    ansi: [u32; 16],
    pub syntax: Syntax,
}

pub const THEMES: &[Theme] = &[
    Theme {
        name: "Nexus Dark",
        bg_app: 0x0e1014,
        bg_sidebar: 0x13161b,
        bg_hover: 0x1c2129,
        bg_active: 0x242b36,
        bg_input: 0x0b0d10,
        border: 0x232831,
        border_strong: 0x323946,
        text: 0xd5dae3,
        text_muted: 0x8992a1,
        text_faint: 0x5a6372,
        accent: 0x6ea8fe,
        green: 0x7bd88f,
        yellow: 0xe5c07b,
        red: 0xf2777a,
        claude: 0xe0906a,
        codex: 0x5ad1c2,
        selection: 0x2c4470,
        line_highlight: 0x1b2230,
        diff_added: 0x7bd88f24,
        diff_removed: 0xf2777a26,
        ansi: [
            0x1b1f27, 0xf2777a, 0x7bd88f, 0xe5c07b, 0x6ea8fe, 0xc79bf2, 0x5ad1c2, 0xc5cad3,
            0x5a6372, 0xff8f92, 0x98e6a8, 0xf2d399, 0x8fbcff, 0xd8b5ff, 0x7ce3d6, 0xf2f4f8,
        ],
        syntax: Syntax::OneHalfDark,
    },
    // The Owlet family: Owlet's code colors and purple on each of its
    // grounds. The chrome is the darker shade Owlet gives its idle tabs.
    Theme {
        name: "Owlet",
        bg_app: 0x1e222a,
        bg_sidebar: 0x191c23,
        bg_hover: 0x252a33,
        bg_active: 0x2d333f,
        bg_input: 0x14171d,
        border: 0x2d3138,
        border_strong: 0x42454c,
        text: 0xd6deeb,
        text_muted: 0x7d888d,
        text_faint: 0x555d61,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x2d333f,
        line_highlight: 0x252930,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x2d333f, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_SYNTAX),
    },
    Theme {
        name: "Owlet Purple",
        bg_app: 0x221e46,
        bg_sidebar: 0x1e1a3d,
        bg_hover: 0x272351,
        bg_active: 0x2e295f,
        bg_input: 0x1a1736,
        border: 0x312d52,
        border_strong: 0x454264,
        text: 0xd6deeb,
        text_muted: 0x897f93,
        text_faint: 0x696072,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x2e295f,
        line_highlight: 0x29254c,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x2e295f, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_PURPLE_SYNTAX),
    },
    Theme {
        name: "Owlet Palenight",
        bg_app: 0x292d3e,
        bg_sidebar: 0x242736,
        bg_hover: 0x2f3447,
        bg_active: 0x373d53,
        bg_input: 0x202330,
        border: 0x373b4b,
        border_strong: 0x4b4f5d,
        text: 0xd6deeb,
        text_muted: 0x94949f,
        text_faint: 0x65636b,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x373d53,
        line_highlight: 0x2f3344,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x373d53, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_PALENIGHT_SYNTAX),
    },
    Theme {
        name: "Owlet Outrun",
        bg_app: 0x0d0221,
        bg_sidebar: 0x080115,
        bg_hover: 0x130330,
        bg_active: 0x1a0443,
        bg_input: 0x04010b,
        border: 0x1d1330,
        border_strong: 0x342a45,
        text: 0xd6deeb,
        text_muted: 0x766d87,
        text_faint: 0x575164,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x24055b,
        line_highlight: 0x140a28,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x1a0443, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_OUTRUN_SYNTAX),
    },
    Theme {
        name: "Owlet Dracula",
        bg_app: 0x282a36,
        bg_sidebar: 0x23242f,
        bg_hover: 0x2f313f,
        bg_active: 0x373a4b,
        bg_input: 0x1e2029,
        border: 0x363843,
        border_strong: 0x4a4c56,
        text: 0xd6deeb,
        text_muted: 0x869196,
        text_faint: 0x5e686c,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x373a4b,
        line_highlight: 0x2e303c,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x373a4b, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_DRACULA_SYNTAX),
    },
    Theme {
        name: "Owlet Night Owl",
        bg_app: 0x011627,
        bg_sidebar: 0x010f1b,
        bg_hover: 0x011f37,
        bg_active: 0x022a4a,
        bg_input: 0x000911,
        border: 0x122635,
        border_strong: 0x2a3b4a,
        text: 0xd6deeb,
        text_muted: 0x7388ab,
        text_faint: 0x53688b,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x033863,
        line_highlight: 0x091d2d,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x022a4a, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_NIGHT_OWL_SYNTAX),
    },
    Theme {
        name: "Owlet Slate",
        bg_app: 0x141820,
        bg_sidebar: 0x0f1218,
        bg_hover: 0x1a1f2a,
        bg_active: 0x222836,
        bg_input: 0x0b0d12,
        border: 0x24272f,
        border_strong: 0x3a3d44,
        text: 0xd6deeb,
        text_muted: 0x737e83,
        text_faint: 0x555d61,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x222836,
        line_highlight: 0x1b1f27,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x222836, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_SLATE_SYNTAX),
    },
    Theme {
        name: "Owlet Charcoal",
        bg_app: 0x101010,
        bg_sidebar: 0x0a0a0a,
        bg_hover: 0x181818,
        bg_active: 0x222222,
        bg_input: 0x050505,
        border: 0x202020,
        border_strong: 0x363636,
        text: 0xd6deeb,
        text_muted: 0x7d7d7d,
        text_faint: 0x5d5d5d,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x2f2f2f,
        line_highlight: 0x171717,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x222222, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_CHARCOAL_SYNTAX),
    },
    Theme {
        name: "Owlet Mono",
        bg_app: 0x101010,
        bg_sidebar: 0x0a0a0a,
        bg_hover: 0x181818,
        bg_active: 0x222222,
        bg_input: 0x050505,
        border: 0x202020,
        border_strong: 0x363636,
        text: 0xeeeeee,
        text_muted: 0x888888,
        text_faint: 0x686868,
        accent: 0xbdbdbd,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x2f2f2f,
        line_highlight: 0x171717,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x222222, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_MONO_SYNTAX),
    },
    Theme {
        name: "Owlet Material",
        bg_app: 0x273237,
        bg_sidebar: 0x222b30,
        bg_hover: 0x2e3b40,
        bg_active: 0x36454c,
        bg_input: 0x1d262a,
        border: 0x354044,
        border_strong: 0x4a5357,
        text: 0xd6deeb,
        text_muted: 0x8f9a9f,
        text_faint: 0x6b767c,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x36454c,
        line_highlight: 0x2d383d,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x36454c, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_MATERIAL_SYNTAX),
    },
    Theme {
        name: "Owlet Oceanic",
        bg_app: 0x1b2b34,
        bg_sidebar: 0x17242c,
        bg_hover: 0x20343e,
        bg_active: 0x273e4b,
        bg_input: 0x131f25,
        border: 0x2a3942,
        border_strong: 0x3f4d54,
        text: 0xd6deeb,
        text_muted: 0x7d91a8,
        text_faint: 0x55687f,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x273e4b,
        line_highlight: 0x22313a,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x273e4b, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_OCEANIC_SYNTAX),
    },
    Theme {
        name: "Owlet One",
        bg_app: 0x282c34,
        bg_sidebar: 0x22262d,
        bg_hover: 0x2f343d,
        bg_active: 0x383d48,
        bg_input: 0x1e2127,
        border: 0x363a42,
        border_strong: 0x4a4e54,
        text: 0xd6deeb,
        text_muted: 0x8a959b,
        text_faint: 0x5e686c,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x383d48,
        line_highlight: 0x2e323a,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x383d48, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_ONE_SYNTAX),
    },
    Theme {
        name: "Owlet Solarized",
        bg_app: 0x0d2b35,
        bg_sidebar: 0x0a232b,
        bg_hover: 0x103542,
        bg_active: 0x144252,
        bg_input: 0x081c23,
        border: 0x1d3943,
        border_strong: 0x344d55,
        text: 0xd6deeb,
        text_muted: 0x85a5b4,
        text_faint: 0x5f879a,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x144252,
        line_highlight: 0x14313b,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x144252, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_SOLARIZED_SYNTAX),
    },
    Theme {
        name: "Owlet Matcha",
        bg_app: 0x191e1e,
        bg_sidebar: 0x131717,
        bg_hover: 0x202727,
        bg_active: 0x293131,
        bg_input: 0x0f1111,
        border: 0x282d2d,
        border_strong: 0x3e4242,
        text: 0xd6deeb,
        text_muted: 0x7d8879,
        text_faint: 0x5e665b,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x293131,
        line_highlight: 0x202525,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x293131, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_MATCHA_SYNTAX),
    },
    Theme {
        name: "Owlet Espresso",
        bg_app: 0x1d1813,
        bg_sidebar: 0x15120e,
        bg_hover: 0x272019,
        bg_active: 0x332a21,
        bg_input: 0x0f0d0a,
        border: 0x2c2723,
        border_strong: 0x413d39,
        text: 0xd6deeb,
        text_muted: 0x877e79,
        text_faint: 0x655f5b,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x42372b,
        line_highlight: 0x241f1a,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x332a21, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_ESPRESSO_SYNTAX),
    },
    Theme {
        name: "Owlet Mocha",
        bg_app: 0x2c251e,
        bg_sidebar: 0x241f19,
        bg_hover: 0x352d24,
        bg_active: 0x41372c,
        bg_input: 0x1e1a15,
        border: 0x3a342d,
        border_strong: 0x4e4842,
        text: 0xd6deeb,
        text_muted: 0x938c8a,
        text_faint: 0x655f5b,
        accent: 0x8662cf,
        green: 0xaddb7b,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x41372c,
        line_highlight: 0x322c25,
        diff_added: 0xaddb7b22,
        diff_removed: 0xef535028,
        ansi: [
            0x41372c, 0xef5350, 0x22da6e, 0xecc48d, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&OWLET_MOCHA_SYNTAX),
    },
    // Schemes of Nexus's own.
    Theme {
        name: "Graphite",
        bg_app: 0x171717,
        bg_sidebar: 0x111111,
        bg_hover: 0x1e1e1e,
        bg_active: 0x282828,
        bg_input: 0x0e0e0e,
        border: 0x242424,
        border_strong: 0x363636,
        text: 0xe6e6e6,
        text_muted: 0xa1a1a1,
        text_faint: 0x6b6b6b,
        accent: 0x9aa8ff,
        green: 0x8fd19e,
        yellow: 0xe8c872,
        red: 0xf08080,
        claude: 0xe8936a,
        codex: 0x6fd3c3,
        selection: 0x2f3550,
        line_highlight: 0x1f1f1f,
        diff_added: 0x8fd19e22,
        diff_removed: 0xf0808026,
        ansi: [
            0x262626, 0xf08080, 0x8fd19e, 0xe8c872, 0x9aa8ff, 0xd4a5f5, 0x6fd3c3, 0xc8c8c8,
            0x6b6b6b, 0xff9e9e, 0xa8e3b4, 0xf2d895, 0xb6c0ff, 0xe3c0ff, 0x8fe3d6, 0xf5f5f5,
        ],
        syntax: Syntax::Custom(&GRAPHITE_SYNTAX),
    },
    Theme {
        name: "Obsidian",
        bg_app: 0x000000,
        bg_sidebar: 0x0b0b0b,
        bg_hover: 0x161616,
        bg_active: 0x222222,
        bg_input: 0x0d0d0d,
        border: 0x1f1f1f,
        border_strong: 0x333333,
        text: 0xf2f2f2,
        text_muted: 0xa3a3a3,
        text_faint: 0x5e5e5e,
        accent: 0xc6f36b,
        green: 0x5ee08a,
        yellow: 0xffd166,
        red: 0xff6b6b,
        claude: 0xff9a5c,
        codex: 0x4fd8e8,
        selection: 0x2d3a16,
        line_highlight: 0x111111,
        diff_added: 0x5ee08a26,
        diff_removed: 0xff6b6b2e,
        ansi: [
            0x1f1f1f, 0xff6b6b, 0x5ee08a, 0xffd166, 0x6cb6ff, 0xff7ac6, 0x4fd8e8, 0xd0d0d0,
            0x5e5e5e, 0xff8f8f, 0x86f0a8, 0xffe08f, 0x94caff, 0xff9ed6, 0x7ee6f2, 0xffffff,
        ],
        syntax: Syntax::Custom(&OBSIDIAN_SYNTAX),
    },
    Theme {
        name: "Sumi",
        bg_app: 0x151413,
        bg_sidebar: 0x100f0e,
        bg_hover: 0x1d1c1a,
        bg_active: 0x272523,
        bg_input: 0x0d0c0b,
        border: 0x23211f,
        border_strong: 0x37342f,
        text: 0xe8e4dc,
        text_muted: 0xa49e94,
        text_faint: 0x6b665e,
        accent: 0xf47a4a,
        green: 0x9cc48a,
        yellow: 0xe2bf6e,
        red: 0xe5566d,
        claude: 0xe0a070,
        codex: 0x7cc0b4,
        selection: 0x3d2a22,
        line_highlight: 0x1c1b19,
        diff_added: 0x9cc48a24,
        diff_removed: 0xe5566d2a,
        ansi: [
            0x2a2826, 0xe5566d, 0x9cc48a, 0xe2bf6e, 0x7fa8d8, 0xc793c8, 0x7cc0b4, 0xcfc9be,
            0x6b665e, 0xf27a8c, 0xb5d6a5, 0xedd28f, 0x9dbde6, 0xd9ade0, 0x9dd3c8, 0xf5f1ea,
        ],
        syntax: Syntax::Custom(&SUMI_SYNTAX),
    },
    Theme {
        name: "Ember",
        bg_app: 0x1e1a16,
        bg_sidebar: 0x181512,
        bg_hover: 0x27221d,
        bg_active: 0x322b25,
        bg_input: 0x141210,
        border: 0x2c2621,
        border_strong: 0x443a32,
        text: 0xeee3d3,
        text_muted: 0xab9e8d,
        text_faint: 0x736757,
        accent: 0xf2b35b,
        green: 0xa9c77a,
        yellow: 0xe6cf74,
        red: 0xec7462,
        claude: 0xec8c5f,
        codex: 0x7fc8b5,
        selection: 0x4a3b2b,
        line_highlight: 0x25201b,
        diff_added: 0xa9c77a24,
        diff_removed: 0xec74622a,
        ansi: [
            0x2e2823, 0xec7462, 0xa9c77a, 0xe6cf74, 0x86aed0, 0xd49ac0, 0x7fc8b5, 0xd3c7b6,
            0x736757, 0xf58f7f, 0xbfd896, 0xf0dc93, 0xa3c4e0, 0xe2b3d3, 0x9dd8c9, 0xf7efe4,
        ],
        syntax: Syntax::Custom(&EMBER_SYNTAX),
    },
    Theme {
        name: "Moss",
        bg_app: 0x151b17,
        bg_sidebar: 0x111613,
        bg_hover: 0x1c241f,
        bg_active: 0x263129,
        bg_input: 0x0e1210,
        border: 0x212b25,
        border_strong: 0x33433a,
        text: 0xdde6dd,
        text_muted: 0x98a89b,
        text_faint: 0x627266,
        accent: 0x86d0b0,
        green: 0xa6d17f,
        yellow: 0xe2c66e,
        red: 0xe7806f,
        claude: 0xe7a06f,
        codex: 0x7cc4d6,
        selection: 0x2b4236,
        line_highlight: 0x1b221d,
        diff_added: 0xa6d17f22,
        diff_removed: 0xe7806f28,
        ansi: [
            0x26302a, 0xe7806f, 0xa6d17f, 0xe2c66e, 0x7fb4d6, 0xc9a3d2, 0x86d0b0, 0xc5d0c6,
            0x627266, 0xf29a8b, 0xbde19c, 0xedd78f, 0x9dc8e3, 0xdbbde2, 0xa3e0c6, 0xeef4ee,
        ],
        syntax: Syntax::Custom(&MOSS_SYNTAX),
    },
    Theme {
        name: "Tidal",
        bg_app: 0x0f1b1e,
        bg_sidebar: 0x0b1517,
        bg_hover: 0x152428,
        bg_active: 0x1d3035,
        bg_input: 0x091214,
        border: 0x17282c,
        border_strong: 0x284045,
        text: 0xd6e7e6,
        text_muted: 0x8eacac,
        text_faint: 0x557374,
        accent: 0x62d0d6,
        green: 0x8fd6a0,
        yellow: 0xecd08a,
        red: 0xf08a7e,
        claude: 0xf2a678,
        codex: 0x8ab8f0,
        selection: 0x1f4048,
        line_highlight: 0x142327,
        diff_added: 0x8fd6a024,
        diff_removed: 0xf08a7e2a,
        ansi: [
            0x1d3035, 0xf08a7e, 0x8fd6a0, 0xecd08a, 0x7fb2f0, 0xd0a2e8, 0x62d0d6, 0xb9cfcf,
            0x557374, 0xf7a59b, 0xa9e3b6, 0xf2dca6, 0x9cc5f5, 0xddbbf0, 0x8ee0e4, 0xeef7f7,
        ],
        syntax: Syntax::Custom(&TIDAL_SYNTAX),
    },
    Theme {
        name: "Plum",
        bg_app: 0x1d1621,
        bg_sidebar: 0x17111b,
        bg_hover: 0x261d2b,
        bg_active: 0x312636,
        bg_input: 0x140e17,
        border: 0x2a2130,
        border_strong: 0x433549,
        text: 0xece1ef,
        text_muted: 0xaa98af,
        text_faint: 0x715f76,
        accent: 0xf2a0c4,
        green: 0xa8d690,
        yellow: 0xf0cf88,
        red: 0xf47a6e,
        claude: 0xf2a675,
        codex: 0x8dd6cc,
        selection: 0x45304d,
        line_highlight: 0x241b29,
        diff_added: 0xa8d69022,
        diff_removed: 0xf47a6e2a,
        ansi: [
            0x2e2433, 0xf47a6e, 0xa8d690, 0xf0cf88, 0x9fb0f5, 0xf2a0c4, 0x8dd6cc, 0xd3c6d6,
            0x715f76, 0xf7978d, 0xbfe2ab, 0xf5dca6, 0xb9c6f8, 0xf7bdd7, 0xa9e2da, 0xf8f2f9,
        ],
        syntax: Syntax::Custom(&PLUM_SYNTAX),
    },
    Theme {
        name: "Fog",
        bg_app: 0x25282c,
        bg_sidebar: 0x212428,
        bg_hover: 0x2d3136,
        bg_active: 0x373c42,
        bg_input: 0x1e2124,
        border: 0x31353a,
        border_strong: 0x464c53,
        text: 0xd5d8dc,
        text_muted: 0x9da3aa,
        text_faint: 0x6e747b,
        accent: 0xa3b8cc,
        green: 0xa3c49b,
        yellow: 0xd9c38f,
        red: 0xd99393,
        claude: 0xd9a688,
        codex: 0x93c2ba,
        selection: 0x3e4a57,
        line_highlight: 0x2b2f33,
        diff_added: 0xa3c49b26,
        diff_removed: 0xd993932b,
        ansi: [
            0x373c42, 0xd99393, 0xa3c49b, 0xd9c38f, 0xa3b8cc, 0xc0aed6, 0x93c2ba, 0xc5c9ce,
            0x6e747b, 0xe6a8a8, 0xb8d4b0, 0xe6d3a8, 0xbacbdb, 0xd1c3e3, 0xabd2cb, 0xeceef0,
        ],
        syntax: Syntax::Custom(&FOG_SYNTAX),
    },
    // Well-known editor themes.
    Theme {
        name: "Tokyo Night",
        bg_app: 0x1a1b26,
        bg_sidebar: 0x16161e,
        bg_hover: 0x202330,
        bg_active: 0x2a2f45,
        bg_input: 0x13131a,
        border: 0x262a3d,
        border_strong: 0x3b4261,
        text: 0xc0caf5,
        text_muted: 0x9099c0,
        text_faint: 0x565f89,
        accent: 0x7aa2f7,
        green: 0x9ece6a,
        yellow: 0xe0af68,
        red: 0xf7768e,
        claude: 0xff9e64,
        codex: 0x73daca,
        selection: 0x33467c,
        line_highlight: 0x24283b,
        diff_added: 0x9ece6a24,
        diff_removed: 0xf7768e26,
        ansi: [
            0x32344a, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
            0x565f89, 0xff7a93, 0xb9f27c, 0xff9e64, 0x7da6ff, 0xc7a9ff, 0x0db9d7, 0xc0caf5,
        ],
        syntax: Syntax::TwoDark,
    },
    Theme {
        name: "Catppuccin Mocha",
        bg_app: 0x1e1e2e,
        bg_sidebar: 0x181825,
        bg_hover: 0x262637,
        bg_active: 0x313244,
        bg_input: 0x11111b,
        border: 0x2b2b3c,
        border_strong: 0x45475a,
        text: 0xcdd6f4,
        text_muted: 0xa6adc8,
        text_faint: 0x6c7086,
        accent: 0x89b4fa,
        green: 0xa6e3a1,
        yellow: 0xf9e2af,
        red: 0xf38ba8,
        claude: 0xfab387,
        codex: 0x94e2d5,
        selection: 0x414668,
        line_highlight: 0x2a2b3c,
        diff_added: 0xa6e3a124,
        diff_removed: 0xf38ba826,
        ansi: [
            0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
            0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xcdd6f4,
        ],
        syntax: Syntax::CatppuccinMocha,
    },
    Theme {
        name: "Gruvbox Dark",
        bg_app: 0x282828,
        bg_sidebar: 0x1d2021,
        bg_hover: 0x32302f,
        bg_active: 0x3c3836,
        bg_input: 0x1b1d1e,
        border: 0x3c3836,
        border_strong: 0x504945,
        text: 0xebdbb2,
        text_muted: 0xa89984,
        text_faint: 0x7c6f64,
        accent: 0x83a598,
        green: 0xb8bb26,
        yellow: 0xfabd2f,
        red: 0xfb4934,
        claude: 0xfe8019,
        codex: 0x8ec07c,
        selection: 0x504945,
        line_highlight: 0x32302f,
        diff_added: 0xb8bb2626,
        diff_removed: 0xfb493426,
        ansi: [
            0x3c3836, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
            0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
        ],
        syntax: Syntax::GruvboxDark,
    },
    Theme {
        name: "Nord",
        bg_app: 0x2e3440,
        bg_sidebar: 0x292e39,
        bg_hover: 0x353c4a,
        bg_active: 0x434c5e,
        bg_input: 0x262b35,
        border: 0x3b4252,
        border_strong: 0x4c566a,
        text: 0xd8dee9,
        text_muted: 0xa3adbf,
        text_faint: 0x6d7890,
        accent: 0x88c0d0,
        green: 0xa3be8c,
        yellow: 0xebcb8b,
        red: 0xbf616a,
        claude: 0xd08770,
        codex: 0x8fbcbb,
        selection: 0x4c566a,
        line_highlight: 0x38404f,
        diff_added: 0xa3be8c2b,
        diff_removed: 0xbf616a33,
        ansi: [
            0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
            0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
        ],
        syntax: Syntax::Nord,
    },
    Theme {
        name: "Night Owl",
        bg_app: 0x011627,
        bg_sidebar: 0x010e1a,
        bg_hover: 0x0b2942,
        bg_active: 0x13344f,
        bg_input: 0x0b253a,
        border: 0x122d42,
        border_strong: 0x1d3b53,
        text: 0xd6deeb,
        text_muted: 0x89a4bb,
        text_faint: 0x4b6479,
        accent: 0x82aaff,
        green: 0xaddb67,
        yellow: 0xecc48d,
        red: 0xef5350,
        claude: 0xf78c6c,
        codex: 0x7fdbca,
        selection: 0x1d3b53,
        line_highlight: 0x0a2133,
        diff_added: 0xaddb6722,
        diff_removed: 0xef535026,
        ansi: [
            0x1d3b53, 0xef5350, 0x22da6e, 0xc5e478, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
        syntax: Syntax::Custom(&NIGHT_OWL_SYNTAX),
    },
    Theme {
        name: "Dracula",
        bg_app: 0x282a36,
        bg_sidebar: 0x21222c,
        bg_hover: 0x313442,
        bg_active: 0x44475a,
        bg_input: 0x1e1f29,
        border: 0x343746,
        border_strong: 0x565a73,
        text: 0xf8f8f2,
        text_muted: 0xa3a8c3,
        text_faint: 0x6272a4,
        accent: 0xbd93f9,
        green: 0x50fa7b,
        yellow: 0xf1fa8c,
        red: 0xff5555,
        claude: 0xffb86c,
        codex: 0x8be9fd,
        selection: 0x44475a,
        line_highlight: 0x2f313d,
        diff_added: 0x50fa7b20,
        diff_removed: 0xff555526,
        ansi: [
            0x44475a, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
            0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
        ],
        syntax: Syntax::Dracula,
    },
    Theme {
        name: "One Dark",
        bg_app: 0x282c34,
        bg_sidebar: 0x21252b,
        bg_hover: 0x2c313a,
        bg_active: 0x3a3f4b,
        bg_input: 0x1d1f23,
        border: 0x343841,
        border_strong: 0x4b5263,
        text: 0xabb2bf,
        text_muted: 0x8b93a1,
        text_faint: 0x5c6370,
        accent: 0x61afef,
        green: 0x98c379,
        yellow: 0xe5c07b,
        red: 0xe06c75,
        claude: 0xd19a66,
        codex: 0x56b6c2,
        selection: 0x3e4451,
        line_highlight: 0x2c313c,
        diff_added: 0x98c37924,
        diff_removed: 0xe06c7526,
        ansi: [
            0x3f4451, 0xe06c75, 0x98c379, 0xd19a66, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf,
            0x5c6370, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xffffff,
        ],
        syntax: Syntax::TwoDark,
    },
    Theme {
        name: "Solarized Dark",
        bg_app: 0x002b36,
        bg_sidebar: 0x00212b,
        bg_hover: 0x04313c,
        bg_active: 0x073642,
        bg_input: 0x001f27,
        border: 0x0a3d4a,
        border_strong: 0x1c5361,
        text: 0x93a1a1,
        text_muted: 0x7c8f93,
        text_faint: 0x586e75,
        accent: 0x268bd2,
        green: 0x859900,
        yellow: 0xb58900,
        red: 0xdc322f,
        claude: 0xcb4b16,
        codex: 0x2aa198,
        selection: 0x083a46,
        line_highlight: 0x04313c,
        diff_added: 0x85990030,
        diff_removed: 0xdc322f30,
        ansi: [
            0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
            0x586e75, 0xcb4b16, 0x859900, 0xb58900, 0x268bd2, 0x6c71c4, 0x2aa198, 0xfdf6e3,
        ],
        syntax: Syntax::SolarizedDark,
    },
    // Light themes.
    Theme {
        name: "Paper",
        bg_app: 0xfaf8f3,
        bg_sidebar: 0xf2efe7,
        bg_hover: 0xebe7dd,
        bg_active: 0xe2ddd0,
        bg_input: 0xfffdf8,
        border: 0xe3ded2,
        border_strong: 0xc9c2b2,
        text: 0x2b2a27,
        text_muted: 0x6b665c,
        text_faint: 0x9c968a,
        accent: 0xb5532e,
        green: 0x4f8a3a,
        yellow: 0xa87b12,
        red: 0xc23b3b,
        claude: 0xc97a2b,
        codex: 0x1f8178,
        selection: 0xf0d9c4,
        line_highlight: 0xf3efe6,
        diff_added: 0x4f8a3a2a,
        diff_removed: 0xc23b3b22,
        ansi: [
            0x2b2a27, 0xc23b3b, 0x4f8a3a, 0xa87b12, 0x2f5fa8, 0x9a4a8f, 0x1f8178, 0x8a8478,
            0x6b665c, 0xd04d4d, 0x5f9e48, 0xb88a1e, 0x3f72c0, 0xb05ca5, 0x2a968c, 0xb5ae9f,
        ],
        syntax: Syntax::Custom(&PAPER_SYNTAX),
    },
    Theme {
        name: "Porcelain",
        bg_app: 0xfbfbfc,
        bg_sidebar: 0xf4f4f6,
        bg_hover: 0xececef,
        bg_active: 0xe3e3e8,
        bg_input: 0xffffff,
        border: 0xe4e4e8,
        border_strong: 0xc8c8d0,
        text: 0x1d1d22,
        text_muted: 0x60606b,
        text_faint: 0x9696a0,
        accent: 0x3b5bdb,
        green: 0x2f8f4e,
        yellow: 0xa57500,
        red: 0xd03a3a,
        claude: 0xc4561d,
        codex: 0x0f8a80,
        selection: 0xd4dcfa,
        line_highlight: 0xf1f3fa,
        diff_added: 0x2f8f4e26,
        diff_removed: 0xd03a3a22,
        ansi: [
            0x1d1d22, 0xd03a3a, 0x2f8f4e, 0xa57500, 0x3b5bdb, 0x8e44c0, 0x0f8a80, 0x7a7a85,
            0x60606b, 0xe04848, 0x38a35b, 0xb88500, 0x4c6ef5, 0xa45cd6, 0x16a094, 0xa8a8b2,
        ],
        syntax: Syntax::Custom(&PORCELAIN_SYNTAX),
    },
    Theme {
        name: "Newsprint",
        bg_app: 0xf6f6f4,
        bg_sidebar: 0xececea,
        bg_hover: 0xe4e4e1,
        bg_active: 0xd9d9d5,
        bg_input: 0xfbfbfa,
        border: 0xdcdcd8,
        border_strong: 0xbdbdb8,
        text: 0x111111,
        text_muted: 0x575757,
        text_faint: 0x8f8f8f,
        accent: 0xd22d2d,
        green: 0x2e7d32,
        yellow: 0x9a6b00,
        red: 0xa61b1b,
        claude: 0xc0501a,
        codex: 0x1d7a72,
        selection: 0xf2d4d0,
        line_highlight: 0xeeeeeb,
        diff_added: 0x2e7d3226,
        diff_removed: 0xa61b1b22,
        ansi: [
            0x111111, 0xa61b1b, 0x2e7d32, 0x9a6b00, 0x2a5aa8, 0x8a3a8a, 0x1d7a72, 0x6f6f6f,
            0x575757, 0xc62828, 0x388e3c, 0xb07d00, 0x3a6fc4, 0xa04aa0, 0x24948a, 0xa8a8a8,
        ],
        syntax: Syntax::Custom(&NEWSPRINT_SYNTAX),
    },
    Theme {
        name: "Dune",
        bg_app: 0xf3ecdf,
        bg_sidebar: 0xebe2d2,
        bg_hover: 0xe3d9c6,
        bg_active: 0xd9cdb7,
        bg_input: 0xf8f3ea,
        border: 0xddd2bf,
        border_strong: 0xc2b49b,
        text: 0x3a3226,
        text_muted: 0x6e6150,
        text_faint: 0x9a8b75,
        accent: 0x1f7a7a,
        green: 0x557a2a,
        yellow: 0x9a6a10,
        red: 0xb8442e,
        claude: 0xb8602a,
        codex: 0x2d7f60,
        selection: 0xcbded6,
        line_highlight: 0xece4d4,
        diff_added: 0x557a2a2a,
        diff_removed: 0xb8442e24,
        ansi: [
            0x3a3226, 0xb8442e, 0x557a2a, 0x9a6a10, 0x2f6596, 0x8f4f7f, 0x1f7a7a, 0x8a7c66,
            0x6e6150, 0xcc5a42, 0x688f36, 0xb07e1a, 0x4079ad, 0xa66394, 0x2a9090, 0xb3a58c,
        ],
        syntax: Syntax::Custom(&DUNE_SYNTAX),
    },
    Theme {
        name: "Sage",
        bg_app: 0xf4f6f2,
        bg_sidebar: 0xeaeee7,
        bg_hover: 0xe1e7dd,
        bg_active: 0xd6ddd1,
        bg_input: 0xfafbf8,
        border: 0xdae0d5,
        border_strong: 0xb9c3b2,
        text: 0x1f2a22,
        text_muted: 0x56645a,
        text_faint: 0x8a978d,
        accent: 0x2f6e5a,
        green: 0x5a8f2a,
        yellow: 0x9a7412,
        red: 0xb84a3e,
        claude: 0xb8642c,
        codex: 0x23778a,
        selection: 0xcde0d4,
        line_highlight: 0xebf0e8,
        diff_added: 0x5a8f2a2a,
        diff_removed: 0xb84a3e24,
        ansi: [
            0x1f2a22, 0xb84a3e, 0x5a8f2a, 0x9a7412, 0x2f6396, 0x8a4f86, 0x23778a, 0x7b887e,
            0x56645a, 0xcc5e50, 0x6ca236, 0xb0881c, 0x3f77ad, 0x9f62a0, 0x2b8ea2, 0xa9b5ab,
        ],
        syntax: Syntax::Custom(&SAGE_SYNTAX),
    },
    Theme {
        name: "Lilac",
        bg_app: 0xf7f5fb,
        bg_sidebar: 0xefecf6,
        bg_hover: 0xe7e3f1,
        bg_active: 0xdcd6ea,
        bg_input: 0xfcfbfe,
        border: 0xe0dbec,
        border_strong: 0xc3bbd6,
        text: 0x2a2438,
        text_muted: 0x625a75,
        text_faint: 0x958ea6,
        accent: 0x7048c8,
        green: 0x3c8a4a,
        yellow: 0x9c6f00,
        red: 0xc43c5a,
        claude: 0xc45a2a,
        codex: 0x12827a,
        selection: 0xddd2f6,
        line_highlight: 0xf0ecf8,
        diff_added: 0x3c8a4a26,
        diff_removed: 0xc43c5a22,
        ansi: [
            0x2a2438, 0xc43c5a, 0x3c8a4a, 0x9c6f00, 0x3d5fc4, 0x7048c8, 0x12827a, 0x857d96,
            0x625a75, 0xd6506e, 0x4c9e5a, 0xb08200, 0x5073d6, 0x8460d8, 0x1a978e, 0xb2abc2,
        ],
        syntax: Syntax::Custom(&LILAC_SYNTAX),
    },
    Theme {
        name: "GitHub Light",
        bg_app: 0xffffff,
        bg_sidebar: 0xf6f8fa,
        bg_hover: 0xeaeef2,
        bg_active: 0xdce3ea,
        bg_input: 0xffffff,
        border: 0xd8dee4,
        border_strong: 0xafb8c1,
        text: 0x1f2328,
        text_muted: 0x59636e,
        text_faint: 0x8c959f,
        accent: 0x0969da,
        green: 0x1a7f37,
        yellow: 0x9a6700,
        red: 0xcf222e,
        claude: 0xbc4c00,
        codex: 0x0e8a7b,
        selection: 0xb6d6fd,
        line_highlight: 0xeaf2ff,
        diff_added: 0x2da44e2e,
        diff_removed: 0xcf222e26,
        ansi: [
            0x24292f, 0xcf222e, 0x116329, 0x9a6700, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781,
            0x57606a, 0xa40e26, 0x1a7f37, 0x7d4e00, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
        ],
        syntax: Syntax::Github,
    },
    Theme {
        name: "Catppuccin Latte",
        bg_app: 0xeff1f5,
        bg_sidebar: 0xe6e9ef,
        bg_hover: 0xdce0e8,
        bg_active: 0xccd0da,
        bg_input: 0xf7f8fb,
        border: 0xd3d7e0,
        border_strong: 0xacb0be,
        text: 0x4c4f69,
        text_muted: 0x6c6f85,
        text_faint: 0x9ca0b0,
        accent: 0x1e66f5,
        green: 0x40a02b,
        yellow: 0xdf8e1d,
        red: 0xd20f39,
        claude: 0xfe640b,
        codex: 0x179299,
        selection: 0xbcc8ee,
        line_highlight: 0xe2e7f3,
        diff_added: 0x40a02b2e,
        diff_removed: 0xd20f3926,
        ansi: [
            0x5c5f77, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xacb0be,
            0x6c6f85, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xbcc0cc,
        ],
        syntax: Syntax::CatppuccinLatte,
    },
    Theme {
        name: "Solarized Light",
        bg_app: 0xfdf6e3,
        bg_sidebar: 0xeee8d5,
        bg_hover: 0xe8e1cd,
        bg_active: 0xe4ddc8,
        bg_input: 0xfffbee,
        border: 0xddd6c1,
        border_strong: 0xb8b8a6,
        text: 0x4a6068,
        text_muted: 0x657b83,
        text_faint: 0x93a1a1,
        accent: 0x268bd2,
        green: 0x859900,
        yellow: 0xb58900,
        red: 0xdc322f,
        claude: 0xcb4b16,
        codex: 0x2aa198,
        selection: 0xd5e2e2,
        line_highlight: 0xf3ecd8,
        diff_added: 0x85990033,
        diff_removed: 0xdc322f26,
        ansi: [
            0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0x93a1a1,
            0x586e75, 0xcb4b16, 0x859900, 0xb58900, 0x268bd2, 0x6c71c4, 0x2aa198, 0x657b83,
        ],
        syntax: Syntax::SolarizedLight,
    },
];

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

pub fn active() -> &'static Theme {
    &THEMES[active_index()]
}

pub fn active_index() -> usize {
    ACTIVE.load(Ordering::Relaxed).min(THEMES.len() - 1)
}

/// Switches the theme. Callers redraw their windows afterwards.
pub fn set_active(index: usize) {
    ACTIVE.store(index.min(THEMES.len() - 1), Ordering::Relaxed);
}

/// Switches to the theme with this name, if there is one.
pub fn set_active_by_name(name: &str) -> bool {
    match THEMES.iter().position(|theme| theme.name == name) {
        Some(index) => {
            set_active(index);
            true
        }
        None => false,
    }
}

macro_rules! colors {
    ($($name:ident;)*) => {
        $(pub fn $name() -> Rgba { rgb(active().$name) })*
    };
}

colors! {
    bg_app;
    bg_sidebar;
    bg_hover;
    bg_active;
    bg_input;
    border;
    border_strong;
    text;
    text_muted;
    text_faint;
    accent;
    green;
    yellow;
    red;
    claude;
    codex;
    selection;
    line_highlight;
}

pub fn bg_titlebar() -> Rgba {
    bg_sidebar()
}

pub fn bg_tabbar() -> Rgba {
    bg_sidebar()
}

/// Row tints for the file view's inline diff.
pub fn diff_added_bg() -> Rgba {
    rgba(active().diff_added)
}

pub fn diff_removed_bg() -> Rgba {
    rgba(active().diff_removed)
}

pub fn hsla(color: Rgba) -> Hsla {
    color.into()
}

/// One of the 16 base ANSI colors, as `0xRRGGBB`.
pub fn ansi(index: usize) -> u32 {
    active().ansi[index % 16]
}

pub fn term_fg() -> u32 {
    active().text
}

pub fn term_bg() -> u32 {
    active().bg_app
}

pub fn term_cursor() -> u32 {
    active().text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_names_are_unique() {
        for (index, theme) in THEMES.iter().enumerate() {
            assert_eq!(
                THEMES.iter().position(|other| other.name == theme.name),
                Some(index),
                "duplicate theme name {}",
                theme.name
            );
        }
    }

    /// Text must stay readable on every surface it is drawn on.
    #[test]
    fn text_contrasts_with_backgrounds() {
        fn luminance(hex: u32) -> f32 {
            let channel = |shift: u32| {
                let value = ((hex >> shift) & 0xff) as f32 / 255.;
                if value <= 0.03928 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        }
        fn contrast(a: u32, b: u32) -> f32 {
            let (la, lb) = (luminance(a), luminance(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        }
        for theme in THEMES {
            for background in [theme.bg_app, theme.bg_sidebar, theme.bg_active] {
                assert!(
                    contrast(theme.text, background) >= 4.5,
                    "{}: text on {background:06x}",
                    theme.name
                );
                assert!(
                    contrast(theme.text_muted, background) >= 3.,
                    "{}: muted text on {background:06x}",
                    theme.name
                );
            }
            assert!(
                contrast(theme.text, theme.selection) >= 4.5,
                "{}: text on selection",
                theme.name
            );
        }
    }
}
