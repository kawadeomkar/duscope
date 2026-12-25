// The colour values of the built-in packs come from these colour schemes
// (VENDOR.md has a row for each):
//
// - Catppuccin Mocha: catppuccin/catppuccin. Copyright (c) 2021 Catppuccin.
//   MIT.
// - Tokyo Night: enkia/tokyo-night-vscode-theme. Copyright (c) 2018-present
//   Enkia. MIT. Four values, #3b4261, #565f89, #737aa2 and #ff007c, are from
//   its Neovim port folke/tokyonight.nvim. Copyright (c) 2021 Folke
//   Lemaitre. Licensed under the Apache License, Version 2.0, whose text is
//   LICENSE-APACHE at the root of this repository and crate.
// - Dracula: dracula/dracula-theme. Copyright (c) 2023 Dracula Theme. MIT.
// - Gruvbox Dark: morhetz/gruvbox. Copyright (c) 2018 Pavel Pertsev. MIT.
// - The light pack's base, text, secondary, primary and error colours:
//   Gioni06/terminal.css. Copyright (c) 2019 Jonas D. MIT.
//
// The MIT licence of each, under its copyright line above:
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

//! The colour packs: Catppuccin Mocha (the default), Tokyo Night, Dracula,
//! Gruvbox Dark and a light pack from terminal.css, each thirteen role
//! colours, the seven class colours, a ten-colour cycle (`--color-by
//! folder` and `level`) and a five-step age ramp (`--color-by age`); the
//! `terminal-native` fallback in the 16 ANSI colours; and `no-color`, which
//! paints with `░▒▓█` shades. A user's TOML theme file (`docs/rules.md`)
//! makes an eighth.
//!
//! The roles drawn as borders or fills (`link`, `overlay1`, `surface1`,
//! `surface2`, `accent`) never share a colour with a class, so a tile and a
//! border never look alike ([`Pack::clashes`]); and no tile is filled like
//! the viewer's cursor (`accent`) or the borders of its path (`link`),
//! whatever colours it: no class, `cycle` or `age` colour, nor the tint
//! every second sibling takes of it, is either ([`Pack::cursor_clashes`]).
//! Both compare the colours as `#rrggbb` and as the 256-colour index each
//! is drawn with when `COLORTERM` does not promise 24-bit colour.

use std::collections::BTreeMap;

use duscope_core::rules::Class;
use serde::Deserialize;

use crate::TreemapError;
use crate::cells::Color;
use crate::paint::TINT;

/// The roles every part of the UI draws with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Roles {
    /// The screen background, pane bodies, title-tag background.
    pub base: Color,
    /// Window chrome.
    pub mantle: Color,
    /// Text on accent badges and on light tiles; gutter strips.
    pub crust: Color,
    /// Deep folder borders.
    pub surface1: Color,
    /// Depth-2 folder borders, bar tracks.
    pub surface2: Color,
    /// Depth-1 folder borders, muted labels.
    pub overlay1: Color,
    /// Secondary text, percentages.
    pub subtext: Color,
    /// Primary text.
    pub text: Color,
    /// Badges and key letters.
    pub accent: Color,
    /// Pane titles and the map's border.
    pub title: Color,
    /// The selection's ancestor folders.
    pub link: Color,
    /// Warnings.
    pub red: Color,
    /// Success.
    pub green: Color,
}

/// A colour pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pack {
    /// Its name (`mocha`, …, or the theme file's path).
    pub name: String,
    /// Whether it is meant for a dark background.
    pub dark: bool,
    /// The role colours.
    pub roles: Roles,
    /// The class colours, in [`Class::ALL`] order.
    pub classes: [Color; 7],
    /// Ten colours for `--color-by folder` and `level`.
    pub cycle: [Color; 10],
    /// Five colours for `--color-by age`, newest to oldest.
    pub age: [Color; 5],
    /// `no-color`: tiles are `░▒▓█` shades by depth, not fills.
    pub shades: bool,
}

