use std::{env, fmt, fs, io, path::PathBuf};

use ratatui::style::Color;
use serde::Deserialize;

use crate::keys::{Action, Bindings, Command, KeySpec, parse_modifier};

pub(crate) const FILE_NAME: &str = "config.toml";

/// Every binding Shunt ships with. Written as text so that the defaults and a user's file go through
/// exactly one parser, and the documented spelling is the one that is tested.
const DEFAULT_PREFIX: &str = "ctrl-g";
/// Lines of history each pane keeps above its top row, for the mouse to scroll back through.
const DEFAULT_SCROLLBACK: usize = 10_000;
const DEFAULT_SELECT_MODIFIER: &str = "opt";
const DEFAULT_BINDINGS: &[(&str, &[&str])] = &[
    ("new-shell", &["opt-n"]),
    ("new-tab", &["opt-shift-n"]),
    ("tab-previous", &["opt-["]),
    ("tab-next", &["opt-]"]),
    ("move-tab-left", &["opt-shift-[", "opt-{"]),
    ("move-tab-right", &["opt-shift-]", "opt-}"]),
    // Ghostty's default macOS bindings send Option-Left/Right as Esc+b/f, which arrives as Alt+b/f.
    ("rail-next", &["opt-j", "opt-down"]),
    ("rail-previous", &["opt-k", "opt-up"]),
    ("focus-drawer", &["opt-l", "opt-f", "opt-right"]),
    ("focus-main", &["opt-h", "opt-b", "opt-left"]),
    ("toggle-drawer", &["opt-t"]),
    ("rename-tab", &["opt-,", "prefix-,"]),
    ("rename-pane", &["opt-.", "prefix-."]),
    ("pane-picker", &["opt-p"]),
    ("detach", &["prefix-d"]),
];