/// The built-in packs' names, the default first.
pub const NAMES: [&str; 7] = [
    "mocha",
    "tokyo-night",
    "dracula",
    "gruvbox",
    "light",
    "terminal-native",
    "no-color",
];

fn rgb(hex: &str) -> Color {
    Color::hex(hex).unwrap_or(Color::Reset)
}

fn rgbs<const N: usize>(hexes: [&str; N]) -> [Color; N] {
    hexes.map(rgb)
}

#[allow(clippy::too_many_arguments)]
fn roles(
    base: &str,
    mantle: &str,
    crust: &str,
    surface1: &str,
    surface2: &str,
    overlay1: &str,
    subtext: &str,
    text: &str,
    accent: &str,
    title: &str,
    link: &str,
    red: &str,
    green: &str,
) -> Roles {
    Roles {
        base: rgb(base),
        mantle: rgb(mantle),
        crust: rgb(crust),
        surface1: rgb(surface1),
        surface2: rgb(surface2),
        overlay1: rgb(overlay1),
        subtext: rgb(subtext),
        text: rgb(text),
        accent: rgb(accent),
        title: rgb(title),
        link: rgb(link),
        red: rgb(red),
        green: rgb(green),
    }
}

impl Pack {
    /// Catppuccin Mocha, the default pack.
    #[must_use]
    pub fn mocha() -> Pack {
        Pack {
            name: "mocha".to_owned(),
            dark: true,
            roles: roles(
                "#1e1e2e", "#181825", "#11111b", "#45475a", "#585b70", "#7f849c", "#a6adc8",
                "#cdd6f4", "#f9e2af", "#b4befe", "#74c7ec", "#f38ba8", "#a6e3a1",
            ),
            classes: rgbs([
                "#89b4fa", "#f5c2e7", "#fab387", "#94e2d5", "#cba6f7", "#a6e3a1", "#6c7086",
            ]),
            cycle: rgbs([
                "#89b4fa", "#f5c2e7", "#fab387", "#94e2d5", "#cba6f7", "#a6e3a1", "#f38ba8",
                "#eba0ac", "#f5e0dc", "#b4befe",
            ]),
            age: rgbs(["#a6e3a1", "#94e2d5", "#cba6f7", "#fab387", "#f38ba8"]),
            shades: false,
        }
    }

    /// A built-in pack by name; `catppuccin-mocha`, `gruvbox-dark` and
    /// `no-colour` are accepted too.
    // One literal table per pack.
    #[allow(clippy::too_many_lines)]
    #[must_use]
    pub fn named(name: &str) -> Option<Pack> {
        let name = match name {
            "catppuccin-mocha" | "catppuccin" => "mocha",
            "gruvbox-dark" => "gruvbox",
            "no-colour" => "no-color",
            other => other,
        };
        let pack = match name {
            "mocha" => Pack::mocha(),
            "tokyo-night" => Pack {
                name: name.to_owned(),
                dark: true,
                roles: roles(
                    "#1a1b26", "#16161e", "#0f0f14", "#292e42", "#3b4261", "#565f89", "#a9b1d6",
                    "#c0caf5", "#e0af68", "#bb9af7", "#7aa2f7", "#f7768e", "#9ece6a",
                ),
                classes: rgbs([
                    "#7dcfff", "#f7768e", "#ff9e64", "#73daca", "#bb9af7", "#9ece6a", "#737aa2",
                ]),
                cycle: rgbs([
                    "#7dcfff", "#f7768e", "#ff9e64", "#73daca", "#bb9af7", "#9ece6a", "#c0caf5",
                    "#2ac3de", "#737aa2", "#ff007c",
                ]),
                age: rgbs(["#9ece6a", "#73daca", "#bb9af7", "#ff9e64", "#f7768e"]),
                shades: false,
            },
            "dracula" => Pack {
                name: name.to_owned(),
                dark: true,
                roles: roles(
                    "#282a36", "#21222c", "#191a21", "#44475a", "#565a6e", "#7e8ab8", "#bfc7d5",
                    "#f8f8f2", "#f1fa8c", "#bd93f9", "#8be9fd", "#ff5555", "#50fa7b",
                ),
                classes: rgbs([
                    "#bd93f9", "#ff79c6", "#ffb86c", "#a4ffff", "#ff5555", "#50fa7b", "#6272a4",
                ]),
                cycle: rgbs([
                    "#bd93f9", "#ff79c6", "#ffb86c", "#d6acff", "#50fa7b", "#ff5555", "#f8f8f2",
                    "#6272a4", "#ffd1e8", "#a4ffff",
                ]),
                age: rgbs(["#50fa7b", "#bd93f9", "#ff79c6", "#ffb86c", "#ff5555"]),
                shades: false,
            },
            "gruvbox" => Pack {
                name: name.to_owned(),
                dark: true,
                roles: roles(
                    "#282828", "#1d2021", "#141617", "#504945", "#665c54", "#928374", "#bdae93",
                    "#ebdbb2", "#fabd2f", "#d3869b", "#83a598", "#fb4934", "#b8bb26",
                ),
                classes: rgbs([
                    "#458588", "#d3869b", "#fe8019", "#689d6a", "#fb4934", "#b8bb26", "#7c6f64",
                ]),
                cycle: rgbs([
                    "#076678", "#d3869b", "#fe8019", "#427b58", "#fb4934", "#b8bb26", "#d65d0e",
                    "#458588", "#b16286", "#689d6a",
                ]),
                age: rgbs(["#b8bb26", "#689d6a", "#d3869b", "#fe8019", "#fb4934"]),
                shades: false,
            },
            // terminal.css: #fff base, #151515 text, #727578 secondary,
            // #1a95e0 primary, #d20962 error.
            "light" => Pack {
                name: name.to_owned(),
                dark: false,
                roles: roles(
                    "#ffffff", "#f4f4f4", "#151515", "#e0e0e0", "#c8c8c8", "#9e9e9e", "#727578",
                    "#151515", "#1a95e0", "#151515", "#0b4f7c", "#d20962", "#2e7d32",
                ),
                classes: rgbs([
                    "#1565c0", "#c2185b", "#ef6c00", "#00897b", "#7b1fa2", "#2e7d32", "#8d8d8d",
                ]),
                cycle: rgbs([
                    "#1565c0", "#c2185b", "#ef6c00", "#00897b", "#7b1fa2", "#2e7d32", "#f9a825",
                    "#5e35b1", "#00acc1", "#6d4c41",
                ]),
                age: rgbs(["#2e7d32", "#00897b", "#f9a825", "#ef6c00", "#d20962"]),
                shades: false,
            },
            "terminal-native" => Pack {
                name: name.to_owned(),
                dark: true,
                roles: Roles {
                    base: Color::Reset,
                    mantle: Color::Reset,
                    crust: Color::Ansi(0),
                    surface1: Color::Ansi(8),
                    surface2: Color::Ansi(8),
                    overlay1: Color::Ansi(8),
                    subtext: Color::Ansi(7),
                    text: Color::Reset,
                    accent: Color::Ansi(11),
                    title: Color::Ansi(13),
                    link: Color::Ansi(12),
                    red: Color::Ansi(9),
                    green: Color::Ansi(10),
                },
                classes: [4, 5, 3, 6, 1, 2, 7].map(Color::Ansi),
                cycle: [4, 5, 3, 6, 1, 2, 14, 13, 10, 9].map(Color::Ansi),
                age: [2, 6, 3, 9, 1].map(Color::Ansi),
                shades: false,
            },
            "no-color" => Pack {
                name: name.to_owned(),
                dark: true,
                roles: Roles {
                    base: Color::Reset,
                    mantle: Color::Reset,
                    crust: Color::Reset,
                    surface1: Color::Reset,
                    surface2: Color::Reset,
                    overlay1: Color::Reset,
                    subtext: Color::Reset,
                    text: Color::Reset,
                    accent: Color::Reset,
                    title: Color::Reset,
                    link: Color::Reset,
                    red: Color::Reset,
                    green: Color::Reset,
                },
                classes: [Color::Reset; 7],
                cycle: [Color::Reset; 10],
                age: [Color::Reset; 5],
                shades: true,
            },
            _ => return None,
        };
        Some(pack)
    }