#[derive(Debug)]
pub(crate) struct ConfigError {
    path: Option<PathBuf>,
    detail: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(formatter, "{}: {}", path.display(), self.detail),
            None => formatter.write_str(&self.detail),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<ConfigError> for io::Error {
    fn from(error: ConfigError) -> Self {
        Self::new(io::ErrorKind::InvalidData, error.to_string())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Theme {
    pub(crate) canvas: Color,
    pub(crate) chrome: Color,
    pub(crate) rail: Color,
    pub(crate) active: Color,
    pub(crate) attention: Color,
    pub(crate) rail_role_border: Color,
    pub(crate) drag: Color,
    pub(crate) drag_surface: Color,
    pub(crate) text: Color,
    pub(crate) muted: Color,
}

impl Default for Theme {
    fn default() -> Self {
        // Catppuccin Mocha. The three surfaces are its own Mantle, Base and Surface0, so the
        // panes sit on the ground the palette was drawn for and the furniture steps away from it.
        // Mauve marks what is selected, peach what is calling, teal what is moving.
        Self {
            // Base
            canvas: Color::Rgb(30, 30, 46),
            // Mantle
            chrome: Color::Rgb(24, 24, 37),
            // Surface0
            rail: Color::Rgb(49, 50, 68),
            // Mauve
            active: Color::Rgb(203, 166, 247),
            // Peach
            attention: Color::Rgb(250, 179, 135),
            // Lavender
            rail_role_border: Color::Rgb(180, 190, 254),
            // Teal
            drag: Color::Rgb(148, 226, 213),
            // Surface1
            drag_surface: Color::Rgb(69, 71, 90),
            // Text
            text: Color::Rgb(205, 214, 244),
            // Overlay2
            muted: Color::Rgb(147, 153, 178),
        }
    }
}

impl Theme {
    fn entries(&self) -> [(&'static str, Color); 10] {
        [
            ("canvas", self.canvas),
            ("chrome", self.chrome),
            ("rail", self.rail),
            ("active", self.active),
            ("attention", self.attention),
            ("rail-role-border", self.rail_role_border),
            ("drag", self.drag),
            ("drag-surface", self.drag_surface),
            ("text", self.text),
            ("muted", self.muted),
        ]
    }
}

fn hex(color: Color) -> String {
    match color {
        Color::Rgb(red, green, blue) => format!("#{red:02x}{green:02x}{blue:02x}"),
        // Every default is a literal RGB triple, and a configured colour is parsed from hex into
        // one, so nothing else can reach here.
        other => format!("{other:?}"),
    }
}

/// The file written on first run. Generated from the same tables the defaults are built from, so it
/// can never drift from what Shunt actually does; a test parses it back and compares.
fn default_document() -> String {
    let mut text = String::from(
        "# Shunt configuration. These are the defaults, written out on first run.\n\
         #\n\
         # A key is modifiers and a key name joined by `-` or `+`: `opt-n`, `ctrl-g`, `alt+,`,\n\
         # `opt-shift-[`, `opt-left`, `opt-f4`. `opt` also answers to `option`, `alt`, and `meta`.\n\
         # A capital letter means the same as naming shift. `prefix-` puts a key behind the prefix.\n\
         # Give a command a list to bind it several ways, or an empty list to unbind it.\n\
         \n",
    );
    text.push_str(&format!(
        "# The modifier held with 1-9 to pick a shell from the rail, or with shift and 1-9 to pick\n\
         # a tab. A binding below on one of those keys takes that number away from the rail.\n\
         select-modifier = \"{DEFAULT_SELECT_MODIFIER}\"\n\n"
    ));
    text.push_str(&format!(
        "# The number of lines each pane remembers above its top row, for the wheel to scroll back\n\
         # through. Zero keeps no history at all. A remembered line costs a cell for every column\n\
         # of the pane, so a full 10000 lines of a 200-column pane is about 64MB, held by the\n\
         # server until the pane closes.\n\
         scrollback = {DEFAULT_SCROLLBACK}\n\n"
    ));
    text.push_str(&format!("[prefix]\nkey = \"{DEFAULT_PREFIX}\"\n\n"));

    let width = DEFAULT_BINDINGS
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0);
    text.push_str("[keys]\n");
    for (name, specs) in DEFAULT_BINDINGS {
        let value = match specs {
            [single] => format!("\"{single}\""),
            many => {
                let joined = many
                    .iter()
                    .map(|spec| format!("\"{spec}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("[{joined}]")
            }
        };
        text.push_str(&format!("{name:<width$} = {value}\n"));
    }

    text.push_str("\n[colors]\n");
    let theme = Theme::default();
    let width = theme
        .entries()
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0);
    for (name, color) in theme.entries() {
        text.push_str(&format!("{name:<width$} = \"{}\"\n", hex(color)));
    }
    text
}

#[derive(Debug)]
pub(crate) struct Config {
    pub(crate) bindings: Bindings,
    pub(crate) theme: Theme,
    pub(crate) scrollback: usize,
}

/// `deny_unknown_fields` throughout, so a misspelled action or colour is reported rather than
/// silently ignored, which is the failure mode that makes a config file feel haunted.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct ConfigFile {
    #[serde(default)]
    select_modifier: Option<String>,
    #[serde(default)]
    scrollback: Option<usize>,
    #[serde(default)]
    prefix: Option<PrefixFile>,
    #[serde(default)]
    keys: Option<KeysFile>,
    #[serde(default)]
    colors: Option<ColorsFile>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct PrefixFile {
    key: Option<String>,
}

/// One optional field per command rather than a map, so that `deny_unknown_fields` catches a typo in
/// an action name for free.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct KeysFile {
    new_shell: Option<KeyList>,
    new_tab: Option<KeyList>,
    tab_previous: Option<KeyList>,
    tab_next: Option<KeyList>,
    move_tab_left: Option<KeyList>,
    move_tab_right: Option<KeyList>,
    rail_next: Option<KeyList>,
    rail_previous: Option<KeyList>,
    focus_drawer: Option<KeyList>,
    focus_main: Option<KeyList>,
    toggle_drawer: Option<KeyList>,
    rename_tab: Option<KeyList>,
    rename_pane: Option<KeyList>,
    pane_picker: Option<KeyList>,
    detach: Option<KeyList>,
}

impl KeysFile {
    fn entries(&self) -> [(&'static str, &Option<KeyList>); 15] {
        [
            ("new-shell", &self.new_shell),
            ("new-tab", &self.new_tab),
            ("tab-previous", &self.tab_previous),
            ("tab-next", &self.tab_next),
            ("move-tab-left", &self.move_tab_left),
            ("move-tab-right", &self.move_tab_right),
            ("rail-next", &self.rail_next),
            ("rail-previous", &self.rail_previous),
            ("focus-drawer", &self.focus_drawer),
            ("focus-main", &self.focus_main),
            ("toggle-drawer", &self.toggle_drawer),
            ("rename-tab", &self.rename_tab),
            ("rename-pane", &self.rename_pane),
            ("pane-picker", &self.pane_picker),
            ("detach", &self.detach),
        ]
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct ColorsFile {
    canvas: Option<String>,
    chrome: Option<String>,
    rail: Option<String>,
    active: Option<String>,
    attention: Option<String>,
    rail_role_border: Option<String>,
    drag: Option<String>,
    drag_surface: Option<String>,
    text: Option<String>,
    muted: Option<String>,
}

/// A command may be bound to one key or several.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum KeyList {
    One(String),
    Many(Vec<String>),
}

impl KeyList {
    fn specs(&self) -> &[String] {
        match self {
            Self::One(spec) => std::slice::from_ref(spec),
            Self::Many(specs) => specs.as_slice(),
        }
    }
}

fn command_for_name(name: &str) -> Option<Command> {
    Some(match name {
        "new-shell" => Command::Server(Action::NewShell),
        "new-tab" => Command::Server(Action::NewTab),
        "tab-previous" => Command::Server(Action::TabPrevious),
        "tab-next" => Command::Server(Action::TabNext),
        "move-tab-left" => Command::Server(Action::MoveTabLeft),
        "move-tab-right" => Command::Server(Action::MoveTabRight),
        "rail-next" => Command::Server(Action::RailNext),
        "rail-previous" => Command::Server(Action::RailPrevious),
        "focus-drawer" => Command::Server(Action::FocusDrawer),
        "focus-main" => Command::Server(Action::FocusMain),
        "toggle-drawer" => Command::Server(Action::ToggleDrawer),
        "rename-tab" => Command::Server(Action::RenameTab),
        "rename-pane" => Command::Server(Action::RenamePane),
        "pane-picker" => Command::Server(Action::PanePicker),
        "detach" => Command::Detach,
        _ => return None,
    })
}

fn parse_color(value: &str) -> Option<Color> {
    let digits = value.strip_prefix('#')?;
    if digits.len() != 6 || !digits.chars().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let component = |start: usize| u8::from_str_radix(&digits[start..start + 2], 16).ok();
    Some(Color::Rgb(component(0)?, component(2)?, component(4)?))
}

/// Writes the default file, returning its path when this call is the one that created it. Uses
/// `create_new` so two clients starting at once cannot half-write over each other: the one that
/// loses simply reads what the winner wrote.
fn write_default_document(path: &PathBuf) -> Result<Option<PathBuf>, ConfigError> {
    let fail = |error: io::Error| ConfigError {
        path: Some(path.clone()),
        detail: format!("could not write the default configuration: {error}"),
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(fail)?;
    }
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            io::Write::write_all(&mut file, default_document().as_bytes()).map_err(fail)?;
            Ok(Some(path.clone()))
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(error) => Err(fail(error)),
    }
}

/// `$XDG_CONFIG_HOME/shunt/config.toml`, falling back to `~/.config/shunt/config.toml`.
pub(crate) fn default_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    Some(base.join("shunt").join(FILE_NAME))
}

impl Config {
    pub(crate) fn defaults() -> Self {
        // The defaults are parsed through the same path a user's file takes, so a mistake in them is
        // a test failure rather than a surprise at runtime.
        Self::from_file(&ConfigFile::default(), None)
            .expect("the built-in defaults must always parse")
    }

    /// Parses configuration from TOML text, for tests and for anything that already has the text.
    #[cfg(test)]
    pub(crate) fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let file: ConfigFile = toml::from_str(text).map_err(|error| ConfigError {
            path: None,
            detail: error.message().to_owned(),
        })?;
        Self::from_file(&file, None)
    }

    /// Loads from an exact path, creating it when absent. Lets tests exercise creation without
    /// depending on the caller's real configuration directory.
    #[cfg(test)]
    pub(crate) fn load_from(path: &PathBuf) -> Result<(Self, Option<PathBuf>), ConfigError> {
        let created = if path.exists() {
            None
        } else {
            write_default_document(path)?
        };
        let text = fs::read_to_string(path).map_err(|error| ConfigError {
            path: Some(path.clone()),
            detail: error.to_string(),
        })?;
        let file: ConfigFile = toml::from_str(&text).map_err(|error| ConfigError {
            path: Some(path.clone()),
            detail: error.message().to_owned(),
        })?;
        Ok((Self::from_file(&file, Some(path))?, created))
    }

    /// Loads the configuration. When the default file is missing it is written out first, so the
    /// format is discoverable from the file itself; the returned path names it when that happened.
    /// A path the user named explicitly is never created, because a missing one is more likely a
    /// typo than a request.
    pub(crate) fn load(explicit: Option<&PathBuf>) -> Result<(Self, Option<PathBuf>), ConfigError> {
        let (path, required) = match explicit {
            Some(path) => (Some(path.clone()), true),
            None => (default_path(), false),
        };
        let Some(path) = path else {
            return Ok((Self::defaults(), None));
        };

        let mut created = None;
        if !required && !path.exists() {
            created = write_default_document(&path)?;
        }

        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !required => {
                return Ok((Self::defaults(), None));
            }
            Err(error) => {
                return Err(ConfigError {
                    path: Some(path),
                    detail: error.to_string(),
                });
            }
        };
        let file: ConfigFile = toml::from_str(&text).map_err(|error| ConfigError {
            path: Some(path.clone()),
            detail: error.message().to_owned(),
        })?;
        Ok((Self::from_file(&file, Some(&path))?, created))
    }

    fn from_file(file: &ConfigFile, path: Option<&PathBuf>) -> Result<Self, ConfigError> {
        let fail = |detail: String| ConfigError {
            path: path.cloned(),
            detail,
        };
        let spec = |text: &str| {
            KeySpec::parse(text).map_err(|error| ConfigError {
                path: path.cloned(),
                detail: error.to_string(),
            })
        };

        let select_modifier_text = file
            .select_modifier
            .as_deref()
            .unwrap_or(DEFAULT_SELECT_MODIFIER);
        let select_modifier = parse_modifier(select_modifier_text).ok_or_else(|| {
            fail(format!(
                "select-modifier '{select_modifier_text}' is not a modifier"
            ))
        })?;

        let prefix_text = file
            .prefix
            .as_ref()
            .and_then(|prefix| prefix.key.as_deref())
            .unwrap_or(DEFAULT_PREFIX);
        let prefix = spec(prefix_text)?;
        if prefix.prefixed {
            return Err(fail("the prefix key cannot itself be prefixed".to_owned()));
        }

        let overrides = file.keys.as_ref();
        let mut entries = Vec::new();
        for (name, default_specs) in DEFAULT_BINDINGS {
            let command = command_for_name(name).expect("every default names a command");
            let configured = overrides
                .and_then(|keys| {
                    keys.entries()
                        .into_iter()
                        .find(|(candidate, _)| candidate == name)
                        .and_then(|(_, list)| list.as_ref())
                })
                .map(KeyList::specs);
            // An empty list is how a binding is removed.
            let texts: Vec<String> = match configured {
                Some(specs) => specs.to_vec(),
                None => default_specs
                    .iter()
                    .map(|text| (*text).to_owned())
                    .collect(),
            };
            for text in texts {
                entries.push((spec(&text)?, command, configured.is_some()));
            }
        }

        // Two commands the user wrote on one key would resolve by declaration order, which is not
        // something a reader of the file could predict, so that is an error. A default landing on a
        // key the file already spent is a different matter: the file wins and the default is simply
        // not bound. The written file pins every binding, so without that rule adding a command to
        // Shunt would stop every configuration written before it from loading at all.
        let mut shadowed = Vec::new();
        for index in 1..entries.len() {
            let (current, command, current_configured) = &entries[index];
            for (earlier, (spec, other, earlier_configured)) in entries[..index].iter().enumerate()
            {
                if spec != current || other == command {
                    continue;
                }
                match (earlier_configured, current_configured) {
                    (true, false) => shadowed.push(index),
                    (false, true) => shadowed.push(earlier),
                    // Two defaults colliding is a mistake in Shunt, and two configured keys
                    // colliding is one the reader of the file has to settle.
                    _ => {
                        return Err(fail(format!(
                            "two different commands are bound to the same key: {command:?} and {other:?}"
                        )));
                    }
                }
            }
        }
        let mut index = 0;
        entries.retain(|_| {
            let keep = !shadowed.contains(&index);
            index += 1;
            keep
        });
        let entries: Vec<(KeySpec, Command)> = entries
            .into_iter()
            .map(|(spec, command, _)| (spec, command))
            .collect();

        let mut theme = Theme::default();
        if let Some(colors) = file.colors.as_ref() {
            let set = |name: &str, value: &Option<String>, slot: &mut Color| match value {
                Some(value) => {
                    *slot = parse_color(value).ok_or_else(|| {
                        fail(format!(
                            "colour {name} must be a hex value like #1d232d, not '{value}'"
                        ))
                    })?;
                    Ok(())
                }
                None => Ok(()),
            };
            set("canvas", &colors.canvas, &mut theme.canvas)?;
            set("chrome", &colors.chrome, &mut theme.chrome)?;
            set("rail", &colors.rail, &mut theme.rail)?;
            set("active", &colors.active, &mut theme.active)?;
            set("attention", &colors.attention, &mut theme.attention)?;
            set(
                "rail-role-border",
                &colors.rail_role_border,
                &mut theme.rail_role_border,
            )?;
            set("drag", &colors.drag, &mut theme.drag)?;
            set(
                "drag-surface",
                &colors.drag_surface,
                &mut theme.drag_surface,
            )?;
            set("text", &colors.text, &mut theme.text)?;
            set("muted", &colors.muted, &mut theme.muted)?;
        }

        Ok(Self {
            bindings: Bindings::new(prefix, entries, select_modifier),
            theme,
            scrollback: file.scrollback.unwrap_or(DEFAULT_SCROLLBACK),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{Action, Command};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    fn load(text: &str) -> Result<Config, ConfigError> {
        let file: ConfigFile = toml::from_str(text).map_err(|error| ConfigError {
            path: None,
            detail: error.message().to_owned(),
        })?;
        Config::from_file(&file, None)
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new_with_kind(code, modifiers, KeyEventKind::Press)
    }

    #[test]
    fn the_defaults_reproduce_the_shipped_bindings() {
        let config = Config::defaults();

        assert_eq!(
            config.bindings.prefix(),
            KeySpec::parse("ctrl-g").expect("prefix")
        );
        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('n'), KeyModifiers::ALT), false),
            Some(Command::Server(Action::NewShell))
        );
        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('d'), KeyModifiers::NONE), true),
            Some(Command::Detach)
        );
        assert_eq!(config.theme, Theme::default());
    }

    #[test]
    fn the_pane_picker_is_bound_to_option_p_by_default() {
        let config = Config::defaults();

        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('p'), KeyModifiers::ALT), false),
            Some(Command::Server(Action::PanePicker))
        );
        // Space is ordinary typing, behind the prefix as well as without it.
        for prefixed in [false, true] {
            assert_eq!(
                config
                    .bindings
                    .resolve(&press(KeyCode::Char(' '), KeyModifiers::NONE), prefixed),
                None
            );
        }
    }

    // Digits are the rail and the tabs, so no default may take one away from them.
    #[test]
    fn no_default_binding_claims_a_digit() {
        let config = Config::defaults();

        for digit in '1'..='9' {
            assert_eq!(
                config
                    .bindings
                    .resolve(&press(KeyCode::Char(digit), KeyModifiers::ALT), false),
                None,
                "opt-{digit} belongs to the rail"
            );
        }
    }

    #[test]
    fn a_binding_can_be_replaced() {
        let config = load("[keys]\nnew-shell = \"opt-c\"\n").expect("load");

        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('c'), KeyModifiers::ALT), false),
            Some(Command::Server(Action::NewShell))
        );
        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('n'), KeyModifiers::ALT), false),
            None,
            "the default must not linger alongside the replacement"
        );
    }

    // The written file pins every binding, so a later Shunt release that puts a new command on a
    // key an older file already spent must not stop that file from loading. The file wins.
    #[test]
    fn a_configured_binding_beats_a_default_that_lands_on_it() {
        // A file written before the picker existed, which spent Option-P on something else.
        let config = load("[keys]\ntoggle-drawer = [\"opt-p\", \"opt-t\"]\n").expect("load");

        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('p'), KeyModifiers::ALT), false),
            Some(Command::Server(Action::ToggleDrawer)),
            "the key the file spent keeps doing what the file says"
        );
        // The command that lost the key keeps the rest of its bindings, and gains no others.
        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('t'), KeyModifiers::ALT), false),
            Some(Command::Server(Action::ToggleDrawer))
        );
    }

    // Two keys the reader wrote are theirs to settle; Shunt must not pick one silently.
    #[test]
    fn two_configured_commands_on_one_key_are_still_an_error() {
        let error = load("[keys]\nnew-shell = \"opt-z\"\ntoggle-drawer = \"opt-z\"\n")
            .expect_err("a collision the file wrote must be reported");

        assert!(error.to_string().contains("same key"), "{error}");
    }

    #[test]
    fn a_command_can_take_several_keys() {
        let config = load("[keys]\ntoggle-drawer = [\"opt-t\", \"opt-y\"]\n").expect("load");

        for code in [KeyCode::Char('t'), KeyCode::Char('y')] {
            assert_eq!(
                config
                    .bindings
                    .resolve(&press(code, KeyModifiers::ALT), false),
                Some(Command::Server(Action::ToggleDrawer)),
                "{code:?}"
            );
        }
    }

    #[test]
    fn an_empty_list_removes_a_binding() {
        let config = load("[keys]\ntoggle-drawer = []\n").expect("load");

        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('t'), KeyModifiers::ALT), false),
            None
        );
    }

    #[test]
    fn the_history_depth_can_be_changed() {
        assert_eq!(Config::defaults().scrollback, DEFAULT_SCROLLBACK);
        assert_eq!(load("scrollback = 250\n").expect("load").scrollback, 250);
        assert_eq!(
            load("scrollback = 0\n").expect("load").scrollback,
            0,
            "zero is how history is turned off"
        );
    }

    #[test]
    fn the_prefix_can_be_changed() {
        let config = load("[prefix]\nkey = \"ctrl-b\"\n").expect("load");

        assert_eq!(
            config.bindings.prefix(),
            KeySpec::parse("ctrl-b").expect("prefix")
        );
        assert_eq!(
            config.bindings.client_keys().prefix,
            config.bindings.prefix()
        );
    }

    #[test]
    fn the_select_modifier_can_be_changed() {
        let config =
            load("select-modifier = \"ctrl\"\n[keys]\nnew-shell = \"ctrl-n\"\n").expect("load");

        assert_eq!(config.bindings.select_modifier(), KeyModifiers::CONTROL);
        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('n'), KeyModifiers::CONTROL), false),
            Some(Command::Server(Action::NewShell))
        );
    }

    #[test]
    fn colors_are_read_as_hex() {
        let config = load("[colors]\nactive = \"#ff8800\"\n").expect("load");

        assert_eq!(config.theme.active, Color::Rgb(0xff, 0x88, 0x00));
        assert_eq!(
            config.theme.canvas,
            Theme::default().canvas,
            "unset colours keep their default"
        );
    }

    // A typo silently ignored is what makes a config file feel haunted, so each of these must fail.
    #[test]
    fn typos_and_bad_values_are_reported() {
        for (text, expected) in [
            ("[keys]\nnew-shel = \"opt-n\"\n", "new-shel"),
            ("[colours]\nactive = \"#ffffff\"\n", "colours"),
            ("[colors]\nactive = \"red\"\n", "red"),
            ("[colors]\nactive = \"#fff\"\n", "#fff"),
            ("[keys]\nnew-shell = \"opt-nope\"\n", "opt-nope"),
            ("select-modifier = \"hyper\"\n", "hyper"),
            ("[prefix]\nkey = \"prefix-g\"\n", "prefix"),
        ] {
            let error = load(text).expect_err(text);
            assert!(
                error.to_string().contains(expected),
                "{text:?} should mention {expected:?}, said {error}"
            );
        }
    }

    // Resolving by declaration order would be unpredictable to somebody reading the file.
    #[test]
    fn binding_two_commands_to_one_key_is_refused() {
        let error = load("[keys]\nnew-shell = \"opt-x\"\nnew-tab = \"opt-x\"\n")
            .expect_err("a conflict must fail");

        assert!(error.to_string().contains("same key"), "said {error}");
    }

    // The same key for the same command is just a duplicate, and harmless.
    #[test]
    fn repeating_one_binding_is_allowed() {
        let config = load("[keys]\nnew-shell = [\"opt-n\", \"opt-n\"]\n").expect("load");

        assert_eq!(
            config
                .bindings
                .resolve(&press(KeyCode::Char('n'), KeyModifiers::ALT), false),
            Some(Command::Server(Action::NewShell))
        );
    }

    #[test]
    fn a_path_the_user_named_is_never_created() {
        let missing = std::env::temp_dir().join(format!(
            "shunt-explicit-missing-{}.toml",
            std::process::id()
        ));

        let result = Config::load(Some(&missing));

        assert!(
            result.is_err(),
            "a path the user named must not be silently skipped"
        );
        assert!(!missing.exists(), "and must not be created either");
    }

    /// The file written on first run has to mean exactly what Shunt does without it, or the first
    /// edit a user makes starts from a lie.
    #[test]
    fn the_written_document_parses_back_to_the_defaults() {
        let document = default_document();

        let parsed = load(&document).expect("the written document must parse");

        let defaults = Config::defaults();
        assert_eq!(parsed.theme, defaults.theme);
        assert_eq!(parsed.scrollback, defaults.scrollback);
        assert_eq!(parsed.bindings.prefix(), defaults.bindings.prefix());
        assert_eq!(
            parsed.bindings.select_modifier(),
            defaults.bindings.select_modifier()
        );
        // Every default binding resolves the same way it would with no file at all.
        for (name, specs) in DEFAULT_BINDINGS {
            let command = command_for_name(name).expect("a command");
            for spec in *specs {
                let key = KeySpec::parse(spec).expect(spec).as_key_event();
                let prefixed = KeySpec::parse(spec).expect(spec).prefixed;
                assert_eq!(
                    parsed.bindings.resolve(&key, prefixed),
                    Some(command),
                    "{spec} should still run {name}"
                );
            }
        }
    }

    #[test]
    fn the_default_file_is_written_once_and_then_left_alone() {
        let directory =
            std::env::temp_dir().join(format!("shunt-write-defaults-{}", std::process::id()));
        let path = directory.join("config.toml");
        let _ = fs::remove_dir_all(&directory);

        let (_, created) = Config::load_from(&path).expect("first load");
        assert_eq!(
            created.as_ref(),
            Some(&path),
            "the first run writes the file"
        );
        assert!(path.exists());

        // An edit must survive the next start.
        let written = fs::read_to_string(&path).expect("read back");
        let edited = written.replace(
            &format!("active           = \"{}\"", hex(Theme::default().active)),
            "active           = \"#010203\"",
        );
        assert_ne!(edited, written, "the colour line must be there to edit");
        fs::write(&path, edited).expect("edit the file");

        let (config, created) = Config::load_from(&path).expect("second load");
        assert_eq!(created, None, "an existing file is never rewritten");
        assert_eq!(config.theme.active, Color::Rgb(1, 2, 3));

        fs::remove_dir_all(&directory).expect("clean up");
    }

    #[test]
    fn the_written_document_is_commented_for_a_reader() {
        let document = default_document();

        assert!(document.starts_with("# Shunt configuration"));
        assert!(document.contains("[prefix]"));
        assert!(document.contains("[keys]"));
        assert!(document.contains("[colors]"));
        assert!(document.contains("scrollback = "));
        assert!(document.contains("prefix-d"));
    }

    #[test]
    fn the_config_path_follows_xdg() {
        let original = env::var_os("XDG_CONFIG_HOME");
        // SAFETY: single-threaded test process section; restored before returning.
        unsafe { env::set_var("XDG_CONFIG_HOME", "/tmp/example-config") };
        let path = default_path();
        match original {
            Some(value) => unsafe { env::set_var("XDG_CONFIG_HOME", value) },
            None => unsafe { env::remove_var("XDG_CONFIG_HOME") },
        }

        assert_eq!(
            path,
            Some(PathBuf::from("/tmp/example-config/shunt/config.toml"))
        );
    }
}