    /// The colour of `class`.
    #[must_use]
    pub fn class(&self, class: Class) -> Color {
        let i = Class::ALL.iter().position(|&c| c == class).unwrap_or(6);
        self.classes[i]
    }

    /// Where a class colour is drawn like a role drawn as a border or fill:
    /// each clash as `role = class`, ` at 256 colours` after it where the
    /// two differ but quantise to one index ([`alike`]). Empty for every
    /// built-in pack; a theme file with a clash is refused.
    #[must_use]
    pub fn clashes(&self) -> Vec<String> {
        let drawn = [
            ("link", self.roles.link),
            ("overlay1", self.roles.overlay1),
            ("surface1", self.roles.surface1),
            ("surface2", self.roles.surface2),
            ("accent", self.roles.accent),
        ];
        let mut clashes = Vec::new();
        for (role, color) in drawn {
            for (class, &class_color) in Class::ALL.iter().zip(&self.classes) {
                if let Some(how) = alike(color, class_color) {
                    clashes.push(format!("{role} = {}{how}", class.as_str()));
                }
            }
        }
        clashes
    }

    /// Where a tile would be filled like the viewer's cursor (`accent`, which
    /// fills a tile under 2×2 cells) or the borders of its path (`link`):
    /// each class, `cycle` and `age` colour, and the tint every second
    /// sibling takes of it, drawn alike with either ([`alike`]); each clash
    /// as `cycle colour 7 = accent`, the colour counted from 1 as a theme
    /// file lists it, `, tinted,` after it where it is the tint, and ` at
    /// 256 colours` where only the 256-colour index is one. Empty for every
    /// built-in pack; a theme file with a clash is refused.
    #[must_use]
    pub fn cursor_clashes(&self) -> Vec<String> {
        let mut fills: Vec<(String, Color)> = Class::ALL
            .iter()
            .zip(self.classes)
            .map(|(class, color)| (class.as_str().to_owned(), color))
            .collect();
        for (list, colors) in [("cycle", &self.cycle[..]), ("age", &self.age[..])] {
            for (i, &color) in colors.iter().enumerate() {
                fills.push((format!("{list} colour {}", i + 1), color));
            }
        }
        let mut clashes = Vec::new();
        for (role, drawn) in [("accent", self.roles.accent), ("link", self.roles.link)] {
            for (what, fill) in &fills {
                if let Some(how) = alike(*fill, drawn) {
                    clashes.push(format!("{what} = {role}{how}"));
                } else if let Some(how) = alike(fill.mix(self.roles.base, TINT), drawn) {
                    clashes.push(format!("{what}, tinted, = {role}{how}"));
                }
            }
        }
        clashes
    }

    /// A pack from a user's theme file (`docs/rules.md`): every colour
    /// `#rrggbb`, thirteen roles, seven classes, ten cycle and five age
    /// colours, no role drawn as a border like a class
    /// ([`Pack::clashes`]), no tile filled like the cursor or its path
    /// ([`Pack::cursor_clashes`]).
    ///
    /// # Errors
    ///
    /// The first thing wrong with the file, as a [`TreemapError`] naming
    /// `name`: its syntax, a missing or unknown role or class, a colour
    /// that is not `#rrggbb`, a list of the wrong length, a border like a
    /// class, or a fill like the cursor or its path.
    pub fn from_toml(text: &str, name: &str) -> Result<Pack, TreemapError> {
        let file: ThemeFile = toml::from_str(text).map_err(|e| TreemapError::ThemeSyntax {
            file: name.to_owned(),
            message: e.message().to_owned(),
        })?;
        let color = |what: &str, hex: &str| {
            Color::hex(hex).ok_or_else(|| TreemapError::ThemeColor {
                file: name.to_owned(),
                key: what.to_owned(),
                value: hex.to_owned(),
            })
        };
        let missing = |table: &'static str, key: &str| TreemapError::ThemeMissing {
            file: name.to_owned(),
            table,
            key: key.to_owned(),
        };
        let role = |key: &str| {
            let hex = file.roles.get(key).ok_or_else(|| missing("roles", key))?;
            color(key, hex)
        };
        if let Some(extra) = file
            .roles
            .keys()
            .find(|k| !ROLE_NAMES.contains(&k.as_str()))
        {
            return Err(TreemapError::ThemeUnknown {
                file: name.to_owned(),
                table: "roles",
                kind: "role",
                key: extra.clone(),
            });
        }
        let roles = Roles {
            base: role("base")?,
            mantle: role("mantle")?,
            crust: role("crust")?,
            surface1: role("surface1")?,
            surface2: role("surface2")?,
            overlay1: role("overlay1")?,
            subtext: role("subtext")?,
            text: role("text")?,
            accent: role("accent")?,
            title: role("title")?,
            link: role("link")?,
            red: role("red")?,
            green: role("green")?,
        };
        let mut classes = [Color::Reset; 7];
        for (slot, class) in classes.iter_mut().zip(Class::ALL) {
            let hex = file
                .classes
                .get(class.as_str())
                .ok_or_else(|| missing("classes", class.as_str()))?;
            *slot = color(class.as_str(), hex)?;
        }
        if let Some(extra) = file
            .classes
            .keys()
            .find(|k| !Class::ALL.iter().any(|c| c.as_str() == k.as_str()))
        {
            return Err(TreemapError::ThemeUnknown {
                file: name.to_owned(),
                table: "classes",
                kind: "class",
                key: extra.clone(),
            });
        }
        let count = |list: &'static str, expected: usize, found: usize| TreemapError::ThemeCount {
            file: name.to_owned(),
            list,
            expected,
            found,
        };
        let cycle: [Color; 10] = colors(&file.cycle, |hex| color("cycle", hex))?
            .try_into()
            .map_err(|v: Vec<Color>| count("cycle", 10, v.len()))?;
        let age: [Color; 5] = colors(&file.age, |hex| color("age", hex))?
            .try_into()
            .map_err(|v: Vec<Color>| count("age", 5, v.len()))?;
        let pack = Pack {
            name: name.to_owned(),
            dark: roles.base.luminance().is_none_or(|l| l < 0.5),
            roles,
            classes,
            cycle,
            age,
            shades: false,
        };
        pack.refuse_clashes(name)
    }

    /// The pack, or the first rule it breaks, a border like a class before
    /// a fill like the cursor or its path, as a [`TreemapError`] naming
    /// theme file `name` and each clash.
    fn refuse_clashes(self, name: &str) -> Result<Pack, TreemapError> {
        let file = name.to_owned();
        let clashes = self.clashes();
        if !clashes.is_empty() {
            return Err(TreemapError::ThemeClash { file, clashes });
        }
        let clashes = self.cursor_clashes();
        if !clashes.is_empty() {
            return Err(TreemapError::ThemeCursorClash { file, clashes });
        }
        Ok(self)
    }
}

/// Whether `a` and `b` are drawn alike: `Some("")` when they are one
/// colour, `Some(" at 256 colours")` when they are two RGB colours that
/// quantise to one index of the 256 (the map's colours when `COLORTERM`
/// does not promise 24-bit colour), `None` when they differ, or either is
/// the terminal's own.
#[must_use]
pub(crate) fn alike(a: Color, b: Color) -> Option<&'static str> {
    if a == Color::Reset || b == Color::Reset {
        return None;
    }
    if a == b {
        return Some("");
    }
    match (a.to_256(), b.to_256()) {
        (Some(x), Some(y)) if x == y => Some(" at 256 colours"),
        _ => None,
    }
}

/// `hexes` as colours, through `color`.
fn colors(
    hexes: &[String],
    color: impl Fn(&str) -> Result<Color, TreemapError>,
) -> Result<Vec<Color>, TreemapError> {
    hexes.iter().map(|hex| color(hex)).collect()
}

/// The thirteen roles a theme file names.
const ROLE_NAMES: [&str; 13] = [
    "base", "mantle", "crust", "surface1", "surface2", "overlay1", "subtext", "text", "accent",
    "title", "link", "red", "green",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    cycle: Vec<String>,
    age: Vec<String>,
    roles: BTreeMap<String, String>,
    classes: BTreeMap<String, String>,
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{NAMES, Pack};
    use crate::TreemapError;
    use crate::cells::Color;

    #[test]
    fn p1_map_02_no_pack_draws_a_border_in_a_class_colour() {
        for name in NAMES {
            let pack = Pack::named(name).unwrap();
            assert_eq!(pack.clashes(), Vec::<String>::new(), "{name}");
            // The class colours are distinct from one another.
            let mut seen = pack.classes.to_vec();
            seen.sort_by_key(|c| format!("{c:?}"));
            seen.dedup();
            assert!(pack.shades || seen.len() == 7, "{name}");
        }
        assert_eq!(Pack::named("gruvbox-dark").unwrap().name, "gruvbox");
        assert!(Pack::named("solarized").is_none());
    }

    #[test]
    fn p1_map_02_the_theme_example_in_docs_rules_md_is_mocha() {
        let doc = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/rules.md"),
        )
        .unwrap();
        let start = doc.find("```toml theme\n").unwrap() + "```toml theme\n".len();
        let end = start + doc[start..].find("```").unwrap();
        let pack = Pack::from_toml(&doc[start..end], "docs").unwrap();
        let mocha = Pack::named("mocha").unwrap();
        assert_eq!(pack.roles, mocha.roles);
        assert_eq!(pack.classes, mocha.classes);
        assert_eq!(pack.cycle, mocha.cycle);
        assert_eq!(pack.age, mocha.age);
        assert!(pack.dark);
        // A clash, a bad colour and a missing role are refused.
        let clash = doc[start..end].replace("link = \"#74c7ec\"", "link = \"#89b4fa\"");
        assert_eq!(
            Pack::from_toml(&clash, "t").unwrap_err(),
            TreemapError::ThemeClash {
                file: "t".to_owned(),
                clashes: vec!["link = code".to_owned()],
            }
        );
        let bad = doc[start..end].replace("\"#1e1e2e\"", "\"blue\"");
        let err = Pack::from_toml(&bad, "t").unwrap_err();
        assert!(matches!(err, TreemapError::ThemeColor { .. }), "{err}");
        assert_eq!(err.to_string(), "t: base = \"blue\" is not #rrggbb");
        let missing = doc[start..end].replace("green = \"#a6e3a1\"\n", "");
        assert_eq!(
            Pack::from_toml(&missing, "t").unwrap_err().to_string(),
            "t: [roles] has no green"
        );
        // A list of the wrong length says how long it should be.
        let short = doc[start..end].replace("\"#f38ba8\"]", "]");
        let err = Pack::from_toml(&short, "t").unwrap_err();
        assert!(
            matches!(
                err,
                TreemapError::ThemeCount {
                    list: "age",
                    expected: 5,
                    found: 4,
                    ..
                }
            ),
            "{err}"
        );
        assert_eq!(Color::hex("#a6e3a1"), Some(pack.roles.green));
    }

    #[test]
    fn p5_map_01_no_pack_fills_a_tile_like_the_cursor_or_its_path() {
        for name in NAMES {
            let pack = Pack::named(name).unwrap();
            // Every fill against accent and link, and every border against
            // the classes, in RGB and at 256 colours.
            assert_eq!(pack.cursor_clashes(), Vec::<String>::new(), "{name}");
            assert_eq!(pack.clashes(), Vec::<String>::new(), "{name}");
            // The cycle's ten colours stay ten at 256 colours, and the
            // ramp's five stay five, so neighbours keep apart.
            for (list, colors) in [("cycle", &pack.cycle[..]), ("age", &pack.age[..])] {
                let mut indexes: Vec<u8> = colors.iter().filter_map(|c| c.to_256()).collect();
                if indexes.is_empty() {
                    continue;
                }
                indexes.sort_unstable();
                indexes.dedup();
                assert_eq!(indexes.len(), colors.len(), "{name} {list}");
            }
        }
        // Each case the rule names: one colour, one index, one tint.
        let mut pack = Pack::mocha();
        pack.cycle[6] = pack.roles.accent;
        pack.age[2] = Color::hex("#ffd7af").unwrap();
        pack.cycle[8] = pack.roles.link;
        assert_eq!(
            pack.cursor_clashes(),
            [
                "cycle colour 7 = accent",
                "age colour 3 = accent at 256 colours",
                "cycle colour 9 = link",
            ]
        );
        let mut pack = Pack::mocha();
        pack.roles.accent = Color::hex("#c8b48c").unwrap();
        pack.cycle[1] = Color::hex("#f2c191").unwrap();
        assert_eq!(
            pack.cursor_clashes(),
            ["cycle colour 2, tinted, = accent at 256 colours"]
        );
        // The terminal's own colours never clash.
        assert_eq!(Pack::named("no-color").unwrap().cursor_clashes().len(), 0);
    }

    #[test]
    fn p5_map_01_a_theme_file_that_hides_the_cursor_is_refused() {
        let doc = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/rules.md"),
        )
        .unwrap();
        let start = doc.find("```toml theme\n").unwrap() + "```toml theme\n".len();
        let end = start + doc[start..].find("```").unwrap();
        let theme = &doc[start..end];
        // The cycle's seventh colour the accent, the ramp's third one the
        // accent's index at 256 colours.
        let hidden = theme
            .replacen("\"#f38ba8\", \"#eba0ac\"", "\"#f9e2af\", \"#eba0ac\"", 1)
            .replacen(
                "age = [\"#a6e3a1\", \"#94e2d5\", \"#cba6f7\"",
                "age = [\"#a6e3a1\", \"#94e2d5\", \"#ffd7af\"",
                1,
            );
        assert_ne!(hidden, theme);
        let err = Pack::from_toml(&hidden, "t").unwrap_err();
        assert_eq!(
            err,
            TreemapError::ThemeCursorClash {
                file: "t".to_owned(),
                clashes: vec![
                    "cycle colour 7 = accent".to_owned(),
                    "age colour 3 = accent at 256 colours".to_owned(),
                ],
            }
        );
        assert_eq!(
            err.to_string(),
            "t: a tile colour equals a colour the viewer's cursor or path is drawn in: \
             cycle colour 7 = accent, age colour 3 = accent at 256 colours"
        );
        // The message docs/rules.md shows is the one given.
        assert!(doc.contains(&format!(
            "duscope: --theme t.toml: {}",
            &err.to_string()[3..]
        )));
        // A border one index away from a class at 256 colours is refused
        // as a border clash, first.
        let border = theme.replace("link = \"#74c7ec\"", "link = \"#87afff\"");
        assert_eq!(
            Pack::from_toml(&border, "t").unwrap_err(),
            TreemapError::ThemeClash {
                file: "t".to_owned(),
                clashes: vec!["link = code at 256 colours".to_owned()],
            }
        );
    }
}
